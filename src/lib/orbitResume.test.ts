import { describe, expect, test } from "bun:test";

import {
  groupByGraph,
  interruptedKey,
  lastResumed,
  outcomeErrors,
  type Interrupted,
  type ResumeOutcome,
} from "./orbitResume";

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

  test("o retomar todos mostra cada falha e vai ao último que subiu", () => {
    const outcomes: ResumeOutcome[] = [
      { runId: "r", nodeId: "a", graphId: "g1", title: "A", resumedRun: "n1", error: null },
      { runId: "r", nodeId: "b", graphId: "g1", title: "B", resumedRun: null, error: "sumiu" },
      { runId: "r", nodeId: "c", graphId: "g2", title: "C", resumedRun: "n2", error: null },
    ];
    expect(outcomeErrors(outcomes)).toEqual(["B: sumiu"]);
    expect(lastResumed(outcomes)).toEqual({ graphId: "g2", runId: "n2", nodeId: "c" });
    expect(lastResumed(outcomes.slice(1, 2))).toBeNull();
  });
});
