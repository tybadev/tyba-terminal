import { describe, expect, test } from "bun:test";

import {
  accepts,
  createdFlow,
  hostedAgentOf,
  importItems,
  isLiveRun,
  isOrchestrator,
  liveRunNodes,
  newNode,
  nodeControls,
  nodeSession,
  produces,
  shownSession,
  terminalClosedInLive,
  terminalLive,
  terminalRun,
  terminalTitle,
  type Graph,
  type NodeRun,
  type Run,
} from "./orbit";

// Fixtures sintéticas (nó Terminal, O1): nada aqui veio de sessão real.
const nodeRun = (patch: Partial<NodeRun> = {}): NodeRun => ({
  status: "waiting",
  sessionId: null,
  startedAt: null,
  finishedAt: null,
  exitCode: null,
  outputs: {},
  reason: null,
  ...patch,
});

const run = (nodes: Record<string, NodeRun>, patch: Partial<Run> = {}): Run => ({
  id: "r1",
  graphId: "g",
  startedAt: 0,
  finishedAt: null,
  status: "running",
  nodes,
  ...patch,
});

const termKind = { type: "terminal", dir: "/srv/api" } as const;

describe("nó Terminal: sessão ao vivo", () => {
  const live = run(
    {
      t: nodeRun({ status: "running", sessionId: "shell-1" }),
      c: nodeRun({ status: "running", sessionId: "s-c" }),
    },
    { terminals: ["t"] },
  );

  test("o Terminal aberto mostra o shell dele", () => {
    expect(nodeSession(termKind, live, "t", true)).toBe("shell-1");
    expect(terminalLive(live, "t")).toBe(true);
  });

  test("fechado (run concluído), sem terminal e sem 'ao vivo'", () => {
    const closed = run({ t: nodeRun({ status: "done", sessionId: "shell-1" }) }, {
      terminals: ["t"],
      status: "done",
    });
    expect(nodeSession(termKind, closed, "t", true)).toBeNull();
    expect(terminalLive(closed, "t")).toBe(false);
    expect(isLiveRun(closed)).toBe(false);
  });

  test("o run do ▶ não é sessão ao vivo", () => {
    const played = run({ t: nodeRun({ status: "running", sessionId: "x" }) }, { terminals: [] });
    expect(isLiveRun(played)).toBe(false);
    expect(terminalLive(played, "t")).toBe(false);
    expect(isLiveRun(null)).toBe(false);
  });

  test("só o nó que segura a sessão está ao vivo", () => {
    expect(terminalLive(live, "c")).toBe(false);
    expect(isLiveRun(live)).toBe(true);
  });

  test("o ⋯ do Terminal não oferece parar/reiniciar (o caminho é o Fechar)", () => {
    expect(nodeControls(termKind, live, "t", true)).toEqual({
      stop: false,
      restart: false,
      rerun: false,
    });
  });

  test("a faixa lista o Terminal primeiro e depois o que ele criou, só os da sessão", () => {
    const graph = {
      nodes: [
        newNode("p", "p", { type: "note", markdown: "" }, { x: 0, y: 0 }),
        newNode("c", "c", { type: "browser", url: "" }, { x: 0, y: 0 }),
        newNode("t", "t", termKind, { x: 0, y: 0 }),
      ],
    };
    expect(liveRunNodes(graph, live)).toEqual(["t", "c"]);
  });
});

describe("barra da sessão ao vivo (quadro TerminaisAoVivo)", () => {
  const agentKind = { type: "agent", runner: "claude", role: "", prompt: "", dir: "" } as const;
  const graph = {
    nodes: [
      newNode("api", "shell da API", termKind, { x: 0, y: 0 }),
      newNode("rev", "revisor", agentKind, { x: 0, y: 0 }),
      newNode("front", "shell do front", termKind, { x: 0, y: 0 }),
      newNode("tests", "testes", agentKind, { x: 0, y: 0 }),
    ],
  };
  const created = (id: string, by: string) => ({
    node: graph.nodes.find((n) => n.id === id)!,
    createdBy: by,
    createdAt: 0,
    edges: [],
    kept: false,
  });

  test("V1: cada Terminal e o que ele criou; o salvo fora", () => {
    const live = run(
      {
        api: nodeRun({ status: "running" }),
        rev: nodeRun({ status: "running" }),
        front: nodeRun({ status: "running" }),
      },
      { terminals: ["api", "front"], created: [created("rev", "api")] },
    );
    expect(liveRunNodes(graph, live)).toEqual(["api", "rev", "front"]);
  });

  test("V1: Terminal reaberto não traz o que criou na vida anterior; mantido fica com o ▶", () => {
    const live = run(
      {
        api: nodeRun({ status: "running" }),
        rev: nodeRun({ status: "stopped" }),
        tests: nodeRun({ status: "running" }),
        front: nodeRun({ status: "running" }),
      },
      {
        terminals: ["front", "api"],
        created: [
          { ...created("rev", "api"), orphaned: true },
          { ...created("tests", "api"), kept: true },
        ],
      },
    );
    expect(liveRunNodes(graph, live)).toEqual(["front", "api", "tests"]);
  });

  test("V2: os nós do ▶ depois dos Terminais, na ordem do grafo", () => {
    const live = run(
      {
        tests: nodeRun({ status: "running" }),
        api: nodeRun({ status: "running" }),
        rev: nodeRun({ status: "running" }),
        front: nodeRun({ status: "running" }),
      },
      { terminals: ["api", "front"], created: [created("rev", "api")] },
    );
    expect(liveRunNodes(graph, live)).toEqual(["api", "rev", "front", "tests"]);
  });

  test("V4: o Terminal fechado sai da lista, com o que ele criou", () => {
    const live = run(
      {
        api: nodeRun({ status: "done" }),
        rev: nodeRun({ status: "stopped" }),
        front: nodeRun({ status: "running" }),
        tests: nodeRun({ status: "running" }),
      },
      { terminals: ["front"], created: [created("rev", "api")] },
    );
    expect(liveRunNodes(graph, live)).toEqual(["front", "tests"]);
  });
});

describe("Terminal fechado na sessão ao vivo (V4)", () => {
  test("fechado com a sessão seguindo: sim; aberto, salvo ou sessão fechada: não", () => {
    const live = run(
      { api: nodeRun({ status: "done" }), front: nodeRun({ status: "running" }) },
      { terminals: ["front"] },
    );
    expect(terminalClosedInLive([live], "api")).toBe(true);
    expect(terminalClosedInLive([live], "front")).toBe(false);
    expect(terminalClosedInLive([live], "nunca-aberto")).toBe(false);
    expect(terminalClosedInLive([], "api")).toBe(false);
    const ended = run({ api: nodeRun({ status: "done" }) }, { terminals: ["api"], status: "done" });
    expect(terminalClosedInLive([ended], "api")).toBe(false);
  });
});

describe("terminalTitle", () => {
  test("pelo nome da pasta", () => {
    expect(terminalTitle("/srv/api")).toBe("Terminal · api");
    expect(terminalTitle("/srv/api/")).toBe("Terminal · api");
    expect(terminalTitle("C:\\work\\web")).toBe("Terminal · web");
  });
  test("sem pasta, só Terminal", () => {
    expect(terminalTitle("")).toBe("Terminal");
  });
});

describe("Terminal aberto com outro run à vista", () => {
  const held = run({ t: nodeRun({ status: "running", sessionId: "shell-1" }) }, { id: "live", terminals: ["t"] });
  // Testar uma integração abre run novo e ele vai para a vista.
  const tested = run(
    { i: nodeRun({ status: "running", sessionId: "s-i" }) },
    { id: "test", terminals: [] },
  );
  const runs = [tested, held];

  test("a sessão ao vivo vem do run que segura o Terminal, não do à vista", () => {
    expect(terminalRun(runs, "t")?.id).toBe("live");
    expect(shownSession(termKind, tested, runs, "t", true)).toBe("shell-1");
    // Mesmo com o run à vista sendo o velho (live = false).
    expect(shownSession(termKind, tested, runs, "t", false)).toBe("shell-1");
  });

  test("sem sessão ao vivo que o segure, fechado", () => {
    const closed = { ...held, status: "done" as const };
    expect(terminalRun([tested, closed], "t")).toBeNull();
    expect(shownSession(termKind, held, [tested, closed], "t", true)).toBeNull();
    expect(terminalRun(runs, "i")).toBeNull();
  });

  test("os outros nós seguem o run à vista", () => {
    const proc = { type: "process", command: "ls", output: "log", file: null, dir: "" } as const;
    expect(shownSession(proc, tested, runs, "i", true)).toBe("s-i");
    expect(shownSession(proc, held, runs, "i", true)).toBeNull();
  });
});

describe("Terminal como orquestrador", () => {
  test("agente e Terminal criam; os outros não", () => {
    expect(isOrchestrator(termKind)).toBe(true);
    expect(isOrchestrator({ type: "agent" })).toBe(true);
    expect(isOrchestrator({ type: "process" })).toBe(false);
    expect(isOrchestrator(undefined)).toBe(false);
  });

  test("o criado pelo claude digitado no Terminal ganha a tracejada saindo do Terminal", () => {
    const term = newNode("t", "Terminal · api", termKind, { x: 0, y: 0 });
    const child = newNode("n1", "web", { type: "browser", url: "" }, { x: 0, y: 0 });
    const r = run({}, {
      terminals: ["t"],
      created: [{ node: child, createdBy: "t", createdAt: 1, edges: [], kept: false }],
    });
    expect(createdFlow(r, [term]).byEdges.map((e) => [e.source, e.target, e.sourceHandle])).toEqual([
      ["t", "n1", "orchestrator"],
    ]);
  });
});

describe("importação com Terminal", () => {
  test("o Terminal entra na prévia com a pasta dele", () => {
    const node = newNode("t", "Terminal · api", termKind, { x: 0, y: 0 });
    const graph: Graph = { id: "g", name: "g", dir: "/tmp", variables: {}, edges: [], nodes: [node] };
    expect(importItems({ graph, integrations: [] })).toEqual([{ type: "terminal", node, dir: "/srv/api" }]);
  });
});

describe("hostedAgentOf", () => {
  const live = (patch: Partial<NodeRun>) =>
    run({ t: nodeRun({ status: "running", sessionId: "shell-1", ...patch }) }, { id: "live", terminals: ["t"] });

  test("o agente com as ferramentas do Orbit, do run que segura o Terminal", () => {
    expect(hostedAgentOf([live({ hostedAgent: "claude" })], "t")).toBe("claude");
    expect(hostedAgentOf([live({ hostedAgent: "codex" })], "t")).toBe("codex");
  });

  test("sem agente, sem o campo, ou Terminal fechado: null", () => {
    expect(hostedAgentOf([live({ hostedAgent: null })], "t")).toBeNull();
    expect(hostedAgentOf([live({})], "t")).toBeNull();
    const closed = { ...live({ hostedAgent: "claude" }), status: "done" as const };
    expect(hostedAgentOf([closed], "t")).toBeNull();
    expect(hostedAgentOf([live({ hostedAgent: "claude" })], "outro")).toBeNull();
  });
});

describe("ligações do nó Terminal (espelha o core)", () => {
  test("produz plano, controla e memória (A3); aceita só conversa (A3)", () => {
    expect(produces(termKind, new Map())).toEqual(["plan", "control", "memory"]);
    expect(accepts(termKind, new Map())).toEqual(["talk"]);
  });
});
