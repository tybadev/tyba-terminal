import { describe, expect, test } from "bun:test";

import { groupByGraph, interruptedKey, type Interrupted } from "./orbitResume";

// Fixture sintética.
const item = (graphId: string, nodeId: string): Interrupted => ({
  runId: `r-${graphId}`,
  graphId,
  graphName: `grafo ${graphId}`,
  nodeId,
  title: `agente ${nodeId}`,
  runner: "claude",
  dir: "/tmp/projeto",
  at: 1,
});

describe("orbitResume", () => {
  test("agrupa por grafo na ordem em que aparece", () => {
    const groups = groupByGraph([item("g1", "a"), item("g2", "b"), item("g1", "c")]);
    expect(groups.map((g) => g.graphId)).toEqual(["g1", "g2"]);
    expect(groups[0].graphName).toBe("grafo g1");
    expect(groups[0].items.map((i) => i.nodeId)).toEqual(["a", "c"]);
    expect(groups[1].items.map((i) => i.nodeId)).toEqual(["b"]);
  });

  test("lista vazia não tem grupo", () => {
    expect(groupByGraph([])).toEqual([]);
  });

  test("a chave junta run e nó", () => {
    expect(interruptedKey(item("g1", "a"))).toBe("r-g1/a");
  });
});
