import { useEffect, useState } from "react";

import { onTailnetHere, onTailnetState, tailnetHere, type TailnetHere } from "./ipc";

/**
 * As sessões deste lado com aparelho do tailnet (T4g): relida a cada
 * `tailnet://here` e a cada troca de estado do nó. Sem a flag, fora do ar ou
 * no Windows (sem o comando), lista vazia.
 */
export function useTailnetHere(): TailnetHere[] {
  const [here, setHere] = useState<TailnetHere[]>([]);
  useEffect(() => {
    let alive = true;
    // Só a resposta do pedido mais novo vale: uma lenta que chega depois de
    // uma mais nova traria a lista velha de volta.
    let asked = 0;
    let shown = 0;
    const load = () => {
      const seq = ++asked;
      const take = (list: TailnetHere[]) => {
        if (!alive || seq < shown) return;
        shown = seq;
        setHere(list);
      };
      void tailnetHere()
        .then(take)
        .catch(() => take([]));
    };
    load();
    const offs = [onTailnetHere(load), onTailnetState(load)];
    return () => {
      alive = false;
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
  }, []);
  return here;
}
