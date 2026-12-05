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
 * A faixa do guarda-corpo parcial (decisão 10): o observador de tela viu um
 * agente na aba de host, e lá só o `pre-push` vale. Some com "Entendi" (nesta
 * sessão) ou "Não avisar em <host>".
 */
export function showsRemoteGuard(input: {
  session: Session;
  agentSeen: boolean;
  dismissed: boolean;
  quietHosts: ReadonlySet<string>;
}): boolean {
  const hostId = hostDaemonId(input.session);
  if (!hostId || !input.agentSeen || input.dismissed) return false;
  if (isFinishedStatus(input.session.status)) return false;
  return !input.quietHosts.has(hostId);
}
