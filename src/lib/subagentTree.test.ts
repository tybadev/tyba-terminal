import { describe, expect, test } from "bun:test";

import type { SubagentRun } from "./ipc";
import { buildSubagentTree } from "./subagentTree";

const run = (id: string | null, over: Partial<SubagentRun> = {}): SubagentRun => ({
  agent_id: id,
  agent_type: "Explore",
  description: "map the auth module",
  status: "running",
  started_at_ms: 0,
  ended_at_ms: null,
  summary: null,
  interrupted: false,
  round: 1,
  ...over,
});

const shape = (subagents: SubagentRun[], max?: number) =>
  buildSubagentTree(subagents, max).rows.map((r) => `${r.depth}:${r.key}:${r.light}`);

describe("buildSubagentTree", () => {
  test("sem pai, a ordem do core se mantém e ninguém recua", () => {
    expect(shape([run("a"), run("b"), run("c")])).toEqual([
      "0:a:running",
      "0:b:running",
      "0:c:running",
    ]);
  });

  test("o filho fica logo abaixo de quem o abriu, mesmo vindo antes na lista", () => {
    // O core manda o mais novo primeiro: o neto chega antes do pai.
    const tree = shape([
      run("grandchild", { parent_agent_id: "child" }),
      run("other"),
      run("child", { parent_agent_id: "root" }),
      run("root"),
    ]);
    expect(tree).toEqual([
      "0:other:running",
      "0:root:waiting",
      "1:child:waiting",
      "2:grandchild:running",
    ]);
  });

  test("mais fundo que dois níveis entra achatado no segundo", () => {
    const tree = shape(
      [
        run("a"),
        run("b", { parent_agent_id: "a" }),
        run("c", { parent_agent_id: "b" }),
        run("d", { parent_agent_id: "c" }),
        run("e", { parent_agent_id: "d" }),
      ],
      10,
    );
    expect(tree.map((line) => line.split(":")[0])).toEqual(["0", "1", "2", "2", "2"]);
    expect(tree.map((line) => line.split(":")[1])).toEqual(["a", "b", "c", "d", "e"]);
  });

  test("quatro linhas e o resto contado no +N", () => {
    const six = ["a", "b", "c", "d", "e", "f"].map((id) => run(id));
    const tree = buildSubagentTree(six);
    expect(tree.rows.map((r) => r.key)).toEqual(["a", "b", "c", "d"]);
    expect(tree.more).toBe(2);
    expect(buildSubagentTree(six.slice(0, 4)).more).toBe(0);
  });

  test("o limite conta linhas da árvore, não só raízes", () => {
    const tree = buildSubagentTree([
      run("a"),
      run("a1", { parent_agent_id: "a" }),
      run("a2", { parent_agent_id: "a" }),
      run("b"),
      run("c"),
    ]);
    expect(tree.rows.map((r) => r.key)).toEqual(["a", "a1", "a2", "b"]);
    expect(tree.more).toBe(1);
  });

  test("concluído some; o filho dele vira raiz", () => {
    const tree = shape([
      run("child", { parent_agent_id: "parent" }),
      run("parent", { status: "done", ended_at_ms: 10 }),
    ]);
    expect(tree).toEqual(["0:child:running"]);
  });

  test("pai que não está na lista: o filho vira raiz", () => {
    expect(shape([run("child", { parent_agent_id: "gone" })])).toEqual(["0:child:running"]);
  });

  test("ciclo de pais não trava e não some com ninguém", () => {
    const tree = shape([
      run("a", { parent_agent_id: "b" }),
      run("b", { parent_agent_id: "a" }),
      run("self", { parent_agent_id: "self" }),
    ]);
    expect(tree.map((line) => line.split(":")[1]).sort()).toEqual(["a", "b", "self"]);
    expect(tree).toContain("0:self:running");
  });

  test("parado fica na lista, âmbar; o da rodada anterior não", () => {
    const tree = shape([
      run("now", { round: 2 }),
      run("stuck", { round: 2, status: "done", blocked: true, ended_at_ms: 10 }),
      run("old", { round: 1, status: "done", blocked: true, ended_at_ms: 5 }),
    ]);
    expect(tree).toEqual(["0:now:running", "0:stuck:blocked"]);
  });

  test("pai só apaga enquanto um filho roda", () => {
    expect(
      shape([run("p"), run("kid", { parent_agent_id: "p", status: "starting" })]),
    ).toEqual(["0:p:running", "1:kid:waiting"]);
    expect(
      shape([
        run("p"),
        run("kid", { parent_agent_id: "p", status: "done", blocked: true, ended_at_ms: 3 }),
      ]),
    ).toEqual(["0:p:running", "1:kid:blocked"]);
  });

  test("pedido de spawn ainda sem id ganha chave própria", () => {
    const tree = buildSubagentTree([
      run(null, { status: "starting" }),
      run(null, { status: "starting" }),
    ]);
    expect(new Set(tree.rows.map((r) => r.key)).size).toBe(2);
    expect(tree.rows.every((r) => r.light === "waiting")).toBe(true);
  });
});
