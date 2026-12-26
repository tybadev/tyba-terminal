// Entrada do preview (`preview.html`, só no `vite dev`): o app de verdade com
// o IPC do Tauri trocado por um core falso e dados sintéticos, para fotografar
// cada tela e comparar com os quadros. `?screen=<nome>&theme=light|dark`.

import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";

import { APPROVALS, PREFS, handle, setup, state } from "./core";
import { SCENARIO_SETUP, runScenario } from "./scenarios";
import { ID } from "./fixtures";
import {
  CHILD_END_ROUND,
  CHILD_END_TRANSCRIPT,
  DOCK_ROUND,
  NEST_ROUND_1,
  GLANCE_ROUND,
  NEST_ROUND_2,
  NEST_ROUND_MANY,
  SUBAGENTS,
  SUBAGENT_FOCUS,
  SUBAGENT_TRANSCRIPTS,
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
// A rodada na gaveta como linha do tempo (quadro PainelAgentesLista22).
if (screen === "agents-waterfall") SUBAGENTS[ID.claudeApi] = GLANCE_ROUND;
// Um filho pede aprovação e outro foi interrompido.
if (screen === "agents-waterfall-ask") {
  SUBAGENTS[ID.claudeApi] = GLANCE_ROUND.map((run) =>
    run.agent_id === "g-docs-3"
      ? { ...run, status: "done" as const, interrupted: true, ended_at_ms: Date.now() - 20_000, activity_tool: null, activity_detail: null }
      : run,
  );
  APPROVALS.push({
    id: 7001,
    session_id: ID.claudeApi,
    command: "bun run db:migrate --env staging",
    cwd: null,
    risk: "yellow",
    risk_reason: null,
    context: null,
    requested_at_ms: Date.now() - 8000,
    agent_id: "g-bill-4",
  });
}
// A rodada assentada: todos concluídos.
if (screen === "agents-waterfall-done") {
  SUBAGENTS[ID.claudeApi] = GLANCE_ROUND.map((run, i) =>
    run.status === "done"
      ? run
      : {
          ...run,
          status: "done" as const,
          ended_at_ms: Date.now() - 2000 - (i % 4) * 1500,
          summary: "Done. Changes are in the working tree.",
          activity_tool: null,
          activity_detail: null,
        },
  );
}
// A gaveta com rodadas antigas (quadro PainelAgentesLista22): a rodada
// aninhada como a atual e oito rodadas concluídas atrás dela.
if (screen === "agents-rounds") {
  const n = 9;
  const old = Array.from({ length: Math.max(0, n - 1) }, (_, i) => ({
    ...NEST_ROUND_2[4],
    agent_id: `sa-old-${i + 1}`,
    description: ["audit the queue worker", "draft the changelog", "review PR 42", "profile the importer"][i % 4],
    round: i + 1,
    started_at_ms: Date.now() - (n - i) * 3_600_000,
    ended_at_ms: Date.now() - (n - i) * 3_600_000 + 95_000,
    summary: "## Delivery\n**Done.** Three files changed, tests green.",
  }));
  SUBAGENTS[ID.claudeApi] = [...NEST_ROUND_2.map((run) => ({ ...run, round: n })), ...old];
}
// O painel lateral com a lista (quadro PainelAgentesLista22): a rodada em que
// um subagente abre outro; `agents-side-many` é a rodada cheia.
if (screen.startsWith("agents-side")) {
  const sid = screen === "agents-side-split" ? ID.claudeSplit : ID.claudeApi;
  SUBAGENTS[sid] = screen === "agents-side-many" ? NEST_ROUND_MANY : NEST_ROUND_2;
  SUBAGENT_FOCUS[sid] = params.get("focus") ?? "sa-migr";
}
// O aviso de fim de filho no detalhe (quadro CartaoFimDeFilho22).
if (screen === "child-end") {
  SUBAGENTS[ID.claudeApi] = CHILD_END_ROUND;
  SUBAGENT_FOCUS[ID.claudeApi] = "ce-docs";
  SUBAGENT_TRANSCRIPTS["ce-docs"] = CHILD_END_TRANSCRIPT;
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
