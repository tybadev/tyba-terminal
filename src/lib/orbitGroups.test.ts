import { describe, expect, test } from "bun:test";

import {
  EMPTY_HISTORY,
  graphShot,
  keepInHistory,
  plansInHistory,
  record,
  redo,
  restoreShot,
  undo,
} from "./graphHistory";
import {
  fromFlow,
  newNode,
  nodeStatusLabel,
  toFlow,
  type Graph,
  type NodeKind,
  type NodeRun,
  type OrbitGroup,
  type Run,
} from "./orbit";
import {
  besideGroup,
  dropTargetAt,
  failedMembers,
  groupAnchor,
  groupArrival,
  groupConnection,
  groupEdgeChoices,
  groupLinks,
  groupReach,
  groupSelection,
  groupsConsistent,
  memberState,
  moveMembers,
  nextWaitingTarget,
  selectionFor,
  shownEdgeEnds,
  stackAt,
  ungroupLayout,
  worstState,
  type MemberState,
} from "./orbitGroups";

// Fixtures sintéticas: nada aqui veio de sessão real.
const agent: NodeKind = { type: "agent", runner: "claude", role: "", prompt: "revise", dir: "" };

const grouped = (): Graph => ({
  id: "g",
  name: "g",
  dir: "/tmp/repo",
  variables: {},
  nodes: [
    newNode("a", "Claude", agent, { x: 0, y: 0 }),
    newNode("b", "Claude", agent, { x: 0, y: 200 }),
    newNode("s", "sintetizador", agent, { x: 600, y: 0 }),
  ],
  edges: [{ id: "out", from: "grp", to: "s", kind: "context" }],
  groups: [{ id: "grp", name: "Revisão em banda", members: ["a", "b"] }],
});

describe("grupos passam pela tela sem mudar (B3)", () => {
  test("fromFlow devolve os grupos e a ligação do grupo", () => {
    const graph = grouped();
    const flow = toFlow(graph);
    expect(fromFlow(graph, flow.nodes, flow.edges)).toEqual(graph);
  });

  test("⌘Z: o retrato guarda a ligação do grupo e o meta segura os grupos", () => {
    const graph = grouped();
    const flow = toFlow(graph);
    const back = restoreShot(graphShot(flow.nodes, flow.edges));
    expect(fromFlow(graph, back.nodes, back.edges)).toEqual(graph);
  });
});

/** Retrato do grafo como a tela o tira (nós, ligações e grupos). */
const shotOf = (g: Graph) => {
  const flow = toFlow(g);
  return graphShot(flow.nodes, flow.edges, g.groups);
};

/** O grafo que a tela leva ao core depois de pôr o retrato de volta. */
const back = (base: Graph, shot: string): Graph => {
  const r = restoreShot(shot);
  return fromFlow({ ...base, groups: r.groups }, r.nodes, r.edges);
};

const plain = (): Graph => ({
  ...grouped(),
  groups: [],
  edges: [{ id: "e1", from: "a", to: "s", kind: "context" }],
});

describe("⌘Z com grupos (contrato do gate do core B3)", () => {
  test("criar e ⌘Z: o grupo sai junto, os nós voltam ao lugar; ⇧⌘Z traz de volta", () => {
    const before = plain();
    // O core criou o grupo; a tela empilhou os membros no canto do primeiro.
    const created: Graph = {
      ...before,
      nodes: before.nodes.map((n) => (n.id === "b" ? { ...n, position: { x: 0, y: 0 } } : n)),
      groups: [{ id: "grp", name: "Grupo", members: ["a", "b"] }],
    };
    const h = record(EMPTY_HISTORY, shotOf(before));
    const u = undo(h, shotOf(created))!;
    const undone = back(before, u.shot);
    expect(undone.groups).toEqual([]);
    expect(undone.nodes.find((n) => n.id === "b")?.position).toEqual({ x: 0, y: 200 });
    expect(groupsConsistent(undone)).toBe(true);
    const r = redo(u.history, u.shot)!;
    expect(back(before, r.shot).groups).toEqual(created.groups!);
  });

  test("desagrupar e ⌘Z/⇧⌘Z: a ligação do grupo nunca volta sem o grupo", () => {
    const g = grouped();
    const ungrouped: Graph = {
      ...g,
      groups: [],
      edges: [
        { id: "out~a", from: "a", to: "s", kind: "context" },
        { id: "out~b", from: "b", to: "s", kind: "context" },
      ],
    };
    const h = record(EMPTY_HISTORY, shotOf(g));
    const u = undo(h, shotOf(ungrouped))!;
    const undone = back(ungrouped, u.shot);
    expect(undone).toEqual(g);
    expect(groupsConsistent(undone)).toBe(true);
    const r = redo(u.history, u.shot)!;
    const redone = back(g, r.shot);
    expect(redone.groups).toEqual([]);
    expect(redone.edges.map((e) => e.id)).toEqual(["out~a", "out~b"]);
    expect(groupsConsistent(redone)).toBe(true);
  });

  test("molde com grupo e ⌘Z: o passo nomeado tira nós, grupo e ligação do grupo", () => {
    const before = plain();
    const applied: Graph = {
      ...before,
      nodes: [
        ...before.nodes,
        newNode("t1", "Claude", agent, { x: 900, y: 0 }),
        newNode("t2", "Codex", { ...agent, runner: "codex" }, { x: 900, y: 0 }),
      ],
      edges: [...before.edges, { id: "te", from: "tg", to: "s", kind: "context" }],
      groups: [{ id: "tg", name: "Revisão", members: ["t1", "t2"] }],
    };
    const h = record(EMPTY_HISTORY, shotOf(before), "apply-1");
    const u = undo(h, shotOf(applied))!;
    expect(u.step).toBe("apply-1");
    const undone = back(applied, u.shot);
    expect(undone).toEqual(before);
    expect(groupsConsistent(undone)).toBe(true);
    const r = redo(u.history, u.shot)!;
    expect(r.step).toBe("apply-1");
    expect(back(before, r.shot)).toEqual(applied);
  });

  test("tirar um membro e ⌘Z: ele volta ao grupo", () => {
    const base = grouped();
    const g: Graph = {
      ...base,
      nodes: [...base.nodes, newNode("c", "Claude", agent, { x: 0, y: 0 })],
      groups: [{ id: "grp", name: "Revisão em banda", members: ["a", "b", "c"] }],
    };
    const removed: Graph = {
      ...g,
      nodes: g.nodes.map((n) => (n.id === "c" ? { ...n, position: { x: 600, y: 400 } } : n)),
      groups: [{ id: "grp", name: "Revisão em banda", members: ["a", "b"] }],
    };
    const h = record(EMPTY_HISTORY, shotOf(g));
    const u = undo(h, shotOf(removed))!;
    expect(back(removed, u.shot)).toEqual(g);
    const r = redo(u.history, u.shot)!;
    expect(back(g, r.shot)).toEqual(removed);
  });

  test("retrato sem grupo é o de antes do B3 (os passos velhos não mudam)", () => {
    const flow = toFlow(plain());
    expect(graphShot(flow.nodes, flow.edges, [])).toBe(graphShot(flow.nodes, flow.edges));
    expect(JSON.parse(graphShot(flow.nodes, flow.edges, []))).not.toHaveProperty("groups");
  });

  test("Manter e plano entram nos retratos sem perder os grupos deles", () => {
    const g = grouped();
    const h = record(EMPTY_HISTORY, shotOf(g));
    const withNote: Graph = {
      ...g,
      nodes: [...g.nodes, newNode("n", "plano", { type: "note", markdown: "x" }, { x: 0, y: 600 })],
    };
    const kept = keepInHistory(h, shotOf(withNote), new Set(["n"]));
    expect(restoreShot(kept.past[0]).groups).toEqual(g.groups!);
    const planned = plansInHistory(h, shotOf(withNote), new Set(["n"]));
    expect(restoreShot(planned.past[0]).groups).toEqual(g.groups!);
  });

  test("a guarda acha ligação de grupo sem grupo e membro que sumiu", () => {
    const g = grouped();
    expect(groupsConsistent(g)).toBe(true);
    expect(groupsConsistent({ ...g, groups: [] })).toBe(false);
    expect(groupsConsistent({ ...g, nodes: g.nodes.filter((n) => n.id !== "b") })).toBe(false);
  });
});

const nodeRun = (over: Partial<NodeRun>): NodeRun => ({
  status: "waiting",
  sessionId: null,
  startedAt: null,
  finishedAt: null,
  exitCode: null,
  outputs: {},
  reason: null,
  ...over,
});

const runOf = (nodes: Record<string, NodeRun>): Run =>
  ({
    id: "r",
    graphId: "g",
    number: 1,
    startedAt: 0,
    finishedAt: null,
    status: "running",
    nodes,
  }) as Run;

describe("o card do grupo (G2)", () => {
  test("estado de cada membro e o chip do mais urgente", () => {
    const run = runOf({
      a: nodeRun({ status: "running", sessionId: "s1" }),
      b: nodeRun({
        status: "running",
        sessionId: "s2",
        waitingYou: { reason: "permission", since: 0 },
      }),
      c: nodeRun({ status: "done" }),
      d: nodeRun({ status: "failed", exitCode: 1 }),
    });
    const states = ["a", "b", "c", "d", "e"].map((id) => memberState(run, id));
    expect(states).toEqual(["run", "wait", "done", "fail", "saved"]);
    expect(worstState(states)).toBe("wait");
    expect(worstState(["done", "fail", "run"])).toBe("fail");
    expect(worstState(["done", "idle"] as MemberState[])).toBe("idle");
    expect(worstState([])).toBe("saved");
    expect(memberState(null, "a")).toBe("saved");
    // Pedido do gate (Permitir/Negar) também é esperando você.
    expect(memberState(run, "a", true)).toBe("wait");
  });

  test("posição: canto dos membros; arrastar move todos; empilhar no canto", () => {
    const g = grouped();
    const flow = toFlow(g).nodes;
    const group = g.groups![0];
    expect(groupAnchor(group, flow)).toEqual({ x: 0, y: 0 });
    const moved = moveMembers(flow, group, { x: 50, y: 30 }, true);
    expect(moved.find((n) => n.id === "a")?.position).toEqual({ x: 50, y: 30 });
    expect(moved.find((n) => n.id === "b")?.position).toEqual({ x: 50, y: 230 });
    expect((moved.find((n) => n.id === "b") as { dragging?: boolean } | undefined)?.dragging).toBe(true);
    expect(moved.find((n) => n.id === "s")?.position).toEqual({ x: 600, y: 0 });
    const stacked = stackAt(flow, ["a", "b"], { x: 10, y: 10 });
    expect(stacked.filter((n) => n.id !== "s").map((n) => n.position)).toEqual([
      { x: 10, y: 10 },
      { x: 10, y: 10 },
    ]);
  });

  test("desagrupar põe os membros em coluna sem cair em cima de ninguém", () => {
    const flow = stackAt(toFlow(grouped()).nodes, ["a", "b"], { x: 0, y: 0 });
    const out = ungroupLayout(flow, ["a", "b"], { x: 0, y: 0 }, []);
    const a = out.find((n) => n.id === "a")!.position;
    const b = out.find((n) => n.id === "b")!.position;
    expect(a).toEqual({ x: 0, y: 0 });
    expect(b.y).toBeGreaterThanOrEqual(a.y + 440);
    const beside = besideGroup(flow, "b", { x: 0, y: 0, w: 520, h: 200 }, []);
    expect(beside.find((n) => n.id === "b")!.position.x).toBeGreaterThan(520);
  });

  test("↻ o que falhou conta só os membros com falha", () => {
    const run = runOf({ a: nodeRun({ status: "failed" }), b: nodeRun({ status: "stopped" }) });
    expect(failedMembers(run, grouped().groups![0])).toEqual(["a"]);
    expect(failedMembers(null, grouped().groups![0])).toEqual([]);
  });

  test("destino pulado por membro do grupo que falhou (G6)", () => {
    const g = grouped();
    g.nodes[0].title = "revisor-a";
    const run = runOf({
      a: nodeRun({ status: "failed" }),
      b: nodeRun({ status: "done" }),
      s: nodeRun({ status: "skipped" }),
    });
    expect(nodeStatusLabel(g, run, "s")).toEqual({
      key: "orbitSkippedGroup",
      params: { name: "revisor-a" },
    });
    // Pulado por outro motivo: o rótulo de sempre.
    const other = runOf({ a: nodeRun({ status: "done" }), s: nodeRun({ status: "skipped" }) });
    expect(nodeStatusLabel(g, other, "s")).toEqual({ key: "orbitStatus_skipped" });
  });

  test("rodapé calmo: a nota que entra chegou aos que começaram (G3)", () => {
    const g = grouped();
    const note = newNode("n", "tarefa.md", { type: "note", markdown: "" }, { x: -400, y: 0 });
    const graph = {
      nodes: [...g.nodes, note],
      edges: [...g.edges, { id: "in", from: "n", to: "grp", kind: "context" as const }],
    };
    const group = g.groups![0];
    const run = runOf({ a: nodeRun({ status: "running" }), b: nodeRun({ status: "done" }) });
    expect(groupArrival(graph, run, group)).toEqual({ name: "tarefa.md", count: 2 });
    expect(groupArrival(graph, null, group)).toBeNull();
    expect(groupArrival(graph, runOf({ a: nodeRun({ status: "waiting" }) }), group)).toBeNull();
    expect(groupArrival({ nodes: graph.nodes, edges: g.edges }, run, group)).toBeNull();
  });

  test("o destino espera todos: 'espera os 2 do grupo · 1 de 2 pronto'", () => {
    const run = runOf({
      a: nodeRun({ status: "done" }),
      b: nodeRun({ status: "running" }),
      s: nodeRun({ status: "waiting" }),
    });
    expect(nodeStatusLabel(grouped(), run, "s")).toEqual({
      key: "orbitWaitingGroup",
      params: { total: 2, count: 1 },
    });
  });
});

describe("criar e ligar (G1, G3)", () => {
  const note: NodeKind = { type: "note", markdown: "" };

  test("a placa: dois ou mais Agentes; outro tipo, teto ou grupo apagam o Agrupar", () => {
    const g = grouped();
    const [a, b] = g.nodes;
    expect(groupSelection([a, b], [])).toEqual({ agents: 2, block: null });
    const n = newNode("n", "nota", note, { x: 0, y: 0 });
    expect(groupSelection([a, b, n], [])).toEqual({ agents: 2, block: "notAgent" });
    const many = Array.from({ length: 9 }, (_, i) => newNode(`x${i}`, "C", agent, { x: 0, y: 0 }));
    expect(groupSelection(many, []).block).toBe("tooMany");
    expect(groupSelection([a, b], g.groups!).block).toBe("inGroup");
  });

  test("soltar em cima: o centro do arrastado dentro do alvo", () => {
    const targets = [{ id: "t", rect: { x: 0, y: 0, w: 300, h: 200 } }];
    expect(dropTargetAt({ x: 40, y: 20, w: 300, h: 200 }, targets)).toBe("t");
    expect(dropTargetAt({ x: 400, y: 20, w: 300, h: 200 }, targets)).toBeNull();
  });

  test("ligar no grupo: contexto entra e sai; sem diff saindo, grupo→grupo, nem com membro", () => {
    const g = grouped();
    const groups = g.groups!;
    const ints = new Map();
    const nodes = [...g.nodes, newNode("n", "tarefa.md", note, { x: -400, y: 0 })];
    const proc = newNode(
      "p",
      "testes",
      { type: "process", command: "bun test", output: "log", file: null, dir: "" },
      { x: 900, y: 0 },
    );
    expect(groupConnection(nodes, [], groups, ints, "n", "grp")).toEqual({ kind: "context" });
    expect(groupConnection(nodes, [], groups, ints, "grp", "s")).toEqual({ kind: "context" });
    // Agente → processo é diff por padrão; do grupo, o diff fica de fora.
    const out = groupConnection([...nodes, proc], [], groups, ints, "grp", "p");
    expect("kind" in out ? out.kind : out.problem).not.toBe("diff");
    expect(groupConnection(nodes, [], groups, ints, "grp", "a")).toEqual({ problem: "groupMember" });
    const two = [...groups, { id: "g2", name: "Outro", members: ["s"] }];
    expect(groupConnection(nodes, [], two, ints, "grp", "g2")).toEqual({ problem: "groupToGroup" });
    expect(groupEdgeChoices(nodes, g.edges, groups, ints, "out")).toContain("context");
    expect(groupEdgeChoices([...nodes, proc], [{ id: "x", from: "grp", to: "p", kind: "log" }], groups, ints, "x")).not.toContain("diff");
  });

  test("contra o grafo desdobrado: ciclo na ida e na volta pela ligação do membro", () => {
    const g = grouped();
    const ints = new Map();
    const x = newNode("x", "x", agent, { x: 900, y: 0 });
    const nodes = [...g.nodes, x];
    const groups = g.groups!;
    // a → x já existe: x → grupo fecharia x → a → x.
    const own = [{ id: "e1", from: "a", to: "x", kind: "context" as const }];
    expect(groupConnection(nodes, own, groups, ints, "x", "grp")).toEqual({ problem: "cycle" });
    // x → a já existe: grupo → x fecharia a → x → a.
    const back = [{ id: "e2", from: "x", to: "a", kind: "context" as const }];
    expect(groupConnection(nodes, back, groups, ints, "grp", "x")).toEqual({ problem: "cycle" });
    // Sem grupo nas pontas, o ciclo que passa pelo grupo também conta.
    const viaGroup = [{ id: "e3", from: "grp", to: "x", kind: "context" as const }];
    expect(groupConnection(nodes, viaGroup, groups, ints, "x", "a")).toEqual({ problem: "cycle" });
    // Conversa repetida com a do membro: a etiqueta não oferece "conversa".
    const talk = [
      { id: "t1", from: "a", to: "x", kind: "talk" as const },
      { id: "t2", from: "x", to: "grp", kind: "memory" as const },
    ];
    expect(groupEdgeChoices(nodes, talk, groups, ints, "t2")).not.toContain("talk");
    expect(groupEdgeChoices(nodes, talk, groups, ints, "t2")).toContain("context");
  });

  test("cada membro com o próprio tipo: OpenCode que não é o primeiro tira o contexto", () => {
    const g = grouped();
    const ints = new Map();
    const oc = newNode("o", "OpenCode", { ...agent, runner: "opencode" } as NodeKind, { x: 0, y: 400 });
    const nodes = [...g.nodes, oc, newNode("n", "tarefa.md", note, { x: -400, y: 0 })];
    const groups: OrbitGroup[] = [{ id: "grp", name: "G", members: ["a", "b", "o"] }];
    // Entrando, o contexto vale para os três (o OpenCode aceita dado).
    const into = groupConnection(nodes, [], groups, ints, "n", "grp");
    expect("kind" in into ? into.kind : into.problem).toBe("context");
    // Do grupo para o sintetizador: o OpenCode só produz diff, que não sai.
    expect(groupConnection(nodes, [], groups, ints, "grp", "s")).toEqual({ problem: "notAccepted" });
    const edge = [{ id: "z", from: "s", to: "grp", kind: "context" as const }];
    expect(groupEdgeChoices(nodes, edge, groups, ints, "z")).not.toContain("talk");
  });

  test("ligação própria do membro sai do card; a de dentro do grupo some", () => {
    const groups: OrbitGroup[] = [{ id: "grp", name: "G", members: ["a", "b"] }];
    const edges = [
      { id: "1", source: "a", target: "s" },
      { id: "2", source: "a", target: "b" },
      { id: "3", source: "grp", target: "s" },
    ];
    expect(shownEdgeEnds(edges, groups)).toEqual([
      { id: "1", source: "grp", target: "s" },
      { id: "3", source: "grp", target: "s" },
    ]);
  });

  test("a gaveta resume o que entra e o que sai", () => {
    const g = grouped();
    const links = groupLinks(
      [...g.edges, { id: "in", from: "n", to: "grp", kind: "context" }],
      [...g.nodes, newNode("n", "tarefa.md", note, { x: 0, y: 0 })],
      g.groups![0],
    );
    expect(links.map((l) => [l.other, l.into])).toEqual([
      ["sintetizador", false],
      ["tarefa.md", true],
    ]);
  });
});

describe("ir a um nó com grupos (gate B3)", () => {
  test("membro: seleciona e enquadra o card, nunca o membro", () => {
    const groups: OrbitGroup[] = [{ id: "grp", name: "G", members: ["a", "b"] }];
    expect(selectionFor("b", groups)).toEqual({ node: null, group: "grp", frame: "grp" });
    expect(selectionFor("s", groups)).toEqual({ node: "s", group: null, frame: "s" });
    expect(selectionFor("a", [])).toEqual({ node: "a", group: null, frame: "a" });
  });
});

describe("⌃⇧A com grupo (gate B3, segurança)", () => {
  test("vai ao card do grupo, nunca ao membro que espera", () => {
    const groups: OrbitGroup[] = [{ id: "grp", name: "G", members: ["a", "b"] }];
    const waits = (id: string) => id === "b";
    // O membro não está na ordem do canvas (é linha do card): o alvo é o card.
    expect(nextWaitingTarget(["n", "grp", "s"], groups, waits, null)).toBe("grp");
    expect(nextWaitingTarget(["n", "grp", "s"], groups, waits, "grp")).toBe("grp");
    // Nó solto que espera segue igual.
    expect(nextWaitingTarget(["n", "grp", "s"], groups, (id) => id === "s", "grp")).toBe("s");
    expect(nextWaitingTarget(["n", "grp"], groups, () => false, null)).toBeNull();
  });
});

describe("compositor para o grupo (G5)", () => {
  test("recebe agora quem tem sessão viva e não espera o dono", () => {
    const [a, b] = grouped().nodes;
    const c = newNode("c", "Claude", agent, { x: 0, y: 0 });
    const run = runOf({
      a: nodeRun({ status: "running", sessionId: "s1" }),
      b: nodeRun({
        status: "running",
        sessionId: "s2",
        waitingYou: { reason: "permission", since: 0 },
      }),
    });
    const reach = groupReach([a, b, c], [run]);
    expect(reach.now.map((n) => n.id)).toEqual(["a"]);
    expect(reach.waiting.map((n) => n.id)).toEqual(["b"]);
    expect(reach.off.map((n) => n.id)).toEqual(["c"]);
  });
});
