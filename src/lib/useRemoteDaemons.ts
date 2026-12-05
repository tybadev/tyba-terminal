import { useEffect, useState } from "react";

import {
  onRemoteDaemonChanged,
  remoteDaemonHelloList,
  remoteDaemonStates,
  type RemoteHostDaemon,
  type RemoteSession,
} from "./ipc";
import { daemonReady } from "./remoteDaemon";
import { IS_WINDOWS } from "./platform";
import { createHelloCache } from "./remoteHelloCache";

/** Uma consulta por Host a cada 10 s, por mais que o ⌘T abra (gate C3). */
const helloList = createHelloCache(remoteDaemonHelloList, 10_000);

/** O daemon de um Host pronto (R2, decisão 2) e as sessões dele. */
export interface ReadyDaemon {
  /** A lista de agora (`hello_list`); até ela chegar, a da última conferência.
   * `null`: nenhuma das duas. */
  sessions: RemoteSession[] | null;
}

/**
 * Os Hosts com o daemon do TYBA pronto, para o ⌘T e a paleta (quadro 3 do
 * RemotoR2). Com `active`, lê o que o core guardou e pede a lista viva de
 * cada um, fora do caminho: Host de senha sem conexão aberta só fica com a
 * lista guardada. Nada aqui decide o que abre; o core confere no "Abrir".
 */
export function useRemoteDaemons(active: boolean): Record<string, ReadyDaemon> {
  const [ready, setReady] = useState<Record<string, ReadyDaemon>>({});

  useEffect(() => {
    if (!active || IS_WINDOWS) return;
    let alive = true;
    const apply = (hostId: string, daemon: RemoteHostDaemon) =>
      setReady((prev) => {
        const next = { ...prev };
        if (!daemonReady(daemon)) {
          delete next[hostId];
          return next;
        }
        const d = daemon.checked?.daemon;
        const kept = d?.state === "installed" ? d.sessions : null;
        next[hostId] = { sessions: kept ?? prev[hostId]?.sessions ?? null };
        return next;
      });
    void remoteDaemonStates()
      .then((states) => {
        if (!alive) return;
        for (const [hostId, daemon] of Object.entries(states)) {
          apply(hostId, daemon);
          if (!daemonReady(daemon)) continue;
          void helloList(hostId)
            .then((list) => {
              if (!alive || list.state !== "listed") return;
              setReady((prev) =>
                prev[hostId] ? { ...prev, [hostId]: { sessions: list.sessions } } : prev,
              );
            })
            .catch(() => {});
        }
      })
      .catch(() => {});
    const unlisten = onRemoteDaemonChanged((e) => {
      if (alive) apply(e.host_id, e.daemon);
    });
    return () => {
      alive = false;
      void unlisten.then((off) => off());
    };
  }, [active]);

  return ready;
}
