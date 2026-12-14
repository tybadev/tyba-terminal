import type { PermissionHelperView } from "./ipc";

/**
 * A janelinha encostada nos Ajustes (quadro PermissoesMac, M2a e M2b): o
 * que a página decide a partir da vista que o core manda. Estado, contagem
 * e confirmação vêm prontos de lá.
 */

/** Segundos da contagem até voltar ao TYBA (o `RETURN_SECS` do core). */
export const RETURN_SECS = 3;

/** Quanto o mouse anda com o botão apertado antes de virar arraste. */
export const DRAG_THRESHOLD = 4;

export type HelperFooter =
  /** Esperando o macOS confirmar: spinner e "Cancelar". */
  | "waiting"
  /** O macOS não informa: "Cancelar" e "Já liguei". */
  | "manual"
  /** Confirmada, contando: "Ficar aqui" e "Voltar ao TYBA". */
  | "counting"
  /** Confirmada, depois de "Ficar aqui": só "Voltar ao TYBA". */
  | "staying";

export function helperFooter(view: PermissionHelperView): HelperFooter {
  if (view.granted) return view.return_in === null ? "staying" : "counting";
  return view.readable ? "waiting" : "manual";
}

/**
 * A barra da M2b anda junto com a contagem real: do ponto em que a página
 * a vê pela primeira vez até encher no instante em que o core fecha a
 * janelinha. Com "3 s" na tela começa vazia; com "1 s", em dois terços. Nunca
 * está cheia enquanto ainda falta um segundo.
 */
export function returnBar(returnIn: number): { from: number; seconds: number } {
  const left = Math.min(RETURN_SECS, Math.max(0, returnIn));
  return { from: (RETURN_SECS - left) / RETURN_SECS, seconds: left };
}

/** O mouse andou o bastante, com o botão apertado, para começar o arraste. */
export function movedEnough(start: { x: number; y: number }, now: { x: number; y: number }): boolean {
  return Math.hypot(now.x - start.x, now.y - start.y) >= DRAG_THRESHOLD;
}
