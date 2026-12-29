import type { ToastInput } from "./toast";

export type Translate = (key: string, options?: Record<string, unknown>) => string;

export interface TerminalPathOpenDeps {
  /** Abre na tela de Arquivos da sessão; rejeita fora da raiz dela. */
  openInFiles: (path: string, line?: number) => Promise<unknown>;
  /** Abre no editor externo, como texto. O core recusa sessão remota. */
  openExternal: (path: string) => Promise<void>;
  notify: (input: ToastInput) => void;
  notifyError: (title: string, error: unknown) => void;
  t: Translate;
}

/**
 * ⌘-clique num caminho do terminal. Primeiro a tela de Arquivos; se ela
 * recusa um caminho absoluto (arquivo fora da pasta da sessão), o editor
 * externo, com um aviso dizendo por quê. Antes o erro sumia calado e o clique
 * parecia não fazer nada.
 */
export async function openTerminalPath(
  path: string,
  line: number | undefined,
  deps: TerminalPathOpenDeps,
): Promise<void> {
  let inFilesError: unknown;
  try {
    await deps.openInFiles(path, line);
    return;
  } catch (e) {
    inFilesError = e;
  }
  // `~/x` é absoluto para quem escreveu: o core expande para o home local.
  if (!path.startsWith("/") && !path.startsWith("~/")) {
    deps.notifyError(deps.t("editorOpenError"), inFilesError);
    return;
  }
  try {
    await deps.openExternal(path);
    deps.notify({ tone: "info", title: deps.t("terminalPathOutsideTitle"), detail: path });
  } catch (e) {
    deps.notifyError(deps.t("filesOpenExternal"), e);
  }
}
