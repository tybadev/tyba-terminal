import type { UpdateInstall, UpdateStatus } from "./ipc";

export type UpdateToastView =
  | { kind: "hidden" }
  | { kind: "notice"; version: string }
  | { kind: "ready"; version: string; terminals: "closed" | "not_restored" };

/** Evento e resposta de comando chegam fora de ordem: fica o de `seq` maior. */
export function newerInstall(prev: UpdateInstall | null, next: UpdateInstall): UpdateInstall {
  return prev && prev.seq > next.seq ? prev : next;
}

/**
 * O que o toast de versão nova mostra. Onde o core baixa no fundo, o aviso
 * some enquanto baixa e volta como "pronta"; se o download falhou (ou onde
 * não vale), fica o aviso de sempre.
 */
export function updateToastView(
  status: UpdateStatus | null,
  install: UpdateInstall | null,
): UpdateToastView {
  if (!status || status.dismissed) return { kind: "hidden" };
  if (install?.state === "ready") {
    return { kind: "ready", version: install.version, terminals: install.terminals };
  }
  if (install?.state === "downloading") return { kind: "hidden" };
  return { kind: "notice", version: status.info.version };
}
