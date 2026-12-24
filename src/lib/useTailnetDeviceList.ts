import { useEffect, useState } from "react";

import { onTailnetDevices, onTailnetState, tailnetDevices, type TailnetDevice } from "./ipc";

/**
 * Os aparelhos pareados, para dar nome ao grupo do aparelho na lateral: relida
 * a cada `tailnet://devices` e a cada troca de estado do nó. Sem a flag ou
 * fora do ar, lista vazia (o grupo cai no nome genérico).
 */
export function useTailnetDeviceList(): TailnetDevice[] {
  const [devices, setDevices] = useState<TailnetDevice[]>([]);
  useEffect(() => {
    let alive = true;
    // Só a resposta do pedido mais novo vale (como em `useTailnetHere`).
    let asked = 0;
    let shown = 0;
    const load = () => {
      const seq = ++asked;
      const take = (list: TailnetDevice[]) => {
        if (!alive || seq < shown) return;
        shown = seq;
        setDevices(list);
      };
      void tailnetDevices()
        .then(take)
        .catch(() => take([]));
    };
    load();
    const offs = [onTailnetDevices(load), onTailnetState(load)];
    return () => {
      alive = false;
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
  }, []);
  return devices;
}
