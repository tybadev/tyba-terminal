/**
 * Soltar arquivo num painel (Finder, miniatura de captura do macOS): os
 * caminhos entram no painel como digitação, do jeito do Terminal.app e do
 * iTerm — cada um entre aspas simples, separados por espaço, com um espaço no
 * fim e SEM Enter. Nada aqui executa: quem aperta Enter é o dono.
 */

// C0, DEL e C1. Um nome de arquivo com `\n` viraria Enter no shell — o resto
// do nome seria um comando executado. Escapar dentro das aspas não basta: o
// próprio caractere chega ao PTY. Então o caminho é recusado.
const CONTROL = /[\x00-\x1f\x7f-\x9f]/;

/** O caminho entre aspas simples para o shell, ou `null` se ele tem caractere
 *  de controle (quebra de linha inclusive). */
export function shellQuotePath(path: string): string | null {
  if (!path || CONTROL.test(path)) return null;
  return `'${path.replaceAll("'", `'\\''`)}'`;
}

/** O texto a digitar no painel, ou `null` se nenhum caminho serve. Caminho
 *  recusado fica de fora; os outros entram. */
export function dropText(paths: readonly string[]): string | null {
  const quoted = paths
    .map(shellQuotePath)
    .filter((q): q is string => q !== null);
  return quoted.length ? `${quoted.join(" ")} ` : null;
}

export interface PaneBox {
  session: string;
  left: number;
  top: number;
  width: number;
  height: number;
}

/** O painel sob o ponto (coordenadas CSS da janela). Painel escondido tem
 *  caixa zerada e nunca ganha. */
export function paneAtPoint(
  point: { x: number; y: number },
  panes: readonly PaneBox[],
): string | null {
  for (const p of panes) {
    if (p.width <= 0 || p.height <= 0) continue;
    if (
      point.x >= p.left &&
      point.x < p.left + p.width &&
      point.y >= p.top &&
      point.y < p.top + p.height
    ) {
      return p.session;
    }
  }
  return null;
}

/**
 * A posição do evento de drag-drop do Tauri em pixels CSS. O tipo diz
 * "físico", mas o que chega depende do SO: no macOS (AppKit) e no Linux (GTK)
 * são pontos da view, antes do zoom da página; no Windows (WebView2), pixels
 * físicos, e o `devicePixelRatio` do Chromium já inclui o zoom.
 */
export function dropPointToCss(
  pos: { x: number; y: number },
  env: { windows: boolean; devicePixelRatio: number; zoom: number },
): { x: number; y: number } {
  const f = env.windows ? env.devicePixelRatio : env.zoom;
  const d = f > 0 ? f : 1;
  return { x: pos.x / d, y: pos.y / d };
}
