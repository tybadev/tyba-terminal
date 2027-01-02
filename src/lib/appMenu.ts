import {
  ACTION_LABEL_KEYS,
  isTerminalAction,
  type Bindings,
  type KeyAction,
} from "./keys";

export type MenuItemSpec =
  | { kind: "separator" }
  | { kind: "predefined"; name: string; label?: string }
  | { kind: "action"; id: string; label: string; accelerator?: string };

export interface MenuSubmenuSpec {
  label: string;
  items: MenuItemSpec[];
}

export interface MenuSpec {
  submenus: MenuSubmenuSpec[];
}

export const MENU_EXTRA_IDS = [
  "menu:shortcuts",
  "menu:checkUpdates",
  "menu:docs",
  "menu:changelog",
  "menu:issues",
  "menu:services",
  "menu:renameWindow",
] as const;

export type MenuExtraId = (typeof MENU_EXTRA_IDS)[number];

export function isMenuExtraId(id: string): id is MenuExtraId {
  return (MENU_EXTRA_IDS as readonly string[]).includes(id);
}

const MODIFIERS: Record<string, string> = {
  meta: "Cmd",
  ctrl: "Ctrl",
  alt: "Alt",
  shift: "Shift",
};

/**
 * Converte o combo interno (`meta+shift+t`) para o formato do muda
 * (`Cmd+Shift+T`). Devolve `null` para combo que o parser do muda recusaria —
 * acelerador inválido derrubaria o item no core.
 */
export function toAccelerator(combo: string): string | null {
  const parts = combo.split("+").filter((part) => part.length > 0);
  if (parts.length < 2) return null;
  const key = parts[parts.length - 1];
  const modifiers = parts.slice(0, -1);
  if (key in MODIFIERS) return null;
  if (!modifiers.every((part) => part in MODIFIERS)) return null;
  const named = modifiers.map((part) => MODIFIERS[part]);
  return [...named, key.length === 1 ? key.toUpperCase() : key].join("+");
}

type Translate = (key: string) => string;

/**
 * Ação de terminal nunca propõe acelerador: no macOS o AppKit o consome antes
 * do webview, e ⌘C de menu desligaria o copiar dentro do xterm. O core repete a
 * recusa em `menu::sanitize_accelerator` — esta é a primeira camada, não a
 * única.
 */
function action(
  id: KeyAction,
  t: Translate,
  bindings: Bindings,
): MenuItemSpec {
  // Voltar de aba sem acelerador: no macOS o AppKit consumiria o ⌘[ antes do
  // webview, e dentro do editor de código ele é "desindentar". O atalho vive
  // no teclado do webview (ver `tabBackRoute`); o menu só lembra os dois.
  const accelerator =
    isTerminalAction(id) || id === "tabBack" ? null : toAccelerator(bindings[id]);
  return {
    kind: "action",
    id,
    label: t(ACTION_LABEL_KEYS[id]),
    ...(accelerator ? { accelerator } : {}),
  };
}

/**
 * "Encerrar todas as sessões": o core intercepta o clique (pergunta e
 * encerra) e ele nunca volta ao front. Mesmo id de `quit::KILL_ALL_MENU_ID`.
 */
export const KILL_ALL_SESSIONS_ID = "tyba:killAllSessions";

function extra(id: MenuExtraId, label: string): MenuItemSpec {
  return { kind: "action", id, label };
}

/**
 * Espelho do menu nativo. Rótulo de ação sai de `ACTION_LABEL_KEYS` e o
 * acelerador da tabela de atalhos do usuário — as duas fontes que o painel de
 * atalhos e a paleta já usam, para o menu nunca discordar delas.
 *
 * O core decide quais ids podem carregar acelerador (`menu::sanitize_accelerator`):
 * aqui pode-se propor, lá é que se aceita.
 */
export function buildMenuSpec(
  t: Translate,
  bindings: Bindings,
  /** Janela separada (item 21, Q3): "Renomear janela…" no menu Janela. */
  opts: { renameWindow?: boolean } = {},
): MenuSpec {
  return {
    submenus: [
      {
        label: "Tyba",
        items: [
          { kind: "predefined", name: "about", label: t("menuAbout") },
          extra("menu:checkUpdates", t("menuCheckUpdates")),
          { kind: "separator" },
          action("settings", t, bindings),
          extra("menu:shortcuts", t("shortcuts")),
          { kind: "separator" },
          { kind: "predefined", name: "services", label: t("menuServices") },
          { kind: "separator" },
          { kind: "predefined", name: "hide", label: t("menuHide") },
          {
            kind: "predefined",
            name: "hide_others",
            label: t("menuHideOthers"),
          },
          { kind: "predefined", name: "show_all", label: t("menuShowAll") },
          { kind: "separator" },
          {
            kind: "action",
            id: KILL_ALL_SESSIONS_ID,
            label: t("menuKillAllSessions"),
          },
          { kind: "predefined", name: "quit", label: t("menuQuit") },
        ],
      },
      {
        label: t("menuFile"),
        items: [
          action("newSession", t, bindings),
          action("newWorktreeSession", t, bindings),
          action("newTab", t, bindings),
          action("newWindow", t, bindings),
          { kind: "separator" },
          action("openFolder", t, bindings),
          { kind: "separator" },
          action("closePane", t, bindings),
          {
            kind: "predefined",
            name: "close_window",
            label: t("menuCloseWindow"),
          },
        ],
      },
      {
        label: t("menuEdit"),
        items: [
          { kind: "predefined", name: "undo", label: t("menuUndo") },
          { kind: "predefined", name: "redo", label: t("menuRedo") },
          { kind: "separator" },
          { kind: "predefined", name: "cut", label: t("menuCut") },
          { kind: "predefined", name: "copy", label: t("menuCopy") },
          { kind: "predefined", name: "paste", label: t("menuPaste") },
          {
            kind: "predefined",
            name: "select_all",
            label: t("menuSelectAll"),
          },
          { kind: "separator" },
          action("search", t, bindings),
        ],
      },
      {
        label: t("menuView"),
        items: [
          action("paletteActions", t, bindings),
          action("paletteSessions", t, bindings),
          action("filesFinder", t, bindings),
          { kind: "separator" },
          action("panel", t, bindings),
          action("toggleOrbit", t, bindings),
          action("openConnections", t, bindings),
          action("files", t, bindings),
          extra("menu:services", t("servicesTitle")),
        ],
      },
      {
        label: t("menuSession"),
        items: [
          action("splitRight", t, bindings),
          action("splitDown", t, bindings),
          action("paneZoom", t, bindings),
          { kind: "separator" },
          action("nextPane", t, bindings),
          action("prevTab", t, bindings),
          action("nextTab", t, bindings),
          action("tabBack", t, bindings),
        ],
      },
      {
        label: t("menuWindow"),
        items: [
          { kind: "predefined", name: "minimize", label: t("menuMinimize") },
          { kind: "predefined", name: "maximize", label: t("menuZoom") },
          {
            kind: "predefined",
            name: "fullscreen",
            label: t("menuFullscreen"),
          },
          ...(opts.renameWindow
            ? [
                { kind: "separator" } as const,
                extra("menu:renameWindow", t("menuRenameWindow")),
              ]
            : []),
          { kind: "separator" },
          {
            kind: "predefined",
            name: "bring_all_to_front",
            label: t("menuBringAllToFront"),
          },
        ],
      },
      {
        label: t("menuHelp"),
        items: [
          extra("menu:docs", t("aboutDocs")),
          extra("menu:changelog", t("aboutChangelog")),
          extra("menu:issues", t("menuReportIssue")),
        ],
      },
    ],
  };
}
