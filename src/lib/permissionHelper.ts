import type { PermissionHelperView } from "./ipc";

/**
 * A janelinha encostada nos Ajustes (quadro Permissões do Mac 2.2, P2–P4): o
 * que a página decide a partir da vista que o core manda. Estado, contagem
 * e confirmação vêm prontos de lá.
 */

/** Segundos da contagem até voltar ao TYBA (o `RETURN_SECS` do core). */
export const RETURN_SECS = 3;

/** Quanto o mouse anda com o botão apertado antes de virar arraste. */
export const DRAG_THRESHOLD = 4;

export type HelperFooter =
  /** Esperando o macOS confirmar: spinner, "Aguardando o macOS…" e "Cancelar". */
  | "waiting"
  /** Espera o macOS e também aceita a pessoa dizer que ligou: aviso,
   *  "Cancelar" e "Pronto, liguei". */
  | "manual"
  /** Confirmada: contagem (se houver), "Ficar" e "Voltar agora". */
  | "done";

export function helperFooter(view: PermissionHelperView): HelperFooter {
  if (view.granted) return "done";
  return view.manual ? "manual" : "waiting";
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
