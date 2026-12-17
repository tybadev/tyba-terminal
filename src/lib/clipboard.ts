import { invoke } from "@tauri-apps/api/core";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { openUrl } from "@tauri-apps/plugin-opener";

import { dropText } from "./fileDrop";

export async function readClipboardText(): Promise<string> {
  try {
    return await readText();
  } catch {
    return (await navigator.clipboard?.readText()) ?? "";
  }
}

/** O que o core leu da área de transferência (`read_clipboard_paste`). */
export type ClipboardPaste =
  | { kind: "files"; paths: string[] }
  | { kind: "text"; text: string }
  | { kind: "image"; path: string }
  | { kind: "empty" };

/** O texto a entregar ao painel e se ele entra no cursor da linha do TYBA. */
export type ClipboardDelivery = { text: string; insert: boolean };

/**
 * Arquivos copiados no gerenciador de arquivos chegam como os caminhos, do
 * mesmo jeito que arrastá-los (`dropText`).
 *
 * Imagem sem texto chega como o caminho do PNG que o core gravou, igual a
 * soltar o arquivo no painel: entre aspas, com espaço no fim, sem Enter. O
 * Claude Code e o Codex anexam a imagem de um caminho colado.
 */
export function clipboardDelivery(
  paste: ClipboardPaste,
): ClipboardDelivery | null {
  if (paste.kind === "text") {
    return paste.text ? { text: paste.text, insert: false } : null;
  }
  if (paste.kind === "files") {
    const text = dropText(paste.paths);
    return text ? { text, insert: true } : null;
  }
  if (paste.kind === "image") {
    const text = dropText([paste.path]);
    return text ? { text, insert: true } : null;
  }
  return null;
}

/** Lê a área de transferência para colar num painel. Se o core falhar, cai
 *  no texto puro de antes. */
export async function readClipboardPaste(): Promise<ClipboardDelivery | null> {
  let paste: ClipboardPaste;
  try {
    paste = await invoke<ClipboardPaste>("read_clipboard_paste");
  } catch {
    paste = { kind: "text", text: await readClipboardText() };
  }
  return clipboardDelivery(paste);
}

export async function writeClipboardText(text: string): Promise<void> {
  try {
    await writeText(text);
  } catch {
    await navigator.clipboard?.writeText(text);
  }
}

const BRACKET_PASTE_END = /\x1b\[201~/g;
const TRAILING_NEWLINE = /(?:\r\n|\n|\r)$/;
const NEWLINE_RUN = /(?:\r\n|\n|\r)+/g;
const UNSAFE_CONTROL = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/;
const UNSAFE_CONTROL_GLOBAL = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

export function sanitizePaste(text: string): string {
  return text.replace(BRACKET_PASTE_END, "");
}

export function stripTrailingNewline(text: string): string {
  return text.replace(TRAILING_NEWLINE, "");
}

export function hasUnsafeControlChars(text: string): boolean {
  return UNSAFE_CONTROL.test(text);
}

export function isMultilinePaste(text: string): boolean {
  return /\r|\n/.test(stripTrailingNewline(text));
}

/**
 * Para onde vai o texto colado, e já sanitizado.
 *
 * - `line` — a linha de comando do TYBA está no comando do teclado.
 * - `confirm` — o preview de paste decide (multilinha ou control char).
 * - `terminal` — direto para o PTY.
 */
export type PasteRoute = {
  to: "line" | "confirm" | "terminal";
  text: string;
};

/**
 * A decisão de destino do paste, num lugar só.
 *
 * Ela estava espalhada por três chamadas de `term.paste`, e uma delas ignorava
 * que o terminal fica **somente-leitura** quando a linha do TYBA é dona do
 * teclado. Nesse estado o `disableStdin` do xterm faz o `triggerDataEvent`
 * voltar cedo: o "Colar" do menu de contexto não fazia nada e não havia erro
 * nenhum para o usuário perceber por quê.
 *
 * Multilinha só pede confirmação a caminho do **terminal**. A pergunta existe
 * porque colar várias linhas num shell sem bracketed paste executa uma a uma;
 * na caixa do TYBA nada roda até o Enter, e ali a confirmação seria cerimônia
 * sobre um risco que não existe.
 */
export function routePaste(input: {
  raw: string;
  ownsCommandLine: boolean;
  bracketed: boolean;
}): PasteRoute | null {
  if (!input.raw) return null;
  const text = sanitizePaste(input.raw);
  if (input.ownsCommandLine) return { to: "line", text };
  const risky =
    hasUnsafeControlChars(text) || (isMultilinePaste(text) && !input.bracketed);
  return { to: risky ? "confirm" : "terminal", text };
}

/**
 * Quem atende o ⌘V: o TYBA (lê a área de transferência e entrega pelo
 * `deliverPaste`, com bracketed paste quando o programa pediu) ou o WebView (o
 * `paste` nativo vai para o campo que tem o foco).
 *
 * O foco solto — no `body`, depois de clicar em algo que não é campo (a lista
 * de blocos, a barra lateral, um aviso) ou de um modal fechar — era o "nem
 * sempre": o atalho só agia com o textarea do xterm focado, e o `paste` nativo
 * caía no `body`, onde ninguém o ouve. Sem erro, sem texto. Com o terminal do
 * painel ativo na tela, o foco solto também é dele.
 */
export function pasteKeyRoute(input: {
  termFocused: boolean;
  focusIdle: boolean;
  termShown: boolean;
}): "tyba" | "native" {
  if (input.termFocused) return "tyba";
  return input.focusIdle && input.termShown ? "tyba" : "native";
}

export function flattenPaste(text: string): string {
  return stripTrailingNewline(text)
    .replace(NEWLINE_RUN, " ")
    .replace(UNSAFE_CONTROL_GLOBAL, "");
}

const SAFE_URL_PROTOCOLS = new Set(["http:", "https:", "mailto:"]);

export function isSafeExternalUrl(raw: string): boolean {
  try {
    const url = new URL(raw);
    if (!SAFE_URL_PROTOCOLS.has(url.protocol)) return false;
    if (url.protocol === "mailto:") return url.pathname.length > 0;
    if (url.hostname.length === 0) return false;
    if (url.username.length > 0 || url.password.length > 0) return false;
    return true;
  } catch {
    return false;
  }
}

export async function openExternalUrl(raw: string): Promise<void> {
  if (!isSafeExternalUrl(raw)) return;
  await openUrl(raw);
}
