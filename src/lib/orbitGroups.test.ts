import { describe, expect, test } from "bun:test";

import { graphShot, restoreShot } from "./graphHistory";
import { fromFlow, newNode, toFlow, type Graph, type NodeKind } from "./orbit";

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
