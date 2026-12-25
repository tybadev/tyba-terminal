import type { UpdateInstall, UpdateStatus } from "./ipc";

export type UpdateToastView =
  | { kind: "hidden" }
  | { kind: "notice"; version: string; failed: boolean }
  | {
      kind: "ready";
      version: string;
      terminals: "closed" | "not_restored";
      /** Pacote (.deb/.rpm): instalar abre o pedido de senha do sistema. */
      adminPassword: boolean;
    };

/** Evento e resposta de comando chegam fora de ordem: fica o de `seq` maior. */
export function newerInstall(prev: UpdateInstall | null, next: UpdateInstall): UpdateInstall {
  return prev && prev.seq > next.seq ? prev : next;
}

/**
 * O que o toast de versão nova mostra. Onde o core baixa no fundo, o aviso
 * some enquanto baixa e volta como "pronta"; se o download falhou, volta o
 * aviso com texto próprio (`failed`); onde não vale, o aviso de sempre.
 */
export function updateToastView(
  status: UpdateStatus | null,
  install: UpdateInstall | null,
): UpdateToastView {
  if (!status || status.dismissed) return { kind: "hidden" };
  if (install?.state === "ready") {
    return {
      kind: "ready",
      version: install.version,
      terminals: install.terminals,
      adminPassword: install.admin_password,
    };
  }
  if (install?.state === "downloading") return { kind: "hidden" };
  return { kind: "notice", version: status.info.version, failed: install?.state === "error" };
}

/**
 * Escuta primeiro e só então lê: o evento que sair antes do `listen` estar
 * de pé vem na leitura. Devolve a limpeza do efeito.
 */
export function listenThenRead(listen: () => Promise<() => void>, read: () => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | null = null;
  void listen()
    .then(
      (un) => {
        if (cancelled) un();
        else unlisten = un;
      },
      () => {},
    )
    .then(() => {
      if (!cancelled) read();
    });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}
