import type { Session } from "./ipc";
import { isFinishedStatus } from "./sessionStatus";

/** O Host da sessão que mora no daemon dele (R2); `null` nas outras. */
export function hostDaemonId(session: Session | undefined | null): string | null {
  return session?.kind.type === "remote" ? session.kind.host_id : null;
}

/**
 * O glifo de servidor da aba (escolhas 1 e 2 do RemotoR2): na cor do Host ao
 * vivo, apagado fora do ar (conectando, reconectando, desconectada) e depois
 * que a sessão acabou. `null`: a aba não é de sessão no daemon de um host.
 */
export function remoteTabGlyph(
  session: Session | undefined | null,
): { hostId: string; live: boolean } | null {
  const hostId = hostDaemonId(session);
  if (!hostId || !session) return null;
  const connected = session.connection === undefined || session.connection === "live";
  return { hostId, live: connected && !isFinishedStatus(session.status) };
}

/**
 * Qual faixa do guarda-corpo a aba de host mostra (quadro SshAgenteRemoto,
 * S1):
 * - `hooked`: o claude manda estado pelo hook do servidor (`remote_agent`),
 *   então tem o guarda-corpo inteiro — verde, só "Entendi";
 * - `codex`: o codex lá só tem o `pre-push` — âmbar, texto próprio;
 * - `partial`: outro agente visto pela tela, sem hook (decisão 10) — âmbar.
 * A verde aparece uma vez por host: o "Entendi" dela é gravado por host
 * (`seenHosts`, dono, pergunta 5). As âmbar somem com o próprio "Entendi"
 * (nesta sessão) ou com "Não avisar em <host>". A verde vista não cala a
 * âmbar que volta quando a proteção cai (escolha 4).
 */
export type RemoteGuardBar = "hooked" | "codex" | "partial";

export function remoteGuardBar(input: {
  session: Session;
  /** O agente que a tela viu na aba (`claude`, `codex`…), ou nenhum. */
  agent: string | null;
  dismissed: ReadonlySet<RemoteGuardBar>;
  quietHosts: ReadonlySet<string>;
  /** Hosts em que a verde já foi vista ("Entendi"); não volta. */
  seenHosts: ReadonlySet<string>;
}): RemoteGuardBar | null {
  const hostId = hostDaemonId(input.session);
  if (!hostId || isFinishedStatus(input.session.status)) return null;
  if (input.session.remote_agent) {
    return input.seenHosts.has(hostId) ? null : "hooked";
  }
  if (!input.agent) return null;
  const bar: RemoteGuardBar = input.agent === "codex" ? "codex" : "partial";
  if (input.dismissed.has(bar) || input.quietHosts.has(hostId)) return null;
  return bar;
}

/**
 * O que o agente da aba de host esperava quando a conexão caiu (S3d): o véu
 * do "reconectando…" diz. `null` fora da espera ou com a conexão no ar.
 */
export function remoteAgentWaitOnDrop(
  session: Session | undefined | null,
): "permission" | "reply" | null {
  if (!hostDaemonId(session) || !session) return null;
  if (session.connection !== "reconnecting" && session.connection !== "dropped") return null;
  const status = session.remote_agent?.status;
  if (status?.state !== "awaiting_input") return null;
  return status.reason === "reply" ? "reply" : "permission";
}
