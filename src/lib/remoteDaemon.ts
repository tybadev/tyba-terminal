import type { RemoteDaemon, RemoteHostDaemon, RemoteSession, RemoteTarget, Session } from "./ipc";
import { isFinishedStatus } from "./sessionStatus";

/**
 * Como a linha do Host em Configurações › Hosts SSH mostra o daemon remoto
 * (quadro 2 de RemotoR1). Só tradução do estado que o core guardou
 * (`remote::state`) em texto e botão; nenhuma decisão de instalar mora aqui.
 */
export type DaemonTone = "green" | "faint" | "amber" | "red";

export interface DaemonRow {
  tone: DaemonTone;
  /** Bolinha vazada: estado sem daemon de pé. */
  hollow: boolean;
  labelKey: string;
  labelParams?: Record<string, string>;
  /** O botão entre o estado e o Editar. */
  action: "install" | "allow" | null;
  /** O motivo na linha de baixo (slot `below`), com "Conferir de novo" quando cabe. */
  reason: { key: string; params?: Record<string, string>; recheck: boolean } | null;
  /** Instalado: a seta que abre o detalhe. */
  detail: boolean;
  /** "Remover do servidor" na linha do motivo: falha só da pasta de hooks,
   * com o binário conferido (o reparo de uma pasta mexida). */
  remove: boolean;
}

const COMPONENT_PATH: Record<Extract<RemoteDaemon, { state: "unsafe" }>["component"], string> = {
  home: "~",
  tyba_dir: "~/.tyba",
  install_dir: "~/.tyba/remote-server",
  binary: "~/.tyba/remote-server/tyba-ptyd",
};

/** `Darwin` do `uname` como o dono lê. */
function osLabel(os: string): string {
  return os === "Darwin" ? "macOS" : os;
}

export function daemonRow(host: RemoteHostDaemon | undefined): DaemonRow {
  const base = { action: null, reason: null, detail: false, remove: false } as const;
  if (host?.consent.kind === "never") {
    return { ...base, tone: "faint", hollow: true, labelKey: "remoteDaemonNever", action: "allow" };
  }
  const daemon = host?.checked?.daemon;
  if (!daemon) {
    return { ...base, tone: "faint", hollow: true, labelKey: "remoteDaemonUnchecked" };
  }
  switch (daemon.state) {
    case "installed":
      return {
        ...base,
        tone: "green",
        hollow: false,
        labelKey: "remoteDaemonInstalled",
        labelParams: { version: daemon.version },
        detail: true,
      };
    case "missing":
      return { ...base, tone: "faint", hollow: true, labelKey: "remoteDaemonMissing", action: "install" };
    case "unsupported":
      return {
        ...base,
        tone: "faint",
        hollow: true,
        labelKey: "remoteDaemonUnsupported",
        reason: {
          key: "remoteDaemonUnsupportedReason",
          params: { os: osLabel(daemon.os), arch: daemon.arch },
          recheck: false,
        },
      };
    case "no_hash_tool":
      return {
        ...base,
        tone: "faint",
        hollow: true,
        labelKey: "remoteDaemonUnsupported",
        reason: { key: "remoteDaemonNoHashReason", recheck: false },
      };
    case "unsafe": {
      const path = COMPONENT_PATH[daemon.component];
      return {
        ...base,
        tone: "red",
        hollow: false,
        labelKey: "remoteDaemonUnsafe",
        reason: {
          key: daemon.reason === "writable" ? "remoteDaemonUnsafeWritable" : "remoteDaemonUnsafeOther",
          params: { path, why: `remoteDaemonWhy_${daemon.reason}` },
          recheck: true,
        },
      };
    }
    case "failed":
      return {
        ...base,
        tone: "amber",
        hollow: false,
        labelKey: "remoteDaemonFailed",
        reason: { key: "remoteDaemonFailedReason", params: { detail: daemon.detail }, recheck: true },
        remove: daemon.remove != null,
      };
  }
}

/** "Linux x86_64" — o chip do cartão de consentimento. */
export function targetLabel(target: RemoteTarget): string {
  return {
    linux_x86_64: "Linux x86_64",
    linux_aarch64: "Linux aarch64",
    macos_x86_64: "macOS x86_64",
    macos_aarch64: "macOS arm64",
  }[target];
}

/** As sessões que o "Remover" conta: as do instalado, ou as da falha só dos hooks. */
export function removableSessions(daemon: RemoteHostDaemon | undefined): RemoteSession[] {
  const d = daemon?.checked?.daemon;
  if (d?.state === "installed") return d.sessions ?? [];
  if (d?.state === "failed") return d.remove ?? [];
  return [];
}

/** Sessões vivas e, delas, as anexadas em outro TYBA: o que o "Remover" encerra. */
export function liveCounts(sessions: RemoteSession[] | null | undefined): {
  alive: number;
  attached: number;
} {
  const alive = (sessions ?? []).filter((s) => s.alive);
  return { alive: alive.length, attached: alive.filter((s) => s.attached).length };
}

/** As sessões vivas que a confirmação do "Remover" mostra: o core só
 * encerra se as vivas no clique forem exatamente estas. */
export function confirmedSessionIds(daemon: RemoteHostDaemon | undefined): string[] {
  return removableSessions(daemon)
    .filter((s) => s.alive)
    .map((s) => s.id);
}

/** "hoje 14:03" ou "02/12 14:03": quando foi a última conferência. */
export function checkedAt(ms: number, now: number = Date.now()): { key: string; time: string; date: string } {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  const time = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const date = `${pad(d.getDate())}/${pad(d.getMonth() + 1)}`;
  return { key: new Date(now).toDateString() === d.toDateString() ? "remoteDaemonCheckedToday" : "remoteDaemonCheckedOn", time, date };
}

/** O cartão do daemon no pane de uma sessão integrada (quadros 1 e 3). */
export type PaneDaemonNote =
  | { kind: "offer"; hostId: string; target: RemoteTarget; busy: boolean }
  | { kind: "installed"; hostId: string; daemon: RemoteHostDaemon };

export type DaemonNoteAction = "install" | "always" | "not_now" | "never" | "got_it" | "quiet";

/** A pasta do socket sem a barra final ("/tmp/tyba-channel-1000"), como o aviso de linger cita. */
export function socketDirLabel(dir: string | null): string {
  if (!dir) return "";
  return dir.length > 1 ? dir.replace(/\/+$/, "") : dir;
}

/** O daemon do Host está pronto para abrir sessão (R2, decisão 2): instalado e conferido. */
export function daemonReady(daemon: RemoteHostDaemon | undefined): boolean {
  return daemon?.consent.kind !== "never" && daemon?.checked?.daemon.state === "installed";
}

/** Onde uma sessão do daemon está (coluna "Onde" do quadro 4 do RemotoR2). */
export type RemoteSessionWhere = "here" | "elsewhere" | "orbit" | "none";

/** Uma linha da lista de sessões do daemon, como ⌘T, paleta e Configurações mostram. */
export interface RemoteSessionRow {
  id: string;
  /** O `label` que o core já conferiu e redigiu; `null` sem nome. */
  label: string | null;
  /** O que a lista mostra como nome: o rótulo, ou o id curto. */
  name: string;
  shortId: string;
  size: string;
  alive: boolean;
  exitCode: number | null;
  where: RemoteSessionWhere;
  /** Pode virar uma aba aqui: viva, fora do Orbit de lá (decisão 4) e ainda
   * não aberta neste TYBA. Quem confere de verdade é o core, no "Abrir". */
  canOpen: boolean;
}

/** As sessões da lista do daemon em linhas. `here`: ids das sessões deste app. */
export function remoteSessionRows(
  sessions: RemoteSession[] | null | undefined,
  here: ReadonlySet<string>,
): RemoteSessionRow[] {
  return (sessions ?? []).map((s) => {
    const label = s.label?.trim() ? s.label.trim() : null;
    const shortId = s.id.slice(0, 8);
    const where: RemoteSessionWhere = here.has(s.id)
      ? "here"
      : s.orbit
        ? "orbit"
        : s.attached && s.alive
          ? "elsewhere"
          : "none";
    return {
      id: s.id,
      label,
      name: label ?? shortId,
      shortId,
      size: `${s.cols}×${s.rows}`,
      alive: s.alive,
      exitCode: s.exit_code,
      where,
      canOpen: s.alive && (where === "none" || where === "elsewhere"),
    };
  });
}

/** O que o ⌘T e a paleta listam embaixo do Host (quadro 3): as vivas que não
 * estão numa aba daqui, com as do Orbit de lá apagadas. */
export function promptSessionRows(rows: RemoteSessionRow[]): RemoteSessionRow[] {
  return rows.filter((r) => r.alive && r.where !== "here");
}

/**
 * Os ids que já são sessões deste app, para o ⌘T e Configurações não
 * oferecerem "Abrir" (espelho do `remote::open::taken` do core, que é quem
 * decide). Fica de fora só a desanexada: sessão de host encerrada e sem
 * pane, que o "Abrir" religa no mesmo id. Shell, agente ou SSH encerrados e
 * a de host encerrada que ainda tem aba continuam "daqui".
 */
export function hereSessionIds(
  sessions: readonly Session[],
  bound: ReadonlySet<string>,
): ReadonlySet<string> {
  return new Set(
    sessions
      .filter(
        (s) => !(s.kind.type === "remote" && isFinishedStatus(s.status) && !bound.has(s.id)),
      )
      .map((s) => s.id),
  );
}
