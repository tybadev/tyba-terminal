import type {
  AwaitingReason,
  CanoFailure,
  RemoteInstall,
  ObservedAgent,
  RemoteAgent,
  Session,
  SessionId,
  SessionStatus,
  TurnDigest,
} from "./ipc";
import { sameAgentUsage } from "./agentUsage";

/**
 * Há quanto tempo o turno que roda começou, a partir do instante que o core
 * mandou, sem o tempo em que o dono o deixou pausado (parado enquanto
 * pausado). `null` quando a sessão não está rodando ou o core não viu o começo.
 */
export const turnElapsedMs = (
  session: Pick<Session, "status" | "turn_started_at_ms" | "paused_at_ms" | "paused_ms">,
  now: number,
): number | null =>
  session.status.state === "running" && session.turn_started_at_ms != null
    ? Math.max(
        0,
        (session.paused_at_ms ?? now) - session.turn_started_at_ms - (session.paused_ms ?? 0),
      )
    : null;

export const isFinishedStatus = (status: SessionStatus): boolean =>
  status.state === "exited" || status.state === "failed";

export const sameSessionStatus = (
  a: SessionStatus,
  b: SessionStatus,
): boolean => {
  if (a.state !== b.state) return false;
  switch (a.state) {
    case "awaiting_input": {
      const other = b as typeof a;
      return a.hint === other.hint && a.reason === other.reason;
    }
    case "idle":
      return a.summary === (b as typeof a).summary;
    case "exited":
      return a.code === (b as typeof a).code;
    case "failed":
      return a.reason === (b as typeof a).reason;
    default:
      return true;
  }
};

/**
 * Guarda de exaustividade: se o core ganhar um `AwaitingReason` novo, o `tsc`
 * falha aqui em vez de o motivo cair calado no rótulo de outro.
 */
const unhandledReason = (reason: never): never => {
  throw new Error(`AwaitingReason sem tratamento: ${String(reason)}`);
};

/**
 * O rótulo de cada motivo de espera. `native_prompt` tem o seu: o Claude está
 * parado no prompt nativo pedindo permissão — não é uma pergunta aberta
 * (`reply`), e tratá-lo como tal apagaria o "precisa de você" (R5).
 */
export const awaitingLabelKey = (reason: AwaitingReason): string => {
  switch (reason) {
    case "approval":
      return "sessionBlocked";
    case "native_prompt":
      return "sessionNeedsPermission";
    case "reply":
      return "sessionAwaiting";
    default:
      return unhandledReason(reason);
  }
};

/**
 * O agente está parado esperando uma **decisão** (aprovar ou negar), não uma
 * resposta em texto? Vermelho do TYBA e prompt nativo do Claude têm o mesmo
 * peso (R5): os dois bloqueiam o agente até alguém decidir.
 */
export const awaitsDecision = (reason: AwaitingReason): boolean => {
  switch (reason) {
    case "approval":
    case "native_prompt":
      return true;
    case "reply":
      return false;
    default:
      return unhandledReason(reason);
  }
};

export interface StatusVisual {
  dotClass: string;
  textClass: string;
  labelKey: string;
  rank: number;
}

export const statusVisual = (
  status: SessionStatus,
  attention: boolean,
): StatusVisual | null => {
  switch (status.state) {
    case "failed":
      return {
        dotClass: "bg-tyba-red-fill",
        textClass: "text-tyba-red",
        labelKey: "sessionFailed",
        rank: 4,
      };
    case "awaiting_input":
      return {
        dotClass:
          "bg-tyba-amber-fill [box-shadow:var(--tyba-glow-amber)] tyba-pulse",
        textClass: "text-tyba-amber",
        labelKey: awaitingLabelKey(status.reason),
        rank: 3,
      };
    case "idle":
      if (!attention) return null;
      return {
        dotClass: "bg-tyba-green-fill",
        textClass: "text-tyba-green",
        labelKey: "sessionFinished",
        rank: 2,
      };
    case "running":
      return {
        dotClass:
          "bg-tyba-blue [box-shadow:var(--tyba-glow-blue)] tyba-pulse",
        textClass: "text-tyba-blue",
        labelKey: "sessionInProgress",
        rank: 1,
      };
    case "exited":
      return null;
  }
};

/**
 * "Subagentes trabalhando" no lugar de "em andamento" quando o core diz que a
 * sessão roda só por subagente (`Session.subagents_working`: o turno do
 * orquestrador acabou). Só troca o rótulo do estado "rodando": esperar alguém,
 * falhar ou concluir dizem o que dizem.
 */
export const withSubagentsReason = <T extends StatusVisual | null>(
  visual: T,
  subagentsWorking: boolean,
): T =>
  visual && subagentsWorking && visual.labelKey === "sessionInProgress"
    ? { ...visual, labelKey: "sessionSubagentsWorking" }
    : visual;

/**
 * O selo de atenção de uma aba: a sessão da aba que está esperando alguém
 * (`awaiting_input`), com a espera por decisão (vermelho, prompt nativo) antes
 * da espera por resposta. `null` quando ninguém ali espera.
 *
 * Só `awaiting_input` acende o selo — trabalhando, concluído e falhou já têm
 * sinal próprio na barra lateral; na aba o selo diz uma coisa só: "parou por
 * sua causa".
 */
export const tabAttention = (
  sessions: ReadonlyArray<Session | undefined>,
): StatusVisual | null => {
  let pick: (SessionStatus & { state: "awaiting_input" }) | null = null;
  for (const session of sessions) {
    // Na aba de host, o agente espera pelo hook do servidor; o `status` dela
    // é o do shell (escolha 17 do SshAgenteRemoto).
    const status = session?.remote_agent?.status ?? session?.status;
    if (status?.state !== "awaiting_input") continue;
    if (!pick || (awaitsDecision(status.reason) && !awaitsDecision(pick.reason))) {
      pick = status;
    }
  }
  return pick ? statusVisual(pick, false) : null;
};

/**
 * O palpite de tela mudou?
 *
 * Precisa existir porque `observed` NÃO mexe no `status`: um shell com um
 * agente cru dentro fica `running` do primeiro ao último segundo, e a atenção
 * também não se mexe. Comparar só status e atenção é declarar "nada mudou"
 * justamente quando o agente apareceu.
 */
export const sameObserved = (
  a: ObservedAgent | null | undefined,
  b: ObservedAgent | null | undefined,
): boolean => {
  if (!a || !b) return !a && !b;
  return a.agent === b.agent && a.state === b.state;
};

/** O estado do agente remoto mudou? Mesmo motivo do [`sameObserved`]: ele
 *  não mexe no `status` da sessão. */
export const sameRemoteAgent = (
  a: RemoteAgent | null | undefined,
  b: RemoteAgent | null | undefined,
): boolean => {
  if (!a || !b) return !a && !b;
  return (
    sameSessionStatus(a.status, b.status) &&
    a.tool_name === b.tool_name &&
    a.subagents_working === b.subagents_working &&
    a.note === b.note &&
    a.unseen === b.unseen
  );
};

/** S5: a fase da instalação do agente na aba de host. */
const sameRemoteInstall = (
  a: RemoteInstall | null | undefined,
  b: RemoteInstall | null | undefined,
): boolean => {
  if (!a || !b) return !a && !b;
  if (a.state !== b.state) return false;
  return a.state !== "failed" || b.state !== "failed" || a.detail === b.detail;
};

export const sameCanoFailure = (
  a: CanoFailure | null | undefined,
  b: CanoFailure | null | undefined,
): boolean => {
  if (!a || !b) return !a && !b;
  return a.reason === b.reason && a.detail === b.detail;
};

/** O mesmo resumo: o core só o reemite com `seq` novo ou quando o custo do
 *  fim do turno chega. */
export const sameTurnDigest = (
  a: TurnDigest | null | undefined,
  b: TurnDigest | null | undefined,
): boolean => {
  if (!a || !b) return !a && !b;
  return a.seq === b.seq && a.cost_usd === b.cost_usd && a.tokens === b.tokens;
};

/**
 * A sessão atualizada, ou `null` quando o evento não traz novidade.
 *
 * Mora aqui, e não dentro do listener no `App`, por dois motivos: é decisão,
 * não renderização (princípio 1 — o webview é burro), e porque dentro do
 * `setSessions` nenhum teste alcançava. Foi exatamente ali que o `observed` se
 * perdeu: o listener comparava status e atenção para decidir se havia
 * novidade, e depois copiava **só** esses dois campos. As duas metades
 * ignoravam `observed`, então um agente descoberto na tela nunca chegava à
 * lista de agentes — enquanto a faixa âmbar, que vem por outro canal, dizia
 * que ele estava lá.
 */
export const mergeSessionUpdate = (
  current: Session,
  incoming: Session,
): Session | null => {
  // Sessão que já terminou não ressuscita por evento atrasado. Só a
  // reabertura que o core declara (época nova) a traz de volta.
  const reopened = (incoming.epoch ?? 0) > (current.epoch ?? 0);
  if (isFinishedStatus(current.status) && !isFinishedStatus(incoming.status) && !reopened) {
    return null;
  }
  // Evento de uma época anterior chegando depois da reabertura: velho.
  if ((incoming.epoch ?? 0) < (current.epoch ?? 0)) return null;
  if (
    !reopened &&
    sameSessionStatus(current.status, incoming.status) &&
    current.attention === incoming.attention &&
    sameObserved(current.observed, incoming.observed) &&
    sameRemoteAgent(current.remote_agent, incoming.remote_agent) &&
    sameRemoteInstall(current.remote_install, incoming.remote_install) &&
    current.connection === incoming.connection &&
    sameCanoFailure(current.connection_failure, incoming.connection_failure) &&
    sameAgentUsage(current.agent_usage, incoming.agent_usage) &&
    sameTurnDigest(current.last_turn, incoming.last_turn) &&
    Boolean(current.turn_open) === Boolean(incoming.turn_open) &&
    (current.turn_started_at_ms ?? null) === (incoming.turn_started_at_ms ?? null) &&
    (current.turn_prompt ?? null) === (incoming.turn_prompt ?? null) &&
    (current.paused_at_ms ?? null) === (incoming.paused_at_ms ?? null) &&
    (current.paused_ms ?? 0) === (incoming.paused_ms ?? 0) &&
    (current.waiting_since_ms ?? null) === (incoming.waiting_since_ms ?? null) &&
    Boolean(current.shell_resume_offer) === Boolean(incoming.shell_resume_offer) &&
    // Perfis: o `cd` (gancho) e o fixar sem reabrir mudam só o perfil; sem
    // a comparação o evento era descartado e a aba não mostrava o perfil.
    sameJson(current.profile, incoming.profile) &&
    sameJson(current.profile_mode, incoming.profile_mode) &&
    sameJson(current.profile_hint, incoming.profile_hint)
  ) {
    return null;
  }
  return {
    ...current,
    status: incoming.status,
    attention: incoming.attention,
    observed: incoming.observed ?? null,
    remote_agent: incoming.remote_agent ?? null,
    remote_install: incoming.remote_install ?? null,
    agent_usage: incoming.agent_usage ?? null,
    last_turn: incoming.last_turn ?? null,
    turn_open: incoming.turn_open ?? false,
    turn_started_at_ms: incoming.turn_started_at_ms ?? null,
    turn_prompt: incoming.turn_prompt ?? null,
    paused_at_ms: incoming.paused_at_ms ?? null,
    paused_ms: incoming.paused_ms ?? 0,
    waiting_since_ms: incoming.waiting_since_ms ?? null,
    shell_resume_offer: incoming.shell_resume_offer ?? false,
    connection: incoming.connection,
    connection_failure: incoming.connection_failure ?? null,
    epoch: incoming.epoch ?? current.epoch,
    profile: incoming.profile ?? null,
    profile_mode: incoming.profile_mode ?? current.profile_mode,
    profile_hint: incoming.profile_hint ?? null,
  };
};

/** Igualdade de campo pequeno vindo do core (perfil, modo, dica). */
const sameJson = (a: unknown, b: unknown): boolean =>
  JSON.stringify(a ?? null) === JSON.stringify(b ?? null);

/**
 * Hosts com alguma SSH Session ainda em `connecting`. O card mostra
 * "Conectando…" a partir daqui — estado do core, não do clique.
 */
export const connectingHostIds = (sessions: Session[]): Set<string> => {
  const ids = new Set<string>();
  for (const s of sessions) {
    if (s.kind.type === "ssh" && s.connection === "connecting") {
      ids.add(s.kind.host_id);
    }
  }
  return ids;
};

/**
 * SSH Sessions conectadas (`live`, ainda não encerradas) por Host, na ordem
 * da lista do core. O cartão de Conexões SSH mostra "Conectado · N sessões"
 * e o "Abrir" vai para a primeira.
 */
export const liveSessionsByHost = (sessions: Session[]): Map<string, SessionId[]> => {
  const byHost = new Map<string, SessionId[]>();
  for (const s of sessions) {
    if (s.kind.type !== "ssh" || s.connection !== "live" || isFinishedStatus(s.status)) {
      continue;
    }
    byHost.set(s.kind.host_id, [...(byHost.get(s.kind.host_id) ?? []), s.id]);
  }
  return byHost;
};

/** O ícone de estado que substitui a palavra no cartão da barra lateral. */
export type StatusGlyph = "progress" | "done" | "waiting" | "failed" | "resting";

/**
 * Qual ícone diz o estado, a partir do rótulo que já existe: a palavra vira
 * dica e leitor de tela, o cartão mostra só a forma. Rótulo desconhecido cai
 * no círculo vazio — nunca afirma um estado que não sabe.
 */
export const statusGlyph = (labelKey: string): StatusGlyph => {
  switch (labelKey) {
    case "sessionInProgress":
    case "sessionSubagentsWorking":
      return "progress";
    case "sessionFinished":
      return "done";
    case "sessionBlocked":
    case "sessionNeedsPermission":
    case "sessionAwaiting":
      return "waiting";
    case "sessionFailed":
      return "failed";
    default:
      return "resting";
  }
};

/**
 * Sessões que entram na lista: a de mesmo id é trocada no lugar, a nova vai
 * ao fim. Uma sessão nunca aparece duas vezes (o efeito de blocos assina por
 * sessão, e uma repetida duplicaria cada bloco).
 */
export const upsertSession = (
  list: readonly Session[],
  ...incoming: readonly Session[]
): Session[] => {
  const next = [...list];
  for (const s of incoming) {
    const i = next.findIndex((c) => c.id === s.id);
    if (i >= 0) next[i] = s;
    else next.push(s);
  }
  return next;
};

/**
 * A sessão que um comando devolveu (o "Abrir" de uma de host) entrando na
 * lista. Passa pela mesma regra de época dos eventos: a época nova (a
 * reabertura) entra inteira; na mesma época, um encerrado que o evento já
 * trouxe segura contra a cópia viva que chegou depois.
 */
export const applySessionFromCommand = (
  list: readonly Session[],
  incoming: Session,
): Session[] => {
  const current = list.find((s) => s.id === incoming.id);
  if (!current) return [...list, incoming];
  const next =
    (incoming.epoch ?? 0) > (current.epoch ?? 0)
      ? incoming
      : mergeSessionUpdate(current, incoming);
  return next ? list.map((s) => (s.id === incoming.id ? next : s)) : [...list];
};
