import type {
  ApprovalDecision,
  ApprovalRequest,
  NotificationEntry,
  RiskLevel,
  Session,
  SessionId,
} from "./ipc";
import { hasTurnDiff } from "./gitScreen";

export type NotificationKind = "approval";

export interface ApprovalNotification {
  kind: "approval";
  id: number;
  approval: ApprovalRequest;
}

export type NotificationItem = ApprovalNotification;

export const RISK_DOT: Record<RiskLevel, string> = {
  green: "bg-tyba-green-fill",
  yellow: "bg-tyba-amber-fill",
  red: "bg-tyba-red-fill",
};

export const RISK_LABEL: Record<RiskLevel, string> = {
  green: "riskGreen",
  yellow: "riskYellow",
  red: "riskRed",
};

export function toNotificationItems(
  approvals: ApprovalRequest[],
): NotificationItem[] {
  return approvals.map((approval) => ({
    kind: "approval",
    id: approval.id,
    approval,
  }));
}

export function availableApprovalActions(
  risk: RiskLevel,
): ApprovalDecision[] {
  return risk === "red"
    ? ["approved", "denied"]
    : ["approved", "denied", "approved_always"];
}

export function canAlwaysAllow(risk: RiskLevel): boolean {
  return availableApprovalActions(risk).includes("approved_always");
}

// O conjunto de ações é a fonte única para as duas superfícies (toast e
// painel de notificações) — cada uma renderiza a partir daqui, nunca lista
// os próprios rótulos, senão a divergência que motivou o unificar volta.
export type ApprovalActionId =
  | "approve"
  | "alwaysAllow"
  | "deny"
  | "denyWithReason";

export interface ApprovalAction {
  id: ApprovalActionId;
  labelKey: string;
}

export function approvalActions(risk: RiskLevel): ApprovalAction[] {
  const actions: ApprovalAction[] = [{ id: "approve", labelKey: "approve" }];
  if (canAlwaysAllow(risk)) {
    actions.push({ id: "alwaysAllow", labelKey: "alwaysAllow" });
  }
  actions.push({ id: "deny", labelKey: "deny" });
  actions.push({ id: "denyWithReason", labelKey: "approvalChoiceNo" });
  return actions;
}

// A decisão em si — risco vermelho, gate de confirmação, chamada a
// resolveApproval — é o gate de segurança e não muda com o unificar. As
// duas superfícies chamam esta mesma função pura para decidir o que fazer;
// só o efeito retornado é que cada uma executa (armar confirmação local ou
// resolver de fato), nunca a regra em si.
export type ApprovalEffect =
  | { type: "armRedConfirm"; requestId: number }
  | {
      type: "resolve";
      requestId: number;
      decision: ApprovalDecision;
      feedback?: string;
    };

export function decideApproval(params: {
  request: ApprovalRequest;
  decision: ApprovalDecision;
  confirmingId: number | null;
  feedback?: string;
}): ApprovalEffect {
  const { request, decision, confirmingId, feedback } = params;
  if (
    decision === "approved" &&
    request.risk === "red" &&
    confirmingId !== request.id
  ) {
    return { type: "armRedConfirm", requestId: request.id };
  }
  return feedback === undefined
    ? { type: "resolve", requestId: request.id, decision }
    : { type: "resolve", requestId: request.id, decision, feedback };
}

// A aprovação é acionável em UM lugar só, sem exceção — não só toast vs.
// painel de notificações, mas qualquer superfície que já a mostra ao vivo
// (a fila de agentes inclusa). Cada superfície aberta contribui com os ids
// que ELA de fato renderiza, nunca com "todos os pendentes" por padrão: o
// painel é 1:1 (mostra todo approval), mas a fila colapsa pra um por sessão
// — esconder todos os pendentes enquanto só a fila está aberta deixaria um
// pedido sem NENHUM ponto de ação visível (agentQueueVisibleApprovalIds em
// lib/agentsBoard é quem sabe quais são esses ids). O painel vermelho
// dentro da sessão também contribui — só com os pedidos que um painel NA
// TELA mostra (panelVisibleApprovalIds em lib/approvalPanel).
export function hiddenApprovalIds(params: {
  approvals: ApprovalRequest[];
  notificationsOpen: boolean;
  agentQueueOpen: boolean;
  agentQueueVisibleIds: ReadonlySet<number>;
  sessionPanelIds?: ReadonlySet<number>;
  /** Os que o painel de agentes NA TELA deixa aprovar na linha do subagente
   * (`agentsPanelActionableIds`). */
  agentsPanelIds?: ReadonlySet<number>;
  /** Os que a cápsula de um nó do canvas NA TELA mostra (`visibleCardApprovalIds`). */
  nodeCardIds?: ReadonlySet<number>;
}): Set<number> {
  const ids = new Set<number>();
  if (params.notificationsOpen) {
    for (const approval of params.approvals) ids.add(approval.id);
  }
  if (params.agentQueueOpen) {
    for (const id of params.agentQueueVisibleIds) ids.add(id);
  }
  for (const id of params.sessionPanelIds ?? []) ids.add(id);
  for (const id of params.agentsPanelIds ?? []) ids.add(id);
  for (const id of params.nodeCardIds ?? []) ids.add(id);
  return ids;
}

// --- histórico (painel Notificações, mockup Notificacoes) -------------------

export type NotificationFilter = "all" | "requests" | "errors" | "done";

/** Pedido (do TYBA ou do prompt nativo do Claude), e a espera do agente de
 *  uma aba de host (permissão, "precisa de você"). A remota nunca fica
 *  pendente nem tem "Negar": é pedido só no glifo e no filtro. */
export function isRequestKind(e: NotificationEntry): boolean {
  return (
    e.kind === "approval" ||
    e.kind === "native_approval" ||
    (e.kind === "remote_agent" && e.category === "request")
  );
}

/** Pedido do TYBA pendente aparece ao vivo em "Precisa de você" (vem de
 *  `approvals`), não no histórico — senão aparece duas vezes.
 *
 *  O amarelo do prompt nativo do Claude fica no histórico mesmo pendente: o
 *  estado dele é DEDUZIDO dos hooks e erra para os dois lados (negar no
 *  terminal não dispara hook nenhum; um `PreToolUse` paralelo fecha como
 *  negado um prompt ainda aberto). Na superfície ao vivo e no badge isso
 *  viraria alarme falso que não apaga, ou pedido real que some. */
export function historyEntries(entries: NotificationEntry[]): NotificationEntry[] {
  return entries.filter((e) => !(e.kind === "approval" && e.pending));
}

/** Grupo atenuado (mockup Notificacoes, `.done`): tudo nele já concluiu. */
export function isDoneGroup(items: NotificationEntry[]): boolean {
  return items.length > 0 && items.every((e) => e.category === "done");
}

export function filterEntries(
  entries: NotificationEntry[],
  filter: NotificationFilter,
): NotificationEntry[] {
  if (filter === "all") return entries;
  if (filter === "errors") return entries.filter((e) => e.category === "error");
  if (filter === "done") return entries.filter((e) => e.category === "done");
  return entries.filter(isRequestKind);
}

export type DayBucket = "today" | "yesterday" | "earlier";

/** Por data local, não por 24h fixas: o dia da troca de horário tem 23h ou 25h. */
export function dayBucket(atMs: number, now: number): DayBucket {
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  if (atMs >= start.getTime()) return "today";
  start.setDate(start.getDate() - 1);
  if (atMs >= start.getTime()) return "yesterday";
  return "earlier";
}

/** Quando o limite volta, no fuso local: só a hora se for nas próximas 24h,
 *  data + hora se depois — como `format_reset` no core (agent/usage.rs).
 *  `resetsAt` em segundos. */
export function resetParts(resetsAt: number, nowMs: number): { time: string; date: string | null } {
  const at = new Date(resetsAt * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  const time = `${pad(at.getHours())}:${pad(at.getMinutes())}`;
  if (resetsAt * 1000 - nowMs < 24 * 60 * 60 * 1000) return { time, date: null };
  return { time, date: `${pad(at.getDate())}/${pad(at.getMonth() + 1)}` };
}

export interface SessionGroup<T> {
  session: SessionId;
  title: string;
  agent: string | null;
  items: T[];
}

/** Agrupa por sessão mantendo a ordem de quem tem o item mais recente. */
export function groupBySession<T extends { session_id: SessionId }>(
  items: T[],
  meta: (item: T) => { title: string; agent: string | null },
): SessionGroup<T>[] {
  const groups = new Map<SessionId, SessionGroup<T>>();
  for (const item of items) {
    let g = groups.get(item.session_id);
    if (!g) {
      g = { session: item.session_id, ...meta(item), items: [] };
      groups.set(item.session_id, g);
    }
    g.items.push(item);
  }
  return [...groups.values()];
}

/** Badge do ícone: pedidos pendentes do TYBA + erros não lidos ("pedem
 *  você"). O pedido do prompt nativo não entra: o estado dele é deduzido
 *  (ver `historyEntries`). */
export function attentionCount(pendingApprovals: number, entries: NotificationEntry[]): number {
  return pendingApprovals + entries.filter((e) => !e.read && e.category === "error").length;
}

export function unreadCount(entries: NotificationEntry[]): number {
  return entries.filter((e) => !e.read).length;
}

/**
 * Para onde vai o "Ver diff" de uma linha do histórico (quadro T4 de
 * ResumoDoTurno). Linha com contagens de turno: o diff do turno, só enquanto
 * ele for o último da sessão e tiver diff; turno antigo fica só com os
 * números. Linha "terminou" sem contagens (de antes do resumo do turno, ou de
 * turno sem começo registrado): o diff da sessão, como sempre foi.
 */
export function entryDiffTarget(
  entry: Pick<NotificationEntry, "kind" | "turn" | "at_ms">,
  session: Pick<Session, "last_turn"> | null | undefined,
): "turn" | "review" | null {
  if (entry.kind !== "agent_finished" && entry.kind !== "agent_failed") return null;
  if (!entry.turn) return entry.kind === "agent_finished" ? "review" : null;
  const last = session?.last_turn;
  // O número do turno recomeça quando a sessão sobe de novo (retomar a
  // conversa): além dele, a linha tem de ter nascido dentro do último turno.
  const sameTurn =
    last != null &&
    last.seq === entry.turn.seq &&
    entry.at_ms >= last.started_at_ms &&
    entry.at_ms <= last.ended_at_ms + TURN_LINE_SLACK_MS;
  return sameTurn && hasTurnDiff(session) ? "turn" : null;
}

/** A mesma folga do core entre o fim do turno e a linha dele no histórico. */
const TURN_LINE_SLACK_MS = 1000;
