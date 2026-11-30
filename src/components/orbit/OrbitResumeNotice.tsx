import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowCounterClockwise } from "@phosphor-icons/react";

import { buttonVariants } from "@/components/ui/button";
import {
  Toast,
  ToastClose,
  ToastDescription,
  ToastProvider,
  ToastTitle,
  ToastViewport,
} from "@/components/ui/toast";
import { translateError } from "@/lib/errors";
import { shortDir } from "@/lib/orbit";
import {
  dismissInterrupted,
  groupByGraph,
  interruptedKey,
  interruptedList,
  lastResumed,
  outcomeErrors,
  resumeAllInterrupted,
  resumeInterrupted,
  type Interrupted,
} from "@/lib/orbitResume";
import { cn } from "@/lib/utils";

const NEVER_AUTO_DISMISS_MS = 24 * 60 * 60 * 1000;

/** O nó retomado, para a tela ir até ele no Orbit. */
export interface ResumedNode {
  graphId: string;
  runId: string;
  nodeId: string;
}

interface Props {
  onResumed: (node: ResumedNode) => void;
}

/**
 * Aviso do bloco A6: os agentes do Orbit que rodavam quando o app fechou.
 * Nada retoma sozinho — cada "Retomar" é um clique do dono, e o core sobe
 * `claude --resume`/`codex resume` na pasta em que o agente rodava. Sem
 * quadro aprovado: segue o toast do app (o mesmo do aviso de versão).
 */
export function OrbitResumeNotice({ onResumed }: Props) {
  const { t } = useTranslation();
  const [items, setItems] = useState<Interrupted[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [errors, setErrors] = useState<string[]>([]);
  // O ✕ só esconde até o app reabrir; "Dispensar" esquece a lista no core.
  const [hidden, setHidden] = useState(false);

  const refresh = () =>
    interruptedList()
      .then(setItems)
      .catch(() => setItems([]));
  useEffect(() => {
    void refresh();
  }, []);

  const resume = async (item: Interrupted) => {
    if (busy) return;
    setErrors([]);
    setBusy(interruptedKey(item));
    try {
      const run = await resumeInterrupted(item);
      onResumed({ graphId: run.graphId, runId: run.id, nodeId: item.nodeId });
    } catch (e) {
      setErrors([`${item.title}: ${translateError(e, t)}`]);
    }
    setBusy(null);
    await refresh();
  };

  // A ordem e o que fazer com cada falha são do core; aqui só se mostra.
  const resumeAll = async () => {
    if (busy) return;
    setErrors([]);
    setBusy("all");
    try {
      const outcomes = await resumeAllInterrupted();
      setErrors(outcomeErrors(outcomes));
      const last = lastResumed(outcomes);
      if (last) onResumed(last);
    } catch (e) {
      setErrors([translateError(e, t)]);
    }
    setBusy(null);
    await refresh();
  };

  const dismiss = () => {
    setItems([]);
    setErrors([]);
    void dismissInterrupted().catch(() => {});
  };

  const action = cn(
    buttonVariants({ variant: "ghost", size: "sm" }),
    "h-6 shrink-0 gap-1.5 px-2 text-[11px] text-tyba-blue hover:text-tyba-blue",
  );

  return (
    <ToastProvider swipeDirection="left">
      <Toast
        open={(items.length > 0 || errors.length > 0) && !hidden}
        duration={NEVER_AUTO_DISMISS_MS}
        onOpenChange={(open) => {
          if (!open) setHidden(true);
        }}
      >
        <div className="flex items-start gap-3">
          <ArrowCounterClockwise
            aria-hidden="true"
            size={18}
            className="mt-0.5 shrink-0 text-tyba-blue"
          />
          <div className="min-w-0 flex-1">
            <ToastTitle>{t("orbitResumeTitle")}</ToastTitle>
            <ToastDescription className="text-[11px] text-tyba-text-faint">
              {t("orbitResumeHint")}
            </ToastDescription>
            <div className="mt-2 flex flex-col gap-2">
              {groupByGraph(items).map((group) => (
                <div key={group.graphId} className="flex flex-col gap-1">
                  <span className="truncate text-[11px] text-tyba-text-faint">
                    {group.graphName}
                  </span>
                  {group.items.map((item) => {
                    const key = interruptedKey(item);
                    return (
                      <div key={key} className="flex items-center gap-2">
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[12px] text-tyba-text">{item.title}</div>
                          <div
                            className="truncate font-mono text-[11px] text-tyba-text-faint"
                            title={item.dir}
                          >
                            {item.runner} · {shortDir(item.dir)}
                          </div>
                        </div>
                        <button
                          type="button"
                          className={action}
                          disabled={busy !== null}
                          onClick={() => void resume(item)}
                        >
                          {busy === key ? t("orbitResuming") : t("orbitResumeOne")}
                        </button>
                      </div>
                    );
                  })}
                </div>
              ))}
            </div>
            {errors.map((line) => (
              <p key={line} className="mt-2 text-[11px] text-tyba-red">
                {line}
              </p>
            ))}
            <div className="mt-2 flex justify-end gap-1">
              <button
                type="button"
                className={cn(action, "text-tyba-text-muted hover:text-tyba-text")}
                disabled={busy !== null}
                onClick={dismiss}
              >
                {t("orbitResumeDismiss")}
              </button>
              {items.length > 1 && (
                <button
                  type="button"
                  className={action}
                  disabled={busy !== null}
                  onClick={() => void resumeAll()}
                >
                  {t("orbitResumeAll")}
                </button>
              )}
            </div>
          </div>
          <ToastClose className="static shrink-0 rounded-[8px] p-1.5" />
        </div>
      </Toast>
      <ToastViewport className="bottom-4 left-4 right-auto top-auto" />
    </ToastProvider>
  );
}
