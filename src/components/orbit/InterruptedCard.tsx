import { useCallback, useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ArrowCounterClockwise } from "@phosphor-icons/react";

import { translateError } from "@/lib/errors";
import { shortDir } from "@/lib/orbit";
import {
  dismissInterrupted,
  failuresFrom,
  interruptedKey,
  interruptedList,
  lastResumed,
  onInterruptedChanged,
  resumeAllInterrupted,
  resumeInterrupted,
  resumeRows,
  type Interrupted,
  type ResumeFailures,
  type ResumeRow,
} from "@/lib/orbitResume";

/** O nó retomado, para a tela ir até ele no Orbit. */
export interface ResumedNode {
  graphId: string;
  runId: string;
  nodeId: string;
}

export interface InterruptedState {
  rows: ResumeRow[];
  /** Quantos o core ainda lista (o "O TYBA fechou com N abertos"). */
  open: number;
  busy: string | null;
  resume: (item: Interrupted) => void;
  resumeAll: () => void;
  dismiss: () => void;
}

const ALL = "all";

/**
 * A lista do bloco A6 vem do core (`orbit_interrupted` e o evento
 * `orbit://interrupted`); aqui fica só a falha do último clique, para a
 * linha mostrar o motivo. Vive na Inbox montada (fechada inclusive): é ela
 * que conta o card na contagem.
 */
export function useInterrupted(onResumed: (node: ResumedNode) => void): InterruptedState {
  const { t } = useTranslation();
  const [items, setItems] = useState<Interrupted[]>([]);
  const [failures, setFailures] = useState<ResumeFailures>(new Map());
  const [busy, setBusy] = useState<string | null>(null);

  const refresh = useCallback(
    () =>
      interruptedList()
        .then(setItems)
        .catch(() => setItems([])),
    [],
  );
  useEffect(() => {
    void refresh();
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void onInterruptedChanged(setItems).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [refresh]);

  const resume = async (item: Interrupted) => {
    if (busy) return;
    const key = interruptedKey(item);
    setBusy(key);
    try {
      const run = await resumeInterrupted(item);
      setFailures(new Map());
      onResumed({ graphId: run.graphId, runId: run.id, nodeId: item.nodeId });
    } catch (e) {
      setFailures(new Map([[key, { item, error: translateError(e, t) }]]));
    }
    setBusy(null);
    await refresh();
  };

  // A ordem e o que fazer com cada falha são do core; aqui só se mostra.
  const resumeAll = async () => {
    if (busy) return;
    const before = items;
    setBusy(ALL);
    try {
      const outcomes = await resumeAllInterrupted();
      setFailures(failuresFrom(outcomes, before));
      const last = lastResumed(outcomes);
      if (last) onResumed(last);
    } catch {
      setFailures(new Map());
    }
    setBusy(null);
    await refresh();
  };

  const dismiss = () => {
    setItems([]);
    setFailures(new Map());
    void dismissInterrupted().catch(() => {});
  };

  return {
    rows: resumeRows(items, failures),
    open: items.length,
    busy,
    resume: (item) => void resume(item),
    resumeAll: () => void resumeAll(),
    dismiss,
  };
}

/**
 * "Agentes interrompidos" (quadro do dono, 2026-11-30): o card da seção
 * "Precisa de você" da Inbox. Nada retoma sozinho: "Retomar" por agente,
 * "Retomar todos" com dois ou mais, e "Dispensar" — o único jeito de fechar
 * sem retomar.
 */
export function InterruptedCard({
  state,
  className,
  titleClass,
  descClass,
  metaClass,
  actsClass,
  glyph,
  primary,
  glass,
  ghost,
}: {
  state: InterruptedState;
  /** As classes da placa e dos textos da Inbox, para o card ser igual aos outros. */
  className: string;
  titleClass: string;
  descClass: string;
  metaClass: string;
  actsClass: string;
  glyph: ReactNode;
  primary: string;
  glass: string;
  ghost: string;
}) {
  const { t } = useTranslation();
  const { rows, open, busy } = state;
  return (
    <div className={className}>
      {glyph}
      <div className="min-w-0 flex-1">
        <div className={`${titleClass} font-semibold text-tyba-text`}>{t("orbitInterruptedTitle")}</div>
        {open > 0 && <div className={descClass}>{t("orbitInterruptedClosed", { count: open })}</div>}
        <div className="mt-2 flex flex-col gap-2">
          {rows.map(({ item, error, listed }) => {
            const key = interruptedKey(item);
            return (
              <div key={key} className="flex items-start gap-2">
                <div className="min-w-0 flex-1">
                  <div className="truncate text-[12.5px] leading-[17px] text-tyba-text">{item.title}</div>
                  <div className={`${metaClass} mt-0.5`} title={item.dir}>
                    <span className="shrink-0">{item.runner}</span>
                    <span>·</span>
                    <span className="truncate">{shortDir(item.dir)}</span>
                  </div>
                  {error && <div className="mt-1 text-[11.5px] leading-[15px] text-tyba-red">{error}</div>}
                </div>
                {listed && (
                  <button
                    type="button"
                    className={glass}
                    disabled={busy !== null}
                    onClick={() => state.resume(item)}
                  >
                    <ArrowCounterClockwise size={16} />
                    {busy === key ? t("orbitResuming") : t("orbitResumeOne")}
                  </button>
                )}
              </div>
            );
          })}
        </div>
        <div className={actsClass}>
          {open >= 2 && (
            <button type="button" className={primary} disabled={busy !== null} onClick={state.resumeAll}>
              {busy === ALL ? t("orbitResuming") : t("orbitResumeAll")}
            </button>
          )}
          <button type="button" className={ghost} disabled={busy !== null} onClick={state.dismiss}>
            {t("orbitResumeDismiss")}
          </button>
        </div>
      </div>
    </div>
  );
}
