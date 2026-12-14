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

/** Quanto da barra da M2b já andou (0 a 1): cada leitura avança um terço. */
export function returnProgress(returnIn: number | null): number {
  if (returnIn === null) return 0;
  return Math.min(1, Math.max(0, (RETURN_SECS - returnIn + 1) / RETURN_SECS));
}

/** O mouse andou o bastante, com o botão apertado, para começar o arraste. */
export function movedEnough(start: { x: number; y: number }, now: { x: number; y: number }): boolean {
  return Math.hypot(now.x - start.x, now.y - start.y) >= DRAG_THRESHOLD;
}
