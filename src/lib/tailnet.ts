// A tela do tailnet (T7): o que ela mostra a partir do que o core manda.
// Puro e testado; a regra mora no core (`tailnet::service`), aqui só se
// escolhe o desenho de cada estado do quadro (T1–T3).

import type {
  RemoteSession,
  Session,
  SessionId,
  SessionKind,
  TailnetDevice,
  TailnetHere,
  TailnetPairingEvent,
  TailnetStatus,
} from "./ipc";
import { isFinishedStatus } from "./sessionStatus";

/** Os estados do grupo "Tailscale" (quadro T1a–T1e). `hidden`: sem a flag. */
export type TailnetCard =
  | { kind: "hidden" }
  | { kind: "off" }
  | { kind: "starting" }
  | { kind: "login"; url: string | null }
  | { kind: "expired"; url: string | null }
  | { kind: "approval" }
  | { kind: "on" }
  | { kind: "failed"; reason: string };

export function tailnetCard(status: TailnetStatus | null): TailnetCard {
  if (!status || !status.enabled) return { kind: "hidden" };
  const n = status.node;
  switch (n.state) {
    case "off":
      return { kind: "off" };
    case "starting":
      return { kind: "starting" };
    case "needsLogin":
      return status.relogin ? { kind: "expired", url: n.url } : { kind: "login", url: n.url };
    case "needsApproval":
      return { kind: "approval" };
    case "running":
      return { kind: "on" };
    case "failed":
      return { kind: "failed", reason: n.reason };
  }
}

/** O interruptor "Entrar no tailnet": ligado em tudo menos `off`. */
export function switchOn(card: TailnetCard): boolean {
  return card.kind !== "hidden" && card.kind !== "off";
}

/**
 * A URL de login com o host separado do resto, para o host ir em negrito
 * (quadro T1b). O core já validou (https, coordenador oficial).
 */
export function splitLoginUrl(url: string): { host: string; rest: string } {
  const m = /^(https:\/\/[^/]+)(.*)$/.exec(url);
  return m ? { host: m[1], rest: m[2] } : { host: "", rest: url };
}

/** Dias inteiros até `iso` (arredonda para cima); `null` sem data ou já passou. */
export function daysUntil(iso: string | null, now: number = Date.now()): number | null {
  if (!iso) return null;
  const t = Date.parse(iso);
  if (Number.isNaN(t) || t <= now) return null;
  return Math.ceil((t - now) / 86_400_000);
}

/** O estado de um aparelho na lista (quadro T2a). */
export type DeviceState = "connected" | "paired" | "repair";

export function deviceState(d: TailnetDevice): DeviceState {
  if (d.needsRepair) return "repair";
  return d.connectedHere > 0 ? "connected" : "paired";
}

/** Quantos aparelhos estão conectados aqui agora ("Escutando", T1c). */
export function connectedDevices(devices: TailnetDevice[]): number {
  return devices.filter((d) => !d.needsRepair && d.connectedHere > 0).length;
}

/**
 * A direção de um pareamento, daqui (quadro ParearAparelho22, Q4): quem
 * decide é o core (`access`); a tela só escolhe a etiqueta e a ação.
 * "Acessa este": ele abre sessões aqui, e é isso que "Revogar" tira.
 */
export function accessesThis(d: Pick<TailnetDevice, "access">): boolean {
  return d.access !== "outgoing";
}

/** "Este acessa": só esses viram cartão em Conexões (Q4, escolha 12). */
export function reachableFromHere(d: Pick<TailnetDevice, "access">): boolean {
  return d.access !== "incoming";
}

/** O nome a mostrar de um aparelho: o que o dono deu lá (T7b), o do nó, ou o id do nó. */
export function deviceName(d: Pick<TailnetDevice, "label" | "name" | "stableNodeId">): string {
  return d.label ?? d.name ?? d.stableNodeId;
}

/** O teto do nome do aparelho no core (`pairing::LABEL_MAX`), em `char`. */
export const LABEL_MAX = 40;

/**
 * O tamanho do nome como o core conta (`chars().count()`, pontos de
 * código), depois de tirar o espaço das pontas. O `maxLength` do `<input>`
 * conta unidades UTF-16 e recusaria um emoji que o core aceita.
 */
export function labelLength(raw: string): number {
  return Array.from(raw.trim()).length;
}

/** O prefixo do `hostId` de um aparelho pareado (`remote::link::TAILNET_PREFIX`). */
export const TAILNET_PREFIX = "tailnet:";

export function isTailnetHost(hostId: string | null | undefined): boolean {
  return !!hostId && hostId.startsWith(TAILNET_PREFIX);
}

/**
 * O aparelho do tailnet que um workspace usa: o `host_id` da primeira sessão
 * `remote` com `tailnet:` entre as dele. É o contexto que o grupo da lateral
 * mostra e que split, aba nova e "+" herdam. `remote` de host SSH (R2) não
 * entra: esse segue pelo caminho do SSH.
 */
export function tailnetHostOf(kinds: Iterable<SessionKind | null | undefined>): string | null {
  for (const kind of kinds) {
    if (kind?.type === "remote" && isTailnetHost(kind.host_id)) return kind.host_id;
  }
  return null;
}

/** O rótulo do grupo do aparelho na lateral: o mesmo nome do card de Conexões. */
export function tailnetDeviceLabel(
  hostId: string,
  devices: readonly TailnetDevice[],
  fallback: string,
): string {
  const d = devices.find((x) => x.id === hostId);
  return d ? deviceName(d) : fallback;
}

/** As sessões que a revogação de `device` fecha: as que ele abriu aqui (T2b). */
export function revokedSessions(here: TailnetHere[], device: string): TailnetHere[] {
  return here.filter((h) => h.device === device && h.opened);
}

/** Um aparelho que está aqui agora (T4g, "Quem está aqui"). */
export interface PresentDevice {
  device: string;
  /** `null`: sem nome (a tela diz "aparelho"); nunca a chave crua. */
  name: string | null;
  login: string | null;
  /** Segundos Unix da primeira entrada que ainda vale. */
  since: number | null;
  sessions: string[];
}

/** Os aparelhos ligados a sessões deste lado agora, na ordem de chegada. */
export function presentDevices(here: TailnetHere[]): PresentDevice[] {
  const out: PresentDevice[] = [];
  for (const h of here) {
    if (!h.here) continue;
    let d = out.find((x) => x.device === h.device);
    if (!d) {
      d = { device: h.device, name: h.name, login: h.login, since: h.since, sessions: [] };
      out.push(d);
    }
    if (h.since !== null && (d.since === null || h.since < d.since)) d.since = h.since;
    if (!d.sessions.includes(h.sessionId)) d.sessions.push(h.sessionId);
  }
  return out.sort((a, b) => (a.since ?? 0) - (b.since ?? 0));
}

/** "14:02": a hora local de um instante em segundos Unix ("desde 14:02"). */
export function clockTime(unixSeconds: number): string {
  const d = new Date(unixSeconds * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Quem está na sessão `id` agora (a faixa e a etiqueta da lateral, T4g). */
export function presentIn(here: TailnetHere[], id: string): TailnetHere[] {
  return here.filter((h) => h.here && h.sessionId === id);
}

/**
 * As abas daqui abertas em cada aparelho pareado (sessões no daemon de lá,
 * no ar e não encerradas): o "N sessões" e o "Abrir" do cartão (T4a).
 */
export function liveTailnetSessions(sessions: readonly Session[]): Map<string, SessionId[]> {
  const out = new Map<string, SessionId[]>();
  for (const s of sessions) {
    if (s.kind.type !== "remote" || !isTailnetHost(s.kind.host_id)) continue;
    const live = s.connection === undefined || s.connection === "live";
    if (!live || isFinishedStatus(s.status)) continue;
    out.set(s.kind.host_id, [...(out.get(s.kind.host_id) ?? []), s.id]);
  }
  return out;
}

/** O botão do cartão de um aparelho em Conexões (T4a, escolha 14). */
export type DeviceAction = "open" | "connect" | "pair";

export function deviceAction(d: TailnetDevice, liveTabs: number): DeviceAction {
  if (d.needsRepair) return "pair";
  return liveTabs > 0 ? "open" : "connect";
}

/**
 * As sessões de lá que "Abrir" lista (T4b): vivas e fora do Orbit (o core já
 * marca `orbit`; o portão do outro lado nem as manda).
 */
export function openableSessions(list: RemoteSession[]): RemoteSession[] {
  return list.filter((s) => s.alive && !s.orbit);
}

/** O teto do core (`pairing::MAX_DEVICES`): no 64º, "Parear" desliga. */
export const MAX_DEVICES = 64;

/** O erro do core que diz que a lista de aparelhos não abre (T2c). */
export function pairingsBroken(reason: string | null | undefined): boolean {
  return !!reason && reason.startsWith("pairings_") && reason !== "pairings_full";
}

/**
 * Se "Recomeçar lista" vale: só para erro de conteúdo (o core recusa o
 * resto; `pairings_file` pode ser I/O passageiro).
 */
export function pairingsResettable(reason: string | null | undefined): boolean {
  return reason === "pairings_corrupt" || reason === "pairings_version";
}

/** O texto do motivo de um nó que não subiu (T1e): chave i18n conhecida ou genérica. */
export function nodeFailureKey(reason: string): string {
  const head = reason.split(":")[0];
  const known: Record<string, string> = {
    integrity: "tailnetFailIntegrity",
    no_hash: "tailnetFailIntegrity",
    binary_perms: "tailnetFailIntegrity",
    missing: "tailnetFailMissing",
    unsupported: "tailnetFailUnsupported",
    busy: "tailnetFailBusy",
    state_dir: "tailnetFailStateDir",
    state_dir_swapped: "tailnetFailStateDir",
    state_base: "tailnetFailStateDir",
    bad_login_url: "tailnetFailLoginUrl",
    pairings_corrupt: "tailnetFailPairings",
    pairings_file: "tailnetFailPairings",
    pairings_version: "tailnetFailPairings",
  };
  return known[head] ?? "tailnetFailGeneric";
}

// --- pareamento (T3) ---------------------------------------------------------

export type PairSide = "respond" | "initiate";

/** O diálogo de pareamento de um lado, montado pelos eventos do core. */
export interface PairState {
  attempt: number | null;
  step: "start" | "waiting" | "sas" | "paired" | "failed";
  /** Quando a janela fecha (ms desde a época); só quem atende tem. */
  deadline: number | null;
  /** O tamanho da janela, para o anel da contagem. */
  window: number | null;
  sas: string | null;
  peerName: string | null;
  /** O nome que o dono deu ao aparelho lá (T7b); mostrar antes do do nó. */
  peerLabel: string | null;
  /** A conta do par, do WhoIs ("nome · conta", T3c). */
  peerLogin: string | null;
  /** Este lado já confirmou e espera o outro (T3d). */
  confirmed: boolean;
  /** O outro lado já confirmou (escolha 31). */
  peerConfirmed: boolean;
  device: TailnetDevice | null;
  failure: string | null;
  /** Conexões a mais recusadas na mesma janela (T3 f5). */
  refused: string[];
}

export const PAIR_START: PairState = {
  attempt: null,
  step: "start",
  deadline: null,
  window: null,
  sas: null,
  peerName: null,
  peerLabel: null,
  peerLogin: null,
  confirmed: false,
  peerConfirmed: false,
  device: null,
  failure: null,
  refused: [],
};

export type PairAction =
  | { type: "begin"; attempt: number }
  | { type: "event"; event: TailnetPairingEvent; now: number }
  | { type: "confirmed" }
  | { type: "reset" };

/**
 * Aplica um evento do core à tela de uma tentativa. Eventos de outra
 * tentativa são ignorados; `refused` (uma conexão a mais) não muda o passo,
 * só fica anotado. Fim (`paired`/`failed`) não volta atrás.
 */
export function pairReducer(state: PairState, action: PairAction): PairState {
  switch (action.type) {
    case "reset":
      return PAIR_START;
    case "begin":
      return { ...PAIR_START, attempt: action.attempt, step: "waiting" };
    case "confirmed":
      return state.step === "sas" ? { ...state, confirmed: true } : state;
    case "event": {
      const e = action.event;
      if (state.attempt === null || e.attempt !== state.attempt) return state;
      if (state.step === "paired" || state.step === "failed") return state;
      switch (e.phase) {
        case "waiting":
          return {
            ...state,
            step: "waiting",
            deadline: action.now + e.expiresInMs,
            window: e.expiresInMs,
          };
        case "sas":
          return {
            ...state,
            step: "sas",
            sas: e.code,
            peerName: e.peerName,
            peerLabel: e.peerLabel,
            peerLogin: e.peerLogin,
            confirmed: false,
            peerConfirmed: false,
          };
        case "peerConfirmed":
          return { ...state, peerConfirmed: true };
        case "paired":
          return { ...state, step: "paired", device: e.device };
        case "failed":
          return { ...state, step: "failed", failure: e.code };
        case "refused":
          return { ...state, refused: [...state.refused, e.code] };
      }
    }
  }
  return state;
}

/**
 * Para onde vai um evento de pareamento que chega: `buffer` enquanto o
 * `invoke` que abre a tentativa não voltou (o `waiting` da nova chega antes
 * do id, inclusive na segunda janela, quando ainda há um id velho);
 * `apply` com uma tentativa de pé; `drop` de outro lado ou com a direção
 * ainda por escolher (`null`, a pergunta do diálogo único).
 */
export function routePairEvent(
  opening: boolean,
  attempt: number | null,
  event: TailnetPairingEvent,
  side: PairSide | null,
): "buffer" | "apply" | "drop" {
  if (side === null || event.side !== side) return "drop";
  if (opening || attempt === null) return "buffer";
  return "apply";
}

/** "482 913": os 6 dígitos em dois grupos de 3 (quadro T3c). */
export function sasGroups(code: string): [string, string] {
  const digits = code.replace(/\D/g, "").padStart(6, "0").slice(-6);
  return [digits.slice(0, 3), digits.slice(3)];
}

/** "1:42" e o quanto da janela resta (0–1), a partir do prazo. */
export function countdown(
  deadline: number,
  window: number,
  now: number,
): { text: string; left: number } {
  const ms = Math.max(0, deadline - now);
  const s = Math.ceil(ms / 1000);
  return {
    text: `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`,
    left: window > 0 ? Math.min(1, ms / window) : 0,
  };
}

/** Como cada falha aparece (quadros f1–f5): tom do contorno, ícone e texto. */
export interface PairFailure {
  tone: "red" | "amber";
  icon: "xCircle" | "hourglass" | "warnCircle" | "prohibit" | "warning";
  title: string;
  body: string;
}

/**
 * O texto de uma falha para o lado `side`. `cancelled` é quem cancelou aqui;
 * `remote_cancelled`, o outro lado (f1/f3). Chaves i18n.
 */
export function pairFailure(code: string, side: PairSide): PairFailure {
  const head = code.split(":")[0];
  if (code === "cancelled") {
    return { tone: "amber", icon: "warnCircle", title: "tailnetPairCancelledTitle", body: "tailnetPairCancelledBody" };
  }
  if (code === "remote_cancelled") {
    return {
      tone: "amber",
      icon: "warnCircle",
      title: "tailnetPairPeerCancelledTitle",
      body: "tailnetPairPeerCancelledBody",
    };
  }
  if (code === "peer_version") {
    // O outro aparelho tem um TYBA que pareia de outro jeito (T7b).
    return { tone: "red", icon: "xCircle", title: "tailnetPairVersionTitle", body: "tailnetPairVersionBody" };
  }
  if (code === "window_expired") {
    return { tone: "amber", icon: "hourglass", title: "tailnetPairExpiredTitle", body: "tailnetPairExpiredBody" };
  }
  if (code === "timed_out") {
    return { tone: "amber", icon: "hourglass", title: "tailnetPairTimedOutTitle", body: "tailnetPairTimedOutBody" };
  }
  if (code === "window_closed") {
    return { tone: "red", icon: "xCircle", title: "tailnetPairWindowClosedTitle", body: "tailnetPairWindowClosedBody" };
  }
  if (head === "dial") {
    // Quem disca não achou o nome no tailnet (ou ele não atende).
    return { tone: "red", icon: "xCircle", title: "tailnetPairNotFoundTitle", body: "tailnetPairNotFoundBody" };
  }
  if (head === "refused" && side === "initiate") {
    // Quem disca recusou o outro pelo WhoIs dele: não há janela nisso.
    const why = code.split(":")[1] ?? "";
    const titles: Record<string, string> = {
      other_user: "tailnetPairNotYoursOtherUser",
      tagged: "tailnetPairNotYoursTagged",
      shared: "tailnetPairNotYoursShared",
    };
    return {
      tone: "red",
      icon: "prohibit",
      title: titles[why] ?? "tailnetPairNotYoursOther",
      body: "tailnetPairNotYoursBody",
    };
  }
  if (head === "refused") {
    const why = code.split(":")[1] ?? "";
    const titles: Record<string, string> = {
      other_user: "tailnetPairRefusedOtherUser",
      tagged: "tailnetPairRefusedTagged",
      shared: "tailnetPairRefusedShared",
    };
    return {
      tone: "red",
      icon: "prohibit",
      title: titles[why] ?? "tailnetPairRefusedOther",
      body: "tailnetPairRefusedBody",
    };
  }
  if (side === "initiate" && (head === "handshake" || head === "channel")) {
    // Quem disca não distingue "janela fechada lá" de rede: o portão fecha
    // sem um byte quando não há janela.
    return { tone: "red", icon: "xCircle", title: "tailnetPairNoWindowTitle", body: "tailnetPairNoWindowBody" };
  }
  return { tone: "red", icon: "xCircle", title: "tailnetPairFailedTitle", body: "tailnetPairFailedBody" };
}

/**
 * O código de uma recusa do core (`tailnet.failed{reason}` → `reason`,
 * `tailnet.disabled` → `disabled`). `null` para erro que não é do tailnet.
 */
export function failureReason(err: unknown): string | null {
  let v: unknown = err;
  if (typeof v === "string") {
    try {
      v = JSON.parse(v);
    } catch {
      return null;
    }
  }
  if (typeof v !== "object" || v === null) return null;
  const e = v as { code?: unknown; params?: Record<string, unknown> };
  if (e.code === "tailnet.disabled") return "disabled";
  if (e.code === "tailnet.failed" && typeof e.params?.reason === "string") return e.params.reason;
  return null;
}
