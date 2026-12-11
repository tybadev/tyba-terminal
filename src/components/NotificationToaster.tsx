import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowRight, CheckCircle, Warning, XCircle } from "@phosphor-icons/react";

import { askingText, visibleAsk } from "@/lib/asking";

import { Banner } from "@/components/ui/banner";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { PLATE, PLATE_FLOAT, PLATE_LINE } from "@/components/plate";
import {
  Toast,
  ToastAction,
  ToastClose,
  ToastDescription,
  ToastProvider,
  ToastTitle,
  ToastViewport,
} from "@/components/ui/toast";
import {
  OPEN_LATEST_SESSION_COMBO,
  comboOf,
} from "@/lib/keys";
import { RISK_DOT, RISK_LABEL, approvalActions, decideApproval } from "@/lib/notifications";
import { toastIsPointerOnly } from "@/lib/approvalPanel";
import {
  agentAsks,
  agentsDrawerTab,
  dismissAsk,
  focusSession,
  onAgentAsks,
  onApprovalRequested,
  onApprovalResolved,
  onSessionTunnels,
  openTunnelsPanel,
  resolveApproval,
  sessionMarkSeen,
  type AgentAsk,
  type ApprovalDecision,
  type ApprovalRequest,
  type Session,
  type SessionId,
} from "@/lib/ipc";
import {
  addApprovalToast,
  removeApprovalToast,
  visibleApprovalToasts,
  type ApprovalToastItem,
} from "@/lib/toastQueue";

const AUTO_DISMISS_MS = 8000;
// Toast é placa da opção G, quase opaca (passa por cima do terminal).
const TOAST_PLATE = `${PLATE} ${PLATE_LINE} ${PLATE_FLOAT}`;
const TURN_END_SETTLE_MS = 2500;

interface OutcomeToast {
  key: string;
  sessionId: SessionId;
  kind: "turn_ended" | "failed";
  reason: string | null;
  summary: string | null;
}

function SessionDeepLink({
  label,
  onClick,
}: {
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="group mt-0.5 flex min-w-0 items-center gap-1 truncate text-[11px] text-tyba-text-muted hover:text-tyba-text hover:underline"
    >
      <span className="min-w-0 truncate font-mono">{label}</span>
      <ArrowRight
        aria-hidden="true"
        size={12}
        weight="bold"
        className="shrink-0 opacity-60 transition-transform motion-safe:group-hover:translate-x-0.5"
      />
    </button>
  );
}

interface Props {
  sessions: Session[];
  activeSessionId: SessionId | null;
  agentReadyWarnings: Record<SessionId, boolean>;
  onDismissAgentReady: (sessionId: SessionId) => void;
  onGoToSession: (sessionId: SessionId) => void;
  // Os ids de aprovação que já estão acionáveis em outra superfície aberta
  // (painel de notificações ou fila de agentes) — o toast some só para
  // ESSES ids, nunca para todos por padrão: o painel é 1:1, mas a fila
  // colapsa pra um pedido por sessão, e esconder um id que a fila não
  // mostra deixaria aquele pedido sem ponto de ação nenhum. App.tsx monta o
  // conjunto via hiddenApprovalIds (lib/notifications); ver também
  // visibleApprovalToasts em lib/toastQueue.
  hiddenApprovalIds: ReadonlySet<number>;
  /** Distância da borda direita para a pilha de cards. Com a superfície de
   * agentes aberta, a pilha anda para a esquerda dela em vez de cobri-la. */
  viewportRightPx?: number;
  /** Sessões de shell com um claude/codex digitado rodando: o fim de turno
   * delas avisa igual ao do agente gerenciado. */
  typedAgentSessions: ReadonlySet<SessionId>;
  /** Nome da sessão como a barra lateral mostra; `null` cai no título. */
  sessionLabel: (sessionId: SessionId) => string | null;
}

export function NotificationToaster({
  sessions,
  activeSessionId,
  agentReadyWarnings,
  onDismissAgentReady,
  onGoToSession,
  hiddenApprovalIds,
  viewportRightPx,
  typedAgentSessions,
  sessionLabel,
}: Props) {
  const { t } = useTranslation();
  const [toasts, setToasts] = useState<ApprovalToastItem[]>([]);
  const [confirmingId, setConfirmingId] = useState<number | null>(null);
  const [feedbackFor, setFeedbackFor] = useState<number | null>(null);
  const [feedback, setFeedback] = useState("");
  const timers = useRef(new Map<number, ReturnType<typeof setTimeout>>());
  const agentReadyTimers = useRef(new Map<SessionId, ReturnType<typeof setTimeout>>());
  const [failedTunnels, setFailedTunnels] = useState<
    Record<string, { sessionId: SessionId; label: string; detail: string }>
  >({});

  const dismissTunnel = (id: string) =>
    setFailedTunnels((prev) => {
      const next = { ...prev };
      delete next[id];
      return next;
    });

  const [outcomes, setOutcomes] = useState<OutcomeToast[]>([]);
  // Fatia 5: os pedidos de permissão em aberto, como o core os guarda. O card
  // mostra o mais antigo fora da tela; só o clique no "Ir" troca de pane.
  const [asks, setAsks] = useState<AgentAsk[]>([]);
  const outcomeTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const settleTimers = useRef(new Map<SessionId, ReturnType<typeof setTimeout>>());
  const prevStates = useRef(
    new Map<SessionId, { state: Session["status"]["state"]; attention: boolean }>(),
  );
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const activeSessionRef = useRef(activeSessionId);
  const typedAgentsRef = useRef(typedAgentSessions);
  typedAgentsRef.current = typedAgentSessions;
  activeSessionRef.current = activeSessionId;

  const dismissOutcome = (key: string) => {
    const timer = outcomeTimers.current.get(key);
    if (timer) {
      clearTimeout(timer);
      outcomeTimers.current.delete(key);
    }
    setOutcomes((prev) => prev.filter((o) => o.key !== key));
  };

  const pushOutcome = (outcome: OutcomeToast) => {
    setOutcomes((prev) => [
      ...prev.filter((o) => o.sessionId !== outcome.sessionId),
      outcome,
    ]);
    outcomeTimers.current.set(
      outcome.key,
      setTimeout(() => dismissOutcome(outcome.key), AUTO_DISMISS_MS),
    );
  };

  useEffect(() => {
    for (const session of sessions) {
      const managed = session.kind.type === "agent";
      if (!managed && !typedAgentsRef.current.has(session.id)) continue;
      const status = session.status;
      const prev = prevStates.current.get(session.id);
      const next = status.state;
      if (prev?.state === next && prev.attention === session.attention) continue;
      prevStates.current.set(session.id, {
        state: next,
        attention: session.attention,
      });
      const settle = settleTimers.current.get(session.id);
      if (settle) {
        clearTimeout(settle);
        settleTimers.current.delete(session.id);
      }
      if (prev === undefined) continue;
      if (next === "failed" && prev.state !== "failed") {
        pushOutcome({
          key: `${session.id}:${Date.now()}`,
          sessionId: session.id,
          kind: "failed",
          reason: status.state === "failed" ? status.reason : null,
          summary: null,
        });
        continue;
      }
      const enteredIdle = next === "idle" && prev.state !== "idle";
      const attentionRaised =
        next === "idle" && prev.state === "idle" && !prev.attention && session.attention;
      if (!enteredIdle && !attentionRaised) continue;
      settleTimers.current.set(
        session.id,
        setTimeout(() => {
          settleTimers.current.delete(session.id);
          const latest = sessionsRef.current.find((s) => s.id === session.id);
          // `attention` só existe na sessão gerenciada; no claude digitado o
          // turno fechado já é o sinal.
          if (latest?.status.state !== "idle") return;
          if (managed && !latest.attention) return;
          if (!document.hasFocus() || activeSessionRef.current === session.id) {
            return;
          }
          pushOutcome({
            key: `${session.id}:${Date.now()}`,
            sessionId: session.id,
            kind: "turn_ended",
            reason: null,
            summary: latest.status.state === "idle" ? latest.status.summary : null,
          });
        }, TURN_END_SETTLE_MS),
      );
    }
    for (const id of [...prevStates.current.keys()]) {
      if (!sessions.some((s) => s.id === id)) {
        prevStates.current.delete(id);
        const settle = settleTimers.current.get(id);
        if (settle) {
          clearTimeout(settle);
          settleTimers.current.delete(id);
        }
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessions]);

  const ask = visibleAsk(
    asks,
    activeSessionId,
    new Set(sessions.map((s) => s.id)),
  );

  useEffect(() => {
    const pending = settleTimers.current;
    const shown = outcomeTimers.current;
    return () => {
      pending.forEach((timer) => clearTimeout(timer));
      pending.clear();
      shown.forEach((timer) => clearTimeout(timer));
      shown.clear();
    };
  }, []);

  useEffect(() => {
    if (outcomes.length === 0) return;
    const onKey = (event: KeyboardEvent) => {
      if (comboOf(event) !== OPEN_LATEST_SESSION_COMBO) {
        return;
      }
      event.preventDefault();
      const latest = outcomes[outcomes.length - 1];
      dismissOutcome(latest.key);
      void sessionMarkSeen(latest.sessionId).catch(() => {});
      onGoToSession(latest.sessionId);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [outcomes, onGoToSession]);

  const dismiss = (id: number) => {
    const timer = timers.current.get(id);
    if (timer) {
      clearTimeout(timer);
      timers.current.delete(id);
    }
    setToasts((prev) => removeApprovalToast(prev, id));
    setConfirmingId((prev) => (prev === id ? null : prev));
    if (feedbackFor === id) {
      setFeedbackFor(null);
      setFeedback("");
    }
  };

  const dismissAgentReady = (sessionId: SessionId) => {
    const timer = agentReadyTimers.current.get(sessionId);
    if (timer) {
      clearTimeout(timer);
      agentReadyTimers.current.delete(sessionId);
    }
    onDismissAgentReady(sessionId);
  };

  const agentReadySessionIds = Object.keys(agentReadyWarnings).filter(
    (id) => agentReadyWarnings[id],
  );

  useEffect(() => {
    for (const id of agentReadySessionIds) {
      if (agentReadyTimers.current.has(id)) continue;
      agentReadyTimers.current.set(
        id,
        setTimeout(() => dismissAgentReady(id), AUTO_DISMISS_MS),
      );
    }
    for (const id of [...agentReadyTimers.current.keys()]) {
      if (!agentReadySessionIds.includes(id)) {
        clearTimeout(agentReadyTimers.current.get(id));
        agentReadyTimers.current.delete(id);
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agentReadySessionIds.join(",")]);

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const track = (p: Promise<() => void>) => {
      void p.then((un) => (disposed ? un() : unlisteners.push(un)));
    };
    track(
      onSessionTunnels((p) => {
        setFailedTunnels((prev) => {
          const next = { ...prev };
          for (const tn of p.tunnels) {
            if (tn.state.state === "error") {
              next[tn.id] = {
                sessionId: p.session_id,
                label: `${tn.listen_host ?? "127.0.0.1"}:${tn.listen_port}`,
                detail: tn.state.detail,
              };
            } else {
              delete next[tn.id];
            }
          }
          return next;
        });
      }),
    );
    track(onAgentAsks(setAsks));
    void agentAsks()
      .then((list) => {
        if (!disposed) setAsks(list);
      })
      .catch(() => {});
    track(
      onApprovalRequested((request) => {
        setToasts((prev) => addApprovalToast(prev, request));
      }),
    );
    track(onApprovalResolved(({ id }) => dismiss(id)));
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
      timers.current.forEach((timer) => clearTimeout(timer));
      timers.current.clear();
    };
  }, []);

  useEffect(() => {
    const readyTimers = agentReadyTimers.current;
    return () => {
      readyTimers.forEach((timer) => clearTimeout(timer));
      readyTimers.clear();
    };
  }, []);

  // Outra superfície assumiu o ponto de ação PARA ESTE id — qualquer
  // confirmação armada ou motivo de recusa em digitação aqui fica obsoleto.
  // Só reseta quando o próprio id confirmando/em-digitação está escondido
  // (não o conjunto inteiro): a fila pode esconder um id de uma sessão sem
  // mexer no toast, ainda visível, de outra. Se a superfície fechar sem
  // resolver, o toast reaparece do zero, não no meio do fluxo antigo.
  useEffect(() => {
    if (confirmingId !== null && hiddenApprovalIds.has(confirmingId)) {
      setConfirmingId(null);
    }
    if (feedbackFor !== null && hiddenApprovalIds.has(feedbackFor)) {
      setFeedbackFor(null);
      setFeedback("");
    }
  }, [hiddenApprovalIds, confirmingId, feedbackFor]);

  const visibleToasts = visibleApprovalToasts(toasts, hiddenApprovalIds);

  const sessionTitle = (id: SessionId) =>
    sessionLabel(id) ??
    sessions.find((s) => s.id === id)?.title ??
    id.slice(0, 8);

  const decide = (
    request: ApprovalRequest,
    decision: ApprovalDecision,
    withFeedback?: string,
  ) => {
    const effect = decideApproval({
      request,
      decision,
      confirmingId,
      feedback: withFeedback,
    });
    if (effect.type === "armRedConfirm") {
      setConfirmingId(effect.requestId);
      return;
    }
    dismiss(effect.requestId);
    resolveApproval(effect.requestId, effect.decision, effect.feedback).catch(
      () => {},
    );
  };

  return (
    <ToastProvider swipeDirection="right" duration={Infinity}>
      {visibleToasts.map(({ id, approval }) =>
        toastIsPointerOnly(approval) ? (
        // Vermelho não se decide daqui (R4, CA-10): o toast só aponta para a
        // sessão, onde o painel mostra o texto inteiro. Some sozinho quando o
        // painel da sessão entra na tela (hiddenApprovalIds).
        <Toast
          className={TOAST_PLATE}
          key={id}
          onOpenChange={(nextOpen) => {
            if (!nextOpen) dismiss(id);
          }}
        >
          <div className="flex items-start gap-2">
            <span
              role="img"
              aria-label={t(RISK_LABEL[approval.risk])}
              className={`mt-1 size-1.5 shrink-0 rounded-full ${RISK_DOT[approval.risk]}`}
            />
            <div className="min-w-0 flex-1">
              <ToastTitle>
                {t("approvalToastPointer", {
                  session: sessionTitle(approval.session_id),
                })}
              </ToastTitle>
              <ToastDescription>
                <code className="block truncate font-mono text-xs">
                  {approval.command}
                </code>
              </ToastDescription>
              <span className="mt-1 inline-flex items-center gap-1 rounded-full bg-tyba-red-tint px-2 py-0.5 text-[10px] font-medium text-tyba-red">
                <Warning size={10} weight="bold" />
                {t("redAction")}
              </span>
              <div className="mt-2 flex flex-wrap gap-2">
                <ToastAction altText={t("notificationGoToSession")} asChild>
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => onGoToSession(approval.session_id)}
                    className="h-6 rounded-[6px] px-2.5 text-[11px]"
                  >
                    {t("notificationGoToSession")}
                    <ArrowRight aria-hidden="true" size={12} weight="bold" />
                  </Button>
                </ToastAction>
              </div>
            </div>
          </div>
        </Toast>
        ) : (
        // `open` fixo: o toast de aprovação só sai quando o pedido é decidido
        // (aqui, no Inbox ou na fila). O Radix fecha toast em Esc no documento
        // INTEIRO e em swipe — e Esc é a tecla de interromper o agente no
        // terminal. Fechado assim, o pedido ficava pendente sem toast, visível
        // só no Inbox.
        <Toast className={TOAST_PLATE} key={id} open>
          <div className="flex items-start gap-2">
            <span
              role="img"
              aria-label={t(RISK_LABEL[approval.risk])}
              className={`mt-1 size-1.5 shrink-0 rounded-full ${RISK_DOT[approval.risk]}`}
            />
            <div className="min-w-0 flex-1">
              <ToastTitle>{t("approvalRequested")}</ToastTitle>
              <ToastDescription>
                <code className="block truncate font-mono text-xs">
                  {approval.command}
                </code>
              </ToastDescription>
              <SessionDeepLink
                label={sessionTitle(approval.session_id)}
                onClick={() => onGoToSession(approval.session_id)}
              />
              {approval.risk === "red" && (
                <span className="mt-1 inline-flex items-center gap-1 rounded-full bg-tyba-red-tint px-2 py-0.5 text-[10px] font-medium text-tyba-red">
                  <Warning size={10} weight="bold" />
                  {t("redAction")}
                </span>
              )}
              <div className="mt-2 flex flex-wrap gap-2">
                {approvalActions(approval.risk).map((action) => {
                  const isConfirmApprove =
                    action.id === "approve" &&
                    approval.risk === "red" &&
                    confirmingId === id;
                  const label = isConfirmApprove
                    ? t("confirmApprove")
                    : t(action.labelKey);
                  const onClick = () => {
                    if (action.id === "denyWithReason") {
                      setFeedbackFor(id);
                      return;
                    }
                    const decision: ApprovalDecision =
                      action.id === "alwaysAllow"
                        ? "approved_always"
                        : action.id === "deny"
                          ? "denied"
                          : "approved";
                    decide(approval, decision);
                  };
                  // Botão comum, não `ToastAction`: o do Radix FECHA o toast
                  // no clique. Isso sumia com o campo de "dizer o que fazer"
                  // antes de ele aparecer e com o segundo clique da
                  // confirmação de ação vermelha. Quem tira o toast é
                  // `decide`, depois de resolver.
                  return (
                    <Button
                      key={action.id}
                      size="sm"
                      variant={action.id === "approve" ? "default" : "outline"}
                      onClick={onClick}
                      className={`h-6 rounded-[6px] px-2.5 text-[11px] ${
                        action.id === "approve"
                          ? isConfirmApprove
                            ? "bg-tyba-red text-white hover:bg-tyba-red/90"
                            : ""
                          : "text-tyba-text-muted"
                      }`}
                    >
                      {label}
                    </Button>
                  );
                })}
              </div>
              {feedbackFor === id && (
                <div className="motion-safe:animate-tyba-pop-in mt-2 space-y-1.5">
                  <Textarea
                    autoFocus
                    rows={2}
                    value={feedback}
                    onChange={(e) => setFeedback(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                        e.preventDefault();
                        decide(approval, "denied", feedback);
                      }
                      if (e.key === "Escape") {
                        e.preventDefault();
                        setFeedbackFor(null);
                        setFeedback("");
                      }
                    }}
                    placeholder={t("denyFeedbackPlaceholder")}
                    className="min-h-0 resize-none text-[11px]"
                  />
                  <div className="flex gap-2">
                    <Button
                      size="sm"
                      onClick={() => decide(approval, "denied", feedback)}
                      className="h-6 rounded-[6px] px-2.5 text-[11px]"
                    >
                      {t("denyAndTell")}
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        setFeedbackFor(null);
                        setFeedback("");
                      }}
                      className="h-6 rounded-[6px] px-2.5 text-[11px] text-tyba-text-muted"
                    >
                      {t("cancel")}
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </div>
        </Toast>
        ),
      )}
      {Object.entries(failedTunnels).map(([id, f]) => (
        <Toast
          className={TOAST_PLATE}
          key={`tunnel:${id}`}
          onOpenChange={(nextOpen) => {
            if (!nextOpen) dismissTunnel(id);
          }}
        >
          <div className="min-w-0 flex-1">
            <ToastTitle>{t("tunnelFailedTitle", { tunnel: f.label })}</ToastTitle>
            <ToastDescription>{f.detail}</ToastDescription>
            <SessionDeepLink
              label={sessionTitle(f.sessionId)}
              onClick={() => onGoToSession(f.sessionId)}
            />
            <div className="mt-2 flex flex-wrap gap-2">
              <ToastAction altText={t("tunnelFailedAction")} asChild>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    onGoToSession(f.sessionId);
                    void openTunnelsPanel(f.sessionId).catch(() => {});
                    dismissTunnel(id);
                  }}
                  className="h-6 rounded-[6px] px-2.5 text-[11px]"
                >
                  {t("tunnelFailedAction")}
                </Button>
              </ToastAction>
              <ToastAction altText={t("dismiss")} asChild>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => dismissTunnel(id)}
                  className="h-6 rounded-[6px] px-2.5 text-[11px] text-tyba-text-muted"
                >
                  {t("dismiss")}
                </Button>
              </ToastAction>
            </div>
          </div>
        </Toast>
      ))}

      {agentReadySessionIds.map((sessionId) => (
        <Toast
          className={TOAST_PLATE}
          key={`agent-ready:${sessionId}`}
          onOpenChange={(nextOpen) => {
            if (!nextOpen) dismissAgentReady(sessionId);
          }}
        >
          <div className="min-w-0 flex-1">
            <ToastTitle>{t("agentReadyTimeoutTitle")}</ToastTitle>
            <ToastDescription>{t("agentReadyTimeoutBody")}</ToastDescription>
            <SessionDeepLink
              label={sessionTitle(sessionId)}
              onClick={() => onGoToSession(sessionId)}
            />
            <div className="mt-2 flex flex-wrap gap-2">
              <ToastAction altText={t("dismiss")} asChild>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => dismissAgentReady(sessionId)}
                  className="h-6 rounded-[6px] px-2.5 text-[11px] text-tyba-text-muted"
                >
                  {t("dismiss")}
                </Button>
              </ToastAction>
            </div>
          </div>
        </Toast>
      ))}
      {ask && (
        <Toast
          className={`${TOAST_PLATE} overflow-hidden rounded-[10px] p-0`}
          key={`asking:${ask.session_id}`}
          onOpenChange={(nextOpen) => {
            if (!nextOpen) void dismissAsk(ask.session_id).catch(() => {});
          }}
        >
          {/* A faixa de aviso do quadro Main (`Banner` warning): "codex
              precisa de você", o que ele quer rodar e "Abrir". Sem atalho e
              sem clique no card inteiro: um Enter ou um colar perdidos não
              podem cair no prompt do agente. */}
          <Banner
            tone="warning"
            title={t("askingTitle", { agent: ask.agent.toLowerCase() })}
            className="pr-2"
            action={
              // Botão comum, não `ToastAction`: aquele fecha o toast, e
              // fechar dispensa o pedido no core. "Abrir" só troca de pane;
              // quem dispensa é o X.
              <Button
                size="sm"
                variant="outline"
                onClick={() => {
                  void focusSession(ask.session_id).catch(() => {});
                }}
              >
                <ArrowRight aria-hidden="true" />
                {t("askingGo")}
              </Button>
            }
            close={<ToastClose className="static shrink-0" />}
          >
            {(() => {
              const status = sessions.find((x) => x.id === ask.session_id)?.status;
              const hint = status?.state === "awaiting_input" ? status.hint : null;
              return hint
                ? t("askingWantsToRun", { command: hint })
                : [askingText(ask, t), t("askingHelp", { agent: ask.agent })].join(". ");
            })()}
          </Banner>
        </Toast>
      )}
      {outcomes.map((outcome) => {
        const session = sessions.find((s) => s.id === outcome.sessionId);
        const branch = session?.worktree?.branch ?? null;
        const turn = session?.last_turn ?? null;
        return (
          <Toast
            className={TOAST_PLATE}
            key={outcome.key}
            onOpenChange={(nextOpen) => {
              if (!nextOpen) dismissOutcome(outcome.key);
            }}
          >
            {/* Quadro Main (`mk-toast`): ícone, título e o resumo do turno,
                "Ver diff" e o X na mesma linha. O card inteiro leva à sessão. */}
            <div
              className="flex cursor-pointer items-center gap-3"
              onClick={(event) => {
                if ((event.target as HTMLElement).closest("button")) return;
                dismissOutcome(outcome.key);
                void sessionMarkSeen(outcome.sessionId).catch(() => {});
                onGoToSession(outcome.sessionId);
              }}
            >
              {outcome.kind === "failed" ? (
                <XCircle aria-hidden="true" size={20} className="shrink-0 text-tyba-red" />
              ) : (
                <CheckCircle aria-hidden="true" size={20} className="shrink-0 text-tyba-green" />
              )}
              <div className="min-w-0 flex-1">
                <ToastTitle>
                  {outcome.kind === "failed"
                    ? t("sessionFailedTitle")
                    : t("sessionTurnEndedTitle")}
                </ToastTitle>
                <ToastDescription className="truncate">
                  {outcome.kind === "failed" && outcome.reason ? (
                    <code className="font-mono text-xs">{outcome.reason}</code>
                  ) : turn && turn.files_total > 0 ? (
                    `${t("diffFilesSummary", { count: turn.files_total })} · +${turn.insertions} −${turn.deletions}`
                  ) : (
                    (outcome.summary ?? branch ?? sessionTitle(outcome.sessionId))
                  )}
                </ToastDescription>
              </div>
              {outcome.kind !== "failed" && turn && turn.files_total > 0 && (
                <ToastAction altText={t("toastSeeDiff")} asChild>
                  <Button
                    variant="ghost"
                    size="sm"
                    className="shrink-0 text-tyba-blue hover:text-tyba-blue"
                    onClick={() => {
                      dismissOutcome(outcome.key);
                      onGoToSession(outcome.sessionId);
                      void agentsDrawerTab(outcome.sessionId, "turn").catch(() => {});
                    }}
                  >
                    {t("toastSeeDiff")}
                  </Button>
                </ToastAction>
              )}
              <ToastClose className="static shrink-0" />
            </div>
          </Toast>
        );
      })}
      <ToastViewport
        style={
          viewportRightPx != null ? { right: viewportRightPx } : undefined
        }
      />
    </ToastProvider>
  );
}
