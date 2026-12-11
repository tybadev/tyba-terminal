import { describe, expect, test } from "bun:test";

import {
  failuresFrom,
  interruptedKey,
  lastResumed,
  resumeRows,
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

const outcome = (it: Interrupted, resumedRun: string | null, error: string | null): ResumeOutcome => ({
  runId: it.runId,
  nodeId: it.nodeId,
  graphId: it.graphId,
  title: it.title,
  resumedRun,
  error,
});

describe("orbitResume", () => {
  test("a chave junta run e nó", () => {
    expect(interruptedKey(item("g1", "a"))).toBe("r-g1/a");
  });

  test("vai ao último que subiu; sem nenhum, a lugar nenhum", () => {
    const [a, b, c] = [item("g1", "a"), item("g1", "b"), item("g2", "c")];
    const outcomes = [outcome(a, "n1", null), outcome(b, null, "sumiu"), outcome(c, "n2", null)];
    expect(lastResumed(outcomes)).toEqual({ graphId: "g2", runId: "n2", nodeId: "c" });
    expect(lastResumed(outcomes.slice(1, 2))).toBeNull();
  });

  test("cada falha fica na linha do agente, mesmo a que o core já tirou da lista", () => {
    const [a, b, c] = [item("g1", "a"), item("g1", "b"), item("g2", "c")];
    const failures = failuresFrom(
      [outcome(a, null, "terminal aberto"), outcome(b, null, "a pasta sumiu"), outcome(c, "n", null)],
      [a, b, c],
    );
    // `a` falhou e segue na lista; `b` falhou de vez e saiu; `c` subiu e saiu.
    const rows = resumeRows([a], failures);
    expect(rows).toEqual([
      { item: a, error: "terminal aberto", listed: true },
      { item: b, error: "a pasta sumiu", listed: false },
    ]);
  });

  test("sem falha, as linhas são a lista do core", () => {
    const list = [item("g1", "a"), item("g2", "b")];
    expect(resumeRows(list, new Map())).toEqual(list.map((i) => ({ item: i, error: null, listed: true })));
    expect(resumeRows([], new Map())).toEqual([]);
  });
});
