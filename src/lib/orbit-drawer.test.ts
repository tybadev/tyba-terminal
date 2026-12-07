import { describe, expect, test } from "bun:test";

import { staleTerminals, terminalStaleVars, toggleDrawer, type NodeRun, type Run } from "./orbit";

// Fixtures sintéticas (quadro GavetasOrbit): nada aqui veio de sessão real.
const nodeRun = (patch: Partial<NodeRun> = {}): NodeRun => ({
  status: "running",
  sessionId: "shell",
  startedAt: 1,
  finishedAt: null,
  exitCode: null,
  outputs: {},
  reason: null,
  ...patch,
});

const terminal = (id: string, node: string, staleVars: string[], patch: Partial<Run> = {}): Run => ({
  id,
  graphId: "g",
  startedAt: 0,
  finishedAt: null,
  status: "running",
  nodes: { [node]: nodeRun({ staleVars }) },
  terminals: [node],
  ...patch,
});

describe("gavetas: uma por vez", () => {
  test("abrir troca a de cima; o mesmo botão fecha", () => {
    expect(toggleDrawer(null, "vars")).toEqual({ kind: "vars" });
    expect(toggleDrawer({ kind: "vars" }, "ints")).toEqual({ kind: "ints" });
    expect(toggleDrawer({ kind: "ints" }, "roles")).toEqual({ kind: "roles", start: {} });
    expect(toggleDrawer({ kind: "roles", start: {} }, "roles")).toBeNull();
    expect(toggleDrawer({ kind: "vars" }, "vars")).toBeNull();
    // B4: Moldes é a quarta, e o botão abre na biblioteca (não no formulário).
    expect(toggleDrawer({ kind: "roles", start: {} }, "molds")).toEqual({
      kind: "molds",
      creating: false,
    });
    expect(toggleDrawer({ kind: "molds", creating: true }, "molds")).toBeNull();
  });
});

describe("aviso de reaplicar (O2)", () => {
  test("sem Terminal ao vivo com variável mudada, sem aviso", () => {
    expect(staleTerminals([])).toEqual({ nodes: [], vars: [] });
    expect(staleTerminals([terminal("r1", "t", [])])).toEqual({ nodes: [], vars: [] });
  });

  test("um chip por nó afetado e as variáveis que mudaram, sem repetir", () => {
    const runs = [terminal("r1", "dev", ["API_URL"]), terminal("r2", "logs", ["API_URL", "MODELO"])];
    expect(staleTerminals(runs)).toEqual({ nodes: ["dev", "logs"], vars: ["API_URL", "MODELO"] });
    expect(terminalStaleVars(runs, "logs")).toEqual(["API_URL", "MODELO"]);
  });

  test("Terminal fechado (parado para reabrir) sai do aviso", () => {
    const closed = terminal("r1", "dev", ["API_URL"], { status: "stopped" });
    expect(staleTerminals([closed])).toEqual({ nodes: [], vars: [] });
    expect(terminalStaleVars([closed], "dev")).toEqual([]);
  });

  test("V3: na mesma sessão, o chip só no Terminal que abriu antes da mudança", () => {
    const live: Run = {
      id: "r1",
      graphId: "g",
      startedAt: 0,
      finishedAt: null,
      status: "running",
      nodes: { api: nodeRun({ staleVars: ["API_URL"] }), front: nodeRun({ sessionId: "shell-2" }) },
      terminals: ["api", "front"],
    };
    expect(staleTerminals([live])).toEqual({ nodes: ["api"], vars: ["API_URL"] });
    expect(terminalStaleVars([live], "api")).toEqual(["API_URL"]);
    expect(terminalStaleVars([live], "front")).toEqual([]);
    // Reaberto, o core zera a lista dele; a do outro fica.
    const reopened = { ...live, nodes: { ...live.nodes, api: nodeRun({ sessionId: "shell-3" }) } };
    expect(terminalStaleVars([reopened], "api")).toEqual([]);
  });

  test("run do ▶ não conta", () => {
    const played = terminal("r1", "dev", ["API_URL"], { terminals: [] });
    expect(staleTerminals([played])).toEqual({ nodes: [], vars: [] });
  });
});
