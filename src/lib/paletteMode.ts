export type PaletteMode =
  | "actions"
  | "files"
  | "sessions"
  | "history"
  | "snippets";

export const PALETTE_MODES: PaletteMode[] = [
  "actions",
  "files",
  "sessions",
  "history",
  "snippets",
];

/// Com o editor de launch config aberto só as ações valem: os outros modos
/// abrem arquivo, trocam de sessão ou escrevem no pane escondido atrás dele.
export const LAUNCH_EDITOR_PALETTE_MODES: PaletteMode[] = ["actions"];

/// Tab avança (Ações → Arquivos → Sessões → Histórico → Snippets → Ações),
/// Shift+Tab volta. Função pura pra testar o ciclo sem montar a paleta.
export function nextPaletteMode(
  mode: PaletteMode,
  dir: 1 | -1 = 1,
  modes: PaletteMode[] = PALETTE_MODES,
): PaletteMode {
  const count = modes.length;
  const index = modes.indexOf(mode);
  const base = index < 0 ? 0 : index;
  return modes[(((base + dir) % count) + count) % count];
}
