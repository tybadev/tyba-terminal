import { useEffect } from "react";

/**
 * Relê a cada `ms` enquanto está ligado, sem sobrepor: a próxima leitura só é
 * marcada depois que a anterior termina. Página escondida pula a leitura (o
 * relógio segue). Devolve a função que para.
 *
 * Existe porque reler só na volta do foco não basta: a liberação nos Ajustes
 * do Sistema nem sempre devolve o foco ao TYBA, e a tela de permissões ficava
 * parada no estado velho até a pessoa clicar nela de novo.
 */
export function startRereading(
  ms: number,
  read: () => Promise<unknown>,
  hidden: () => boolean = () => document.visibilityState === "hidden",
  timers: {
    set: (fn: () => void, ms: number) => unknown;
    clear: (id: unknown) => void;
  } = {
    set: (fn, wait) => setTimeout(fn, wait),
    clear: (id) => clearTimeout(id as ReturnType<typeof setTimeout>),
  },
): () => void {
  let stopped = false;
  let timer: unknown;
  const tick = () => {
    if (stopped) return;
    const reading = hidden() ? Promise.resolve() : read();
    void reading
      .catch(() => {})
      .finally(() => {
        if (!stopped) timer = timers.set(tick, ms);
      });
  };
  timer = timers.set(tick, ms);
  return () => {
    stopped = true;
    timers.clear(timer);
  };
}

/** [`startRereading`] preso ao ciclo do componente. */
export function useRereadEvery(ms: number, read: () => Promise<unknown>, enabled = true) {
  useEffect(() => {
    if (!enabled) return;
    return startRereading(ms, read);
  }, [ms, read, enabled]);
}
