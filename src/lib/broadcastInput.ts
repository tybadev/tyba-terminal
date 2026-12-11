/**
 * O que um chunk de entrada do terminal faz com a linha da rajada. O core
 * recusa no `broadcast_write` todo chunk com `\r`, `\n` ou Ctrl-O — o que
 * executa só sai pelo `broadcast_submit`. Aqui a UI só decide o caminho.
 */
export type BroadcastInput =
  /** Enter sozinho: submit da linha reconstruída. */
  | { kind: "enter" }
  /** Ctrl-O (executa a linha no bash/zsh): submit de linha desconhecida. */
  | { kind: "run_unknown" }
  /** Colar com quebra: `run` são as linhas que a quebra executaria, `rest` o
   * que sobra no prompt depois da última quebra. Linha desconhecida. */
  | { kind: "paste_lines"; run: string[]; rest: string }
  | { kind: "backspace" }
  | { kind: "cancel" }
  /** Outra tecla de controle (`↑`, Tab, Ctrl-R…): vai pro PTY, mas a linha
   * deixa de ser conhecida. */
  | { kind: "opaque" }
  | { kind: "text" };

/** Linha da rajada ao ligar/desligar: ligar com texto que já pode estar no
 * prompt dos panes deixa a linha desconhecida até o próximo Enter/Ctrl-C. */
export function broadcastLineOnToggle(on: boolean): {
  line: string;
  known: boolean;
} {
  return { line: "", known: !on };
}

const BRACKETED_PASTE = /\x1b\[20[01]~/g;

export function classifyBroadcastInput(data: string): BroadcastInput {
  if (data === "\r" || data === "\n") return { kind: "enter" };
  if (data.includes("\x0f")) return { kind: "run_unknown" };
  if (/[\r\n]/.test(data)) {
    const parts = data.replace(BRACKETED_PASTE, "").split(/\r\n|\r|\n/);
    const rest = parts.pop() ?? "";
    return { kind: "paste_lines", run: parts, rest };
  }
  if (data === "\x7f") return { kind: "backspace" };
  if (data === "\x03") return { kind: "cancel" };
  if (/[\x00-\x1f]/.test(data)) return { kind: "opaque" };
  return { kind: "text" };
}
