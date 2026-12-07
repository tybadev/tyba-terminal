/**
 * O timer do salvar com debounce, cancelável de fora: o "gravar já" (flush)
 * cancela o que estava marcado, para nenhum salvar atrasado chegar ao core
 * depois de uma escolha feita em cima do flush (Recarregar/Manter a minha).
 */
export interface SaveTimer {
  schedule: (run: () => void, ms: number) => void;
  cancel: () => void;
  readonly pending: boolean;
}

export function saveTimer(): SaveTimer {
  let timer: ReturnType<typeof setTimeout> | null = null;
  const cancel = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  return {
    schedule: (run, ms) => {
      cancel();
      timer = setTimeout(() => {
        timer = null;
        run();
      }, ms);
    },
    cancel,
    get pending() {
      return timer !== null;
    },
  };
}
