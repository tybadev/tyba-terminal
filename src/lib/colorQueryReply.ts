import { parseRgb } from "./contrast";

/** Como a consulta OSC terminou: BEL (`\x07`) ou ST (`ESC \`). */
export type OscTerminator = "bel" | "st";

/**
 * A resposta a `OSC 10;?` (frente) ou `OSC 11;?` (fundo): a cor do papel do
 * tema atual, no formato do xterm (`rgb:RRRR/GGGG/BBBB`), fechada com o mesmo
 * terminador da consulta.
 *
 * O programa que pergunta (o Claude Code com tema "auto") escolhe a paleta
 * clara ou escura por esta cor, então ela tem de ser a do tema, não a que o
 * xterm guarda para a folha acrílica. `null` deixa a consulta para o xterm:
 * outro ident, lista de cores (`10;?;?`) ou cor que não se lê.
 */
export function colorQueryReply(input: {
  ident: number;
  data: string;
  colors: { foreground?: string; background?: string };
  terminator: OscTerminator;
}): string | null {
  if (input.data !== "?") return null;
  const css =
    input.ident === 10
      ? input.colors.foreground
      : input.ident === 11
        ? input.colors.background
        : undefined;
  const rgb = css ? parseRgb(css) : null;
  if (!rgb) return null;
  const channel = (c: number) => c.toString(16).padStart(2, "0").repeat(2);
  const end = input.terminator === "bel" ? "\x07" : "\x1b\\";
  return `\x1b]${input.ident};rgb:${rgb.map(channel).join("/")}${end}`;
}

// `ESC ] 1 0|1 ; ?` — o terminador é o byte seguinte.
const PREFIX = [0x1b, 0x5d, 0x31, -1, 0x3b, 0x3f];

/**
 * Anota, na ordem da saída, o terminador de cada `OSC 10;?`/`OSC 11;?`.
 *
 * O handler de OSC do xterm recebe só o conteúdo, não o terminador. A saída
 * passa por aqui antes do `term.write`, e o handler tira a próxima anotação —
 * o parser vê os mesmos bytes na mesma ordem. Consulta partida entre chunks
 * continua de onde parou. Fila vazia vira ST, que é o que o xterm usaria.
 */
export class ColorQueryTerminators {
  private matched = 0;
  private readonly queue: OscTerminator[] = [];

  feed(bytes: Uint8Array): void {
    for (const byte of bytes) {
      if (this.matched === PREFIX.length) {
        if (byte === 0x07) this.queue.push("bel");
        else if (byte === 0x1b) this.queue.push("st");
        this.matched = 0;
      }
      const want = PREFIX[this.matched];
      const hit = want === -1 ? byte === 0x30 || byte === 0x31 : byte === want;
      if (hit) this.matched += 1;
      else this.matched = byte === 0x1b ? 1 : 0;
    }
  }

  next(): OscTerminator {
    return this.queue.shift() ?? "st";
  }
}
