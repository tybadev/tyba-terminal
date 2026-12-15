/**
 * Largura da barra lateral esquerda, arrastável (dono, 2026-12-14): "regulável,
 * mas não deixar ir até o fim — limitar também o máximo; o mínimo é ocultar".
 */
export const SIDEBAR_DEFAULT_WIDTH = 272;
export const SIDEBAR_MIN_WIDTH = 220;
export const SIDEBAR_MAX_WIDTH = 400;
/** Arrastar abaixo disto oculta a barra, como o ⌘B. */
export const SIDEBAR_HIDE_BELOW = 160;
export const SIDEBAR_WIDTH_KEY = "pref.sidebar_width";

const clamp = (px: number) =>
  Math.min(SIDEBAR_MAX_WIDTH, Math.max(SIDEBAR_MIN_WIDTH, Math.round(px)));

/** Largura pedida pelo arrasto → largura válida, ou `null` para ocultar. */
export function sidebarDragWidth(px: number): number | null {
  if (!Number.isFinite(px) || px < SIDEBAR_HIDE_BELOW) return null;
  return clamp(px);
}

/** Pref gravada → largura válida; ausente ou lixo volta ao padrão. */
export function parseSidebarWidth(raw: string | null): number {
  const n = raw === null || raw.trim() === "" ? NaN : Number(raw);
  return Number.isFinite(n) ? clamp(n) : SIDEBAR_DEFAULT_WIDTH;
}
