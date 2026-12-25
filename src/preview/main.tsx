// Entrada do preview (`preview.html`, só no `vite dev`): o app de verdade com
// o IPC do Tauri trocado por um core falso e dados sintéticos, para fotografar
// cada tela e comparar com os quadros. `?screen=<nome>&theme=light|dark`.

import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";

import { PREFS, handle, setup, state } from "./core";
import { SCENARIO_SETUP, runScenario } from "./scenarios";
import { ID } from "./fixtures";
import {
  DOCK_ROUND,
  NEST_ROUND_1,
  NEST_ROUND_2,
  NEST_ROUND_MANY,
  SUBAGENTS,
  SUBAGENT_FOCUS,
  TREE_ROUND,
  TREE_STUCK_ROUND,
} from "./fixtures-screens";

type DockSeed = "strip" | "cards" | "focus";

const params = new URLSearchParams(location.search);
const screen = params.get("screen") ?? "main";
setup(SCENARIO_SETUP[screen] ?? {});
state.theme = params.get("theme") === "light" ? "light" : "dark";
{
  const f = params.get("font");
  state.font = f === "grotesk" || f === "mono" ? f : null;
}
// O tema lê o modo salvo antes de perguntar ao core: começa limpo.
localStorage.clear();
// A Aparência do quadro está no Sistema (dois terminais, claro e escuro).
if (screen === "settings-appearance") state.mode = "system";
// O FocusHUD sai desligado por padrão: os quadros dele ligam a chave.
if (screen.startsWith("focus-hud")) PREFS["pref.focus_hud"] = "on";
// A doca do subagente (quadro SubagenteNoPane22): a rodada nos dois claudes
// do api, a altura e o foco por tela (no `dock-wide`, o claude de tela
// cheia). As outras telas ficam no modo "só a janela Agentes", como os quadros
// delas foram fotografados; as Configurações mostram o padrão.
if (screen.startsWith("dock-")) {
  const sid = screen === "dock-wide" ? ID.claudeApi : ID.claudeSplit;
  // Sub do sub (quadro DocaSubDoSub22): `&round=nest1|nest2|many` troca a
  // rodada por uma em que um subagente abre outro; `&focus=<id>` escolhe quem
  // abre no foco; `&mode=strip|cards|focus` troca a altura.
  const nest = { nest1: NEST_ROUND_1, nest2: NEST_ROUND_2, many: NEST_ROUND_MANY }[params.get("round") ?? ""];
  SUBAGENTS[ID.claudeApi] = nest ?? DOCK_ROUND;
  SUBAGENTS[ID.claudeSplit] = nest ?? DOCK_ROUND;
  const seed: Record<string, [DockSeed, string | null]> = {
    "dock-strip": ["strip", null],
    "dock-cards": ["cards", null],
    "dock-focus": ["focus", "sa-fix"],
    "dock-stuck": ["focus", "sa-find"],
    "dock-done": ["focus", "sa-sec"],
    "dock-wide": ["focus", "sa-tests"],
  };
  const [seedMode, seedFocus] = seed[screen] ?? ["cards", null];
  const mode = (params.get("mode") as DockSeed | null) ?? seedMode;
  const focus = params.get("focus") ?? (nest ? null : seedFocus);
  if (focus) SUBAGENT_FOCUS[sid] = focus;
  (window as unknown as { __TYBA_PREVIEW_DOCK__?: Record<string, DockSeed> }).__TYBA_PREVIEW_DOCK__ = {
    [sid]: mode,
  };
} else if (!screen.startsWith("settings-")) {
  PREFS["pref.subagents_view"] = "window";
}
// A árvore de subagentes no cartão da lateral (quadro AgentesLateral22).
if (screen.startsWith("agents-tree")) {
  SUBAGENTS[ID.claudeApi] = TREE_ROUND;
  SUBAGENTS[ID.tyba] = TREE_STUCK_ROUND;
}
localStorage.setItem("tyba.theme", state.mode ?? state.theme);
localStorage.setItem("tyba.theme.migrated", "1");
if (state.font) localStorage.setItem("tyba.font", state.font);

mockWindows("main");
mockIPC((cmd, args) => handle(cmd, args as Record<string, unknown>), {
  shouldMockEvents: true,
});

await import("../main");
void runScenario(screen).catch((e) => console.error(e));
