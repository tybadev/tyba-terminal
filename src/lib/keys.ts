import { isArrowKey } from "./commandLine";
import type { AgentRunner } from "./ipc";
import { IS_MAC } from "./platform";

export type KeyAction =
  | "paletteActions"
  | "paletteSessions"
  | "paletteHistory"
  | "paletteSnippets"
  | "panel"
  | "files"
  | "clear"
  | "filesFinder"
  | "settings"
  | "newSession"
  | "newWorktreeSession"
  | "newTab"
  | "newWindow"
  | "closePane"
  | "openFolder"
  | "prevSession"
  | "nextSession"
  | "nextAttentionSession"
  | "prevTab"
  | "nextTab"
  | "tabBack"
  | "splitRight"
  | "splitDown"
  | "nextPane"
  | "paneLeft"
  | "paneRight"
  | "paneUp"
  | "paneDown"
  | "paneZoom"
  | "paneSwapLeft"
  | "paneSwapRight"
  | "paneSwapUp"
  | "paneSwapDown"
  | "paneBack"
  | "copy"
  | "paste"
  | "search"
  | "selectAll"
  | "richInput"
  | "promptLine"
  | "toggleOrbit";

export const KEY_ACTIONS: KeyAction[] = [
  "paletteActions",
  "paletteSessions",
  "paletteHistory",
  "paletteSnippets",
  "panel",
  "files",
  "filesFinder",
  "clear",
  "settings",
  "newSession",
  "newWorktreeSession",
  "newTab",
  "newWindow",
  "closePane",
  "openFolder",
  "prevSession",
  "nextSession",
  "nextAttentionSession",
  "prevTab",
  "nextTab",
  "tabBack",
  "splitRight",
  "splitDown",
  "nextPane",
  "paneLeft",
  "paneRight",
  "paneUp",
  "paneDown",
  "paneZoom",
  "paneSwapLeft",
  "paneSwapRight",
  "paneSwapUp",
  "paneSwapDown",
  "paneBack",
  "copy",
  "paste",
  "search",
  "selectAll",
  "richInput",
  "promptLine",
  "toggleOrbit",
];

export type KeyCategory =
  | "general"
  | "sessions"
  | "tabs"
  | "panes"
  | "navigation"
  | "terminal";

export const KEY_CATEGORY_ORDER: KeyCategory[] = [
  "general",
  "sessions",
  "tabs",
  "panes",
  "navigation",
  "terminal",
];

export const KEY_ACTION_CATEGORY: Record<KeyAction, KeyCategory> = {
  paletteActions: "general",
  paletteSessions: "general",
  paletteHistory: "general",
  paletteSnippets: "general",
  panel: "general",
  files: "general",
  clear: "general",
  filesFinder: "general",
  settings: "general",
  newSession: "sessions",
  newWorktreeSession: "sessions",
  newWindow: "sessions",
  openFolder: "sessions",
  newTab: "tabs",
  closePane: "tabs",
  splitRight: "panes",
  splitDown: "panes",
  prevSession: "navigation",
  nextSession: "navigation",
  nextAttentionSession: "navigation",
  prevTab: "navigation",
  nextTab: "navigation",
  tabBack: "navigation",
  nextPane: "navigation",
  paneLeft: "navigation",
  paneRight: "navigation",
  paneUp: "navigation",
  paneDown: "navigation",
  paneZoom: "panes",
  paneSwapLeft: "panes",
  paneSwapRight: "panes",
  paneSwapUp: "panes",
  paneSwapDown: "panes",
  paneBack: "panes",
  copy: "terminal",
  paste: "terminal",
  search: "terminal",
  selectAll: "terminal",
  richInput: "general",
  promptLine: "general",
  toggleOrbit: "general",
};

export const ACTION_LABEL_KEYS: Record<KeyAction, string> = {
  paletteActions: "paletteActions",
  paletteSessions: "paletteSessions",
  paletteHistory: "paletteHistory",
  paletteSnippets: "paletteSnippets",
  panel: "togglePanel",
  files: "filesPanel",
  clear: "clearScreen",
  filesFinder: "filesFinder",
  settings: "settings",
  newSession: "newSession",
  newWorktreeSession: "worktreeNewSession",
  newTab: "newTab",
  newWindow: "newWindow",
  closePane: "closePane",
  openFolder: "openProjectFolder",
  prevSession: "prevSessionNav",
  nextSession: "nextSessionNav",
  nextAttentionSession: "nextAttentionSessionNav",
  prevTab: "prevTabNav",
  nextTab: "nextTabNav",
  tabBack: "tabBackNav",
  splitRight: "splitRight",
  splitDown: "splitDown",
  nextPane: "nextPane",
  paneLeft: "paneLeft",
  paneRight: "paneRight",
  paneUp: "paneUp",
  paneDown: "paneDown",
  paneZoom: "paneZoom",
  paneSwapLeft: "paneSwapLeft",
  paneSwapRight: "paneSwapRight",
  paneSwapUp: "paneSwapUp",
  paneSwapDown: "paneSwapDown",
  paneBack: "paneBack",
  copy: "copySelection",
  paste: "pasteClipboard",
  search: "searchTerminal",
  selectAll: "selectAllTerminal",
  richInput: "richInputToggle",
  promptLine: "promptModeEnabled",
  toggleOrbit: "toggleOrbit",
};

export const KEY_CATEGORY_LABEL_KEYS: Record<KeyCategory, string> = {
  general: "catGeneral",
  sessions: "catSessions",
  tabs: "catTabs",
  panes: "catPanes",
  navigation: "catNavigation",
  terminal: "catTerminal",
};

export function isTerminalAction(action: KeyAction): boolean {
  return KEY_ACTION_CATEGORY[action] === "terminal";
}

/**
 * Com o Orbit aberto, o teclado é dele: das ações do app (atalho ou menu
 * nativo) só valem as que não mexem na grade de terminais escondida embaixo.
 * ⌘L mandaria `clear` a outro shell, ⌘T abriria aba onde não se vê; o ⌘W
 * vale, mas no Orbit fecha a janela (perguntando se há agente rodando), nunca
 * o pane escondido; o resto (copiar, colar, selecionar) fica com o xterm do nó. O
 * ⌘⇧G do Rich Input vale: no Orbit ele abre o compositor (B2), não a caixa
 * da grade escondida. O ⌘⇧D (dividir abaixo) também: no Orbit é o Design
 * Mode do nó Navegador selecionado (B7).
 */
export function allowedUnderOrbit(action: KeyAction): boolean {
  return (
    action === "newWindow" ||
    action === "closePane" ||
    action === "toggleOrbit" ||
    action === "richInput" ||
    action === "splitDown"
  );
}

/**
 * O que mexe na grade, nas abas ou na sessão ativa sem ser um `KeyAction`:
 * acorde fora da tabela de atalhos, item da paleta, botão, aviso.
 */
export const GRID_PATHS = [
  /** ⌘1…9. */
  "goToTab",
  "resizePane",
  "goToSession",
  "openRemote",
  /** Histórico e snippets: escrevem na linha do pane ativo. */
  "insertLine",
  "openFile",
  /** Git, Docker, Serviços, Estatísticas, quadro de agentes. */
  "openScreen",
  "applyLaunchConfig",
  /** Abrir outro rascunho descartaria o que está na tela. */
  "newLaunchConfig",
  "handoff",
] as const;

export type GridPath = (typeof GRID_PATHS)[number];
export type LaunchEditorPath = KeyAction | GridPath;

function isGridPath(path: LaunchEditorPath): path is GridPath {
  return (GRID_PATHS as readonly LaunchEditorPath[]).includes(path);
}

/** As ações que, no editor de launch config, agem no rascunho. */
const LAUNCH_DRAFT_ACTIONS = [
  "splitRight",
  "splitDown",
  "newTab",
  "closePane",
  "prevTab",
  "nextTab",
  "nextPane",
  "goToTab",
] as const satisfies readonly LaunchEditorPath[];

export type LaunchDraftAction = (typeof LAUNCH_DRAFT_ACTIONS)[number];

function isLaunchDraftAction(path: LaunchEditorPath): path is LaunchDraftAction {
  return (LAUNCH_DRAFT_ACTIONS as readonly LaunchEditorPath[]).includes(path);
}

/**
 * Com o editor de launch config aberto, a grade de terminais fica escondida
 * atrás dele. Para onde vai cada ação do app — a única regra, para teclado,
 * menu nativo, paleta, botões e avisos:
 * - `draft`: age no rascunho (⌘D divide o pane do desenho, não o escondido);
 * - `blocked`: mexeria na grade que não se vê (⌘L limparia outro shell);
 * - `app`: segue o caminho normal (paleta, configurações, área de transferência).
 */
export function launchEditorRoute(
  action: LaunchEditorPath,
): { to: "draft"; action: LaunchDraftAction } | { to: "blocked" } | { to: "app" } {
  if (isLaunchDraftAction(action)) return { to: "draft", action };
  if (isGridPath(action)) return { to: "blocked" };
  const category = KEY_ACTION_CATEGORY[action];
  const blocked =
    category === "tabs" ||
    category === "panes" ||
    category === "navigation" ||
    (category === "sessions" && action !== "newWindow") ||
    action === "files" ||
    action === "clear" ||
    action === "search" ||
    action === "richInput" ||
    action === "promptLine";
  return { to: blocked ? "blocked" : "app" };
}

/**
 * ⇧+seta com ⌘/Ctrl num campo de texto é seleção de texto (⌘⇧← vai ao começo
 * da linha): no editor de launch config o campo fica com ela, não o atalho.
 */
export function isTextSelectionCombo(combo: string): boolean {
  return /\bshift\+arrow(left|right|up|down)$/.test(combo);
}

export function actionsByCategory(): [KeyCategory, KeyAction[]][] {
  return KEY_CATEGORY_ORDER.map((cat) => [
    cat,
    KEY_ACTIONS.filter((a) => KEY_ACTION_CATEGORY[a] === cat),
  ]);
}

export type Bindings = Record<KeyAction, string>;

export const MAC_BINDINGS: Bindings = {
  paletteActions: "meta+p",
  paletteSessions: "meta+shift+p",
  paletteHistory: "meta+r",
  paletteSnippets: "meta+shift+r",
  panel: "meta+b",
  files: "meta+shift+e",
  clear: "meta+l",
  filesFinder: "meta+e",
  settings: "meta+,",
  newSession: "meta+n",
  newWorktreeSession: "meta+shift+t",
  newTab: "meta+t",
  newWindow: "meta+shift+n",
  closePane: "meta+w",
  openFolder: "meta+o",
  prevSession: "meta+shift+arrowup",
  nextSession: "meta+shift+arrowdown",
  nextAttentionSession: "meta+shift+a",
  prevTab: "meta+shift+arrowleft",
  nextTab: "meta+shift+arrowright",
  tabBack: "meta+[",
  splitRight: "meta+d",
  splitDown: "meta+shift+d",
  nextPane: "meta+]",
  paneLeft: "meta+alt+arrowleft",
  paneRight: "meta+alt+arrowright",
  paneUp: "meta+alt+arrowup",
  paneDown: "meta+alt+arrowdown",
  paneZoom: "meta+shift+enter",
  paneSwapLeft: "meta+alt+shift+arrowleft",
  paneSwapRight: "meta+alt+shift+arrowright",
  paneSwapUp: "meta+alt+shift+arrowup",
  paneSwapDown: "meta+alt+shift+arrowdown",
  paneBack: "meta+alt+[",
  copy: "meta+c",
  paste: "meta+v",
  search: "meta+f",
  selectAll: "meta+a",
  richInput: "meta+shift+g",
  promptLine: "meta+shift+l",
  toggleOrbit: "meta+shift+m",
};

export const PC_BINDINGS: Bindings = {
  paletteActions: "ctrl+shift+p",
  paletteSessions: "ctrl+alt+shift+p",
  paletteHistory: "ctrl+shift+r",
  paletteSnippets: "ctrl+alt+shift+r",
  panel: "ctrl+shift+b",
  files: "ctrl+shift+e",
  clear: "ctrl+alt+l",
  filesFinder: "ctrl+alt+e",
  settings: "ctrl+,",
  newSession: "ctrl+shift+n",
  newWorktreeSession: "ctrl+alt+shift+t",
  newTab: "ctrl+shift+t",
  newWindow: "ctrl+alt+shift+n",
  closePane: "ctrl+shift+w",
  openFolder: "ctrl+shift+o",
  prevSession: "ctrl+shift+arrowup",
  nextSession: "ctrl+shift+arrowdown",
  nextAttentionSession: "ctrl+alt+shift+a",
  prevTab: "ctrl+pageup",
  nextTab: "ctrl+pagedown",
  tabBack: "alt+[",
  splitRight: "ctrl+alt+d",
  splitDown: "ctrl+shift+d",
  nextPane: "ctrl+tab",
  paneLeft: "ctrl+alt+arrowleft",
  paneRight: "ctrl+alt+arrowright",
  paneUp: "ctrl+alt+arrowup",
  paneDown: "ctrl+alt+arrowdown",
  // Sem tecla de fábrica no PC (o dono escolhe no editor de atalhos).
  // Ctrl+Alt+[ é o AltGr+[ de teclados europeus, Alt+Shift+setas é do
  // CodeMirror e das TUIs, Ctrl+Shift+Enter é a quebra de linha do agente.
  paneZoom: "",
  paneSwapLeft: "",
  paneSwapRight: "",
  paneSwapUp: "",
  paneSwapDown: "",
  paneBack: "",
  copy: "ctrl+shift+c",
  paste: "ctrl+shift+v",
  search: "ctrl+shift+f",
  selectAll: "ctrl+shift+a",
  richInput: "ctrl+shift+g",
  promptLine: "ctrl+shift+l",
  toggleOrbit: "ctrl+alt+m",
};

export const DEFAULT_BINDINGS: Bindings = IS_MAC ? MAC_BINDINGS : PC_BINDINGS;

export const TAB_DIGIT_MODIFIER = IS_MAC ? "meta" : "alt";

export function isTabDigitChord(e: KeyboardEvent): boolean {
  const held = IS_MAC ? e.metaKey && !e.altKey : e.altKey && !e.metaKey;
  return held && !e.ctrlKey && !e.shiftKey;
}

export function isPaneResizeChord(e: KeyboardEvent): boolean {
  return IS_MAC
    ? e.metaKey && e.ctrlKey && !e.shiftKey && !e.altKey
    : e.ctrlKey && e.altKey && e.shiftKey && !e.metaKey;
}

export const PANE_RESIZE_COMBO_PREFIX = IS_MAC ? "meta+ctrl" : "ctrl+alt+shift";

/**
 * Voltar de aba com o foco DENTRO do editor de código. Lá o ⌘[ é do
 * CodeMirror (desindentar) e fica com ele; o voltar passa a este acorde. No
 * editor não há panes, então o acorde de foco de pane não perde nada.
 */
export const TAB_BACK_EDITOR_COMBO = IS_MAC
  ? "meta+alt+arrowleft"
  : "ctrl+alt+arrowleft";

/**
 * Quem fica com o acorde de voltar: `back` (volta de aba), `native` (deixa o
 * editor de código tratar — ⌘[ desindenta) ou `null` (não é voltar).
 */
export function tabBackRoute(
  combo: string | null,
  bindings: Bindings,
  inCodeEditor: boolean,
): "back" | "native" | null {
  if (!combo) return null;
  if (combo === bindings.tabBack) return inCodeEditor ? "native" : "back";
  if (inCodeEditor && combo === TAB_BACK_EDITOR_COMBO) return "back";
  return null;
}

export const OPEN_LATEST_SESSION_COMBO = IS_MAC
  ? "meta+shift+o"
  : "ctrl+alt+shift+o";

export const SEND_PROMPT_COMBO = IS_MAC ? "meta+enter" : "ctrl+enter";

export function tabDigitCombo(index: number): string {
  return `${TAB_DIGIT_MODIFIER}+${index}`;
}

export const BINDINGS_PREF_KEY = "pref.keybindings";

export const captureState = { active: false };

/**
 * No mac, Option troca a tecla pelo caractere dela (⌥[ vira "“"), e o combo
 * ⌘⌥[ nunca casaria. Caractere fora do ASCII com Option: a tecla do
 * `code` (posição do teclado americano). Só no mac — no PC Ctrl+Alt é o
 * AltGr, e "€" (AltGr+E) viraria um atalho.
 */
export function optionBaseKey(key: string, code: string | undefined): string {
  if (key.length !== 1 || key.charCodeAt(0) < 128 || !code) return key;
  if (code === "BracketLeft") return "[";
  if (code === "BracketRight") return "]";
  const letter = /^Key([A-Z])$/.exec(code);
  if (letter) return letter[1].toLowerCase();
  const digit = /^Digit(\d)$/.exec(code);
  return digit ? digit[1] : key;
}

export function comboOf(e: KeyboardEvent): string | null {
  const key = (
    IS_MAC && e.altKey ? optionBaseKey(e.key, e.code) : e.key
  ).toLowerCase();
  if (["meta", "control", "alt", "shift"].includes(key)) return null;
  const parts: string[] = [];
  if (e.metaKey) parts.push("meta");
  if (e.ctrlKey) parts.push("ctrl");
  if (e.altKey) parts.push("alt");
  if (e.shiftKey) parts.push("shift");
  if (parts.length === 0) return null;
  parts.push(key);
  return parts.join("+");
}

const SHARED_SYMBOLS: Record<string, string> = {
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
  enter: "↵",
  escape: "⎋",
  " ": "␣",
};

const MAC_SYMBOLS: Record<string, string> = {
  ...SHARED_SYMBOLS,
  meta: "⌘",
  ctrl: "⌃",
  alt: "⌥",
  shift: "⇧",
  tab: "⇥",
  pageup: "⇞",
  pagedown: "⇟",
};

const PC_SYMBOLS: Record<string, string> = {
  ...SHARED_SYMBOLS,
  meta: "Super",
  ctrl: "Ctrl",
  alt: "Alt",
  shift: "Shift",
  tab: "Tab",
  pageup: "PgUp",
  pagedown: "PgDn",
};

const SYMBOLS = IS_MAC ? MAC_SYMBOLS : PC_SYMBOLS;

const COMBO_SEPARATOR = IS_MAC ? "" : "+";

export function formatCombo(combo: string): string {
  return comboKeys(combo).join(COMBO_SEPARATOR);
}

export function comboKeys(combo: string): string[] {
  // Ação sem atalho ("" — ver `PC_BINDINGS`): nenhuma tecla.
  if (!combo) return [];
  return combo
    .split("+")
    .map((part) => SYMBOLS[part] ?? part.toUpperCase());
}

/**
 * O atalho do "Trocar com o vizinho" no menu do pane (quadro Z1: ⌘⌥⇧
 * ←→↑↓): os modificadores comuns às quatro trocas e as setas. Se o dono
 * separou as quatro em acordes diferentes, cada uma com o seu.
 */
export function swapHintLabel(bindings: Bindings): string {
  const combos = [
    bindings.paneSwapLeft,
    bindings.paneSwapRight,
    bindings.paneSwapUp,
    bindings.paneSwapDown,
  ];
  const prefixes = combos.map((c) => c.split("+").slice(0, -1).join("+"));
  const keys = combos.map((c) => c.split("+").pop() ?? "");
  const arrows = ["arrowleft", "arrowright", "arrowup", "arrowdown"];
  if (prefixes.every((p) => p === prefixes[0]) && keys.every((k, i) => k === arrows[i])) {
    const mods = comboKeys(`${prefixes[0]}+x`).slice(0, -1).join(COMBO_SEPARATOR);
    return `${mods} ←→↑↓`;
  }
  return combos.filter(Boolean).map(formatCombo).join(" ");
}

/**
 * Quem fica com o acorde de maximizar: com o foco na caixa de prompt
 * (RichInput), ⌘⇧↩ é dela (Shift+Enter quebra a linha); fora, maximiza.
 */
export function paneZoomRoute(
  combo: string | null,
  bindings: Bindings,
  inRichInput: boolean,
): "zoom" | "native" | null {
  if (!combo || combo !== bindings.paneZoom) return null;
  return inRichInput ? "native" : "zoom";
}

/**
 * B2: um combo casa com QUALQUER binding gravado na tabela ativa — não só
 * pane-nav. `comboOf` já devolve `null` pra tecla sem modificador (setas
 * puras seguem pro terminal como sempre), então este helper só precisa
 * comparar strings.
 */
export function isBoundCombo(bindings: Bindings, combo: string | null): boolean {
  if (!combo) return false;
  return (Object.values(bindings) as string[]).includes(combo);
}

/**
 * Review r1 (v0.6.2), MINOR: a decisão INTEIRA de
 * `TerminalView.attachCustomKeyEventHandler` pro caso de seta, extraída pra
 * função pura testável — sem isso só dava pra testar `isBoundCombo` isolado,
 * não o handler de verdade. `isBoundCombo` sozinho não bastava: o resize de
 * painel (Ctrl+Alt+Shift+Seta no PC, Meta+Ctrl+Seta no mac —
 * `isPaneResizeChord`/`PANE_RESIZE_COMBO_PREFIX`) fica FORA do mapa
 * `Bindings` (App.tsx reconhece por modificador, não por entrada na
 * tabela), então sofria do MESMO bug do B2 sem que `isBoundCombo` pudesse
 * pegá-lo.
 *
 * Devolve `false` quando a tecla NÃO pode ir pro PTY (é atalho do app ou
 * resize de painel); `true` quando pode (segue a regra antiga de
 * `swallowArrows`).
 */
export function keydownGoesToPty(
  event: KeyboardEvent,
  bindings: Bindings,
  swallowArrows: boolean,
): boolean {
  if (!isArrowKey(event.key)) return true;
  if (isBoundCombo(bindings, comboOf(event))) return false;
  if (isPaneResizeChord(event)) return false;
  return !swallowArrows;
}

/**
 * ESC + CR: a quebra de linha que o composer de um agente entende.
 *
 * O TUI do Claude lê `\r` cru como ENVIAR e `\x1b\r` —
 * meta+Enter — como "abre linha nova aqui". É exatamente a sequência que o
 * `/terminal-setup` do Claude grava no iTerm2 e no VS Code quando configura
 * Shift+Enter; o TYBA faz o mesmo por dentro, sem pedir setup nenhum.
 */
export const PTY_NEWLINE = "\x1b\r";

/**
 * Ctrl+Enter no protocolo de teclado do kitty (CSI u): codepoint 13 (Enter),
 * modificador 5 (1 + Ctrl).
 *
 * É o "manda já" do Claude Code: com mensagem na fila, ele interrompe o
 * passo atual e envia. O Claude lê CSI u mesmo sem o terminal ter ligado o
 * protocolo — ele pergunta `\x1b[?u`, o xterm.js 5.5 não responde, e ainda
 * assim `\x1b[13;5u` chega como Ctrl+Enter (provado num PTY com API falsa: a
 * fila sai na hora; com `\x1b\r` ou `\r` ela fica parada).
 */
export const PTY_CTRL_ENTER = "\x1b[13;5u";

/**
 * Os bytes a escrever no PTY para um Enter com modificador num composer de
 * agente, ou `null` quando a tecla segue o caminho normal do xterm.
 *
 * Por que existe: o xterm manda `\r` para Enter com QUALQUER modificador, e o
 * TYBA nasce com `macOptionIsMeta: false` (mexer nisso quebraria Option+letra
 * em teclado ABNT2). Sem esta troca, Shift, Ctrl e Option com Enter chegavam
 * ao agente indistinguíveis de um Enter pelado.
 *
 * - Shift+Enter e Option+Enter: `PTY_NEWLINE`, quebra de linha.
 * - Ctrl+Enter (só Ctrl): no Claude, `PTY_CTRL_ENTER` — o "manda já" da fila
 *   que o próprio Claude sugere. Como quebra de linha ele nunca funcionava.
 *   No codex e nos outros segue quebra de linha: não há evidência de que eles
 *   deem outro sentido à tecla.
 *
 * `agent` é quem lê o teclado na sessão — gerenciada ou agente cru detectado
 * no shell. Sem agente nada muda: em `vim` um Shift+Enter que virasse ESC+CR
 * sairia do modo de inserção, que é o oposto do que se pediu.
 *
 * ⌘+Enter fica DE FORA de propósito: é o `SEND_PROMPT_COMBO` do mac, e no
 * Windows/Linux Meta é a tecla do sistema. Enviar continua sendo Enter.
 */
export function ptyEnterFor(
  event: KeyboardEvent,
  agent: AgentRunner | null,
): string | null {
  if (agent === null) return null;
  if (event.key !== "Enter") return null;
  if (event.metaKey) return null;
  const onlyCtrl = event.ctrlKey && !event.shiftKey && !event.altKey;
  if (onlyCtrl && agent === "claude_code") return PTY_CTRL_ENTER;
  const modified = event.shiftKey || event.ctrlKey || event.altKey;
  return modified ? PTY_NEWLINE : null;
}

/** Só os atalhos que fogem do padrão: é isso que vai para o config.toml, que
 * guarda apenas os ajustes e assim serve em Mac e PC. */
export function bindingOverrides(
  bindings: Bindings,
  defaults: Bindings = DEFAULT_BINDINGS,
): Partial<Bindings> {
  const out: Partial<Bindings> = {};
  for (const action of KEY_ACTIONS) {
    if (bindings[action] !== defaults[action]) out[action] = bindings[action];
  }
  return out;
}

export function parseBindings(raw: string | null): Bindings {
  if (!raw) return { ...DEFAULT_BINDINGS };
  try {
    const parsed = JSON.parse(raw) as Partial<Bindings>;
    const merged = { ...DEFAULT_BINDINGS };
    for (const action of KEY_ACTIONS) {
      const combo = parsed[action];
      if (typeof combo === "string" && combo.includes("+")) {
        merged[action] = combo;
      }
    }
    return merged;
  } catch {
    return { ...DEFAULT_BINDINGS };
  }
}
