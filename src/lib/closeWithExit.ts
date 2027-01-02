import type { Session } from "./ipc";
import type { PaneRect } from "./panes";

/** Um painel que o core já tirou (ou está tirando) do layout e que ainda some
 *  na tela: fica montado no lugar antigo, por cima do vizinho que já cresceu. */
export interface LeavingPane {
  tab: string;
  rect: PaneRect;
  /** Guardada aqui porque a lista de sessões pode perdê-la antes do fim. */
  session: Session;
  /** Congelado: o foco muda de painel enquanto este some. */
  dimmed: boolean;
}

/** Fecha sem esperar a animação: o core é chamado já, e a saída corre em
 *  paralelo. `hide` vem quando os dois terminaram — core lento não deixa o
 *  que saiu piscar de volta; core que recusa o traz de volta. */
export async function closeWithExit(steps: {
  close: () => Promise<unknown>;
  show: () => void;
  hide: () => void;
  wait: () => Promise<unknown>;
}): Promise<void> {
  const closing = steps.close();
  steps.show();
  void Promise.allSettled([closing, steps.wait()]).then(steps.hide);
  await closing;
}

/** As sessões a desenhar: as da lista mais as que só existem na saída. */
export function withLeaving(sessions: Session[], leaving: LeavingPane[]): Session[] {
  const gone = leaving.filter((l) => !sessions.some((s) => s.id === l.session.id));
  return gone.length === 0 ? sessions : [...sessions, ...gone.map((l) => l.session)];
}
