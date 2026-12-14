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
    const load = () =>
      void tailnetHere()
        .then((list) => alive && setHere(list))
        .catch(() => alive && setHere([]));
    load();
    const offs = [onTailnetHere(load), onTailnetState(load)];
    return () => {
      alive = false;
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
  }, []);
  return here;
}
