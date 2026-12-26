import { describe, expect, test } from "bun:test";

import type { SubagentRun } from "./ipc";
import {
  STRIP_GAP,
  STRIP_MORE_WIDTH,
  dockTrail,
  fitDockStrip,
  orderDockFamilies,
  stripChipWidth,
} from "./dockFamilies";

interface Row {
  key: string;
  run: SubagentRun;
  /** A ordem da doca: 0 parado, 5 rodando, 9 concluído. */
  rank: number;
}

const row = (id: string, parent: string | null = null, over: Partial<SubagentRun> = {}, rank?: number): Row => {
  const run: SubagentRun = {
    agent_id: id,
    agent_type: "Explore",
    description: id,
    status: "running",
    started_at_ms: 0,
    ended_at_ms: null,
    summary: null,
    interrupted: false,
    round: 1,
    parent_agent_id: parent,
    ...over,
  };
  return { key: id, run, rank: rank ?? (run.status === "done" ? 9 : 5) };
};
const done = (id: string, parent: string | null = null) => row(id, parent, { status: "done" });
const stuck = (id: string, parent: string | null = null) => row(id, parent, {}, 0);

const order = (rows: Row[]) => orderDockFamilies(rows, (r) => r.rank);
const keys = (families: Row[][]) => families.map((f) => f.map((r) => r.key).join(" "));
const shape = (rows: Row[]) => {
  const { families, nest } = order(rows);
  return families.flat().map((r) => `${nest.get(r.key)!.depth}:${r.key}`);
};

describe("orderDockFamilies", () => {
  test("sem pai, cada um é família de um, na ordem que veio", () => {
    expect(keys(order([row("a"), row("b"), row("c")]).families)).toEqual(["a", "b", "c"]);
  });

  test("a família fica junta, o filho logo depois de quem o abriu", () => {
    // O core manda o mais novo primeiro: o neto antes do avô.
    const rows = [row("seed", "fixt"), row("fixt", "migr"), row("auth"), row("migr")];
    expect(keys(order(rows).families)).toEqual(["auth", "migr fixt seed"]);
    expect(shape(rows)).toEqual(["0:auth", "0:migr", "1:fixt", "2:seed"]);
  });

  test("a exceção de um filho leva o pai e a família para a frente", () => {
    const rows = [row("auth"), row("lint"), stuck("rules", "lint"), row("docs")];
    expect(keys(order(rows).families)).toEqual(["lint rules", "auth", "docs"]);
  });

  test("entre duas famílias com exceção, a pior vem primeiro", () => {
    const rows = [row("a"), row("a1", "a", {}, 2), row("b"), row("b1", "b", {}, 0)];
    expect(keys(order(rows).families)).toEqual(["b b1", "a a1"]);
  });

  test("pai concluído: o filho vira raiz e o pai vai para o fim", () => {
    const rows = [done("migr"), row("fixt", "migr"), row("auth")];
    const { families, nest } = order(rows);
    expect(keys(families)).toEqual(["fixt", "auth", "migr"]);
    expect(nest.get("fixt")!.depth).toBe(0);
    // O cartão do filho ainda diz quem o abriu.
    expect(nest.get("fixt")!.parent?.key).toBe("migr");
    expect(nest.get("migr")!.waitingOn).toBe(0);
  });

  test("filho concluído sai da família e vai para o fim", () => {
    const rows = [row("migr"), done("fixt", "migr"), row("auth")];
    const { families, nest } = order(rows);
    expect(keys(families)).toEqual(["migr", "auth", "fixt"]);
    expect(nest.get("migr")!.waitingOn).toBe(0);
  });

  test("mais de três níveis entra achatado no terceiro", () => {
    const rows = [row("a"), row("b", "a"), row("c", "b"), row("d", "c")];
    expect(shape(rows)).toEqual(["0:a", "1:b", "2:c", "2:d"]);
    expect(order(rows).nest.get("d")!.parent?.key).toBe("c");
  });

  test("o pai espera só os filhos diretos que rodam", () => {
    const rows = [
      row("a"),
      row("b", "a"),
      row("c", "a", { status: "starting" }),
      row("d", "b"),
    ];
    const { nest } = order(rows);
    expect(nest.get("a")!.waitingOn).toBe(1);
    expect(nest.get("b")!.waitingOn).toBe(1);
    expect(nest.get("d")!.waitingOn).toBe(0);
  });

  test("pai fora da rodada ou igual a si mesmo não agrupa", () => {
    const rows = [row("a", "gone"), row("b", "b")];
    const { families, nest } = order(rows);
    expect(keys(families)).toEqual(["a", "b"]);
    expect(nest.get("a")!.parent).toBeNull();
    expect(nest.get("b")!.parent).toBeNull();
  });
});

describe("dockTrail", () => {
  test("aberto pelo agente principal não tem trilha", () => {
    const rows = [row("a")];
    expect(dockTrail(rows[0], order(rows).nest)).toEqual([]);
  });

  test("do mais antigo para o mais novo", () => {
    const rows = [row("a"), row("b", "a"), row("c", "b")];
    expect(dockTrail(rows[2], order(rows).nest).map((r) => r.key)).toEqual(["a", "b"]);
  });

  test("mais de três níveis: só os dois últimos pais", () => {
    const rows = [row("a"), row("b", "a"), row("c", "b"), row("d", "c")];
    expect(dockTrail(rows[3], order(rows).nest).map((r) => r.key)).toEqual(["b", "c"]);
  });

  test("ciclo de pais não trava", () => {
    const rows = [row("a", "b"), row("b", "a")];
    expect(dockTrail(rows[0], order(rows).nest).map((r) => r.key)).toEqual(["b"]);
  });
});

describe("fitDockStrip", () => {
  const W = 100;
  const fam = (...ids: string[]) => ids.map((id) => ({ id, flagged: id.endsWith("!") }));
  type Chip = ReturnType<typeof fam>[number];
  const fit = (families: Chip[][], available: number | null) => {
    const { shown, more, moreFlagged } = fitDockStrip(families, available, () => W, (c) => c.flagged);
    return { shown: shown.map((f) => f.map((c) => c.id).join(" ")), more, moreFlagged };
  };
  /** Largura de `chips` pílulas em `groups` famílias, mais o "+N". */
  const room = (chips: number, groups: number) => chips * W + groups * STRIP_GAP + STRIP_MORE_WIDTH;

  test("sem largura medida, aparecem todos", () => {
    expect(fit([fam("a"), fam("b", "c")], null)).toEqual({ shown: ["a", "b c"], more: 0, moreFlagged: false });
  });

  test("cabendo todos, não há +N nem lugar reservado para ele", () => {
    const families = [fam("a"), fam("b", "c"), fam("d")];
    expect(fit(families, 4 * W + 2 * STRIP_GAP)).toEqual({ shown: ["a", "b c", "d"], more: 0, moreFlagged: false });
  });

  test("o corte cai na fronteira de família, não no meio", () => {
    const families = [fam("a"), fam("b", "c", "d"), fam("e")];
    // Cabem três pílulas: "a" e duas da segunda família. A família fica inteira de fora.
    expect(fit(families, room(3, 2))).toEqual({ shown: ["a"], more: 4, moreFlagged: false });
  });

  test("o corte para na primeira família que não cabe, sem pular para a seguinte", () => {
    const families = [fam("a"), fam("b", "c", "d"), fam("e")];
    expect(fit(families, room(2, 2)).shown).toEqual(["a"]);
  });

  test("família maior que a faixa: corta dentro dela", () => {
    const families = [fam("a", "b", "c", "d"), fam("e")];
    expect(fit(families, room(2, 1))).toEqual({ shown: ["a b"], more: 3, moreFlagged: false });
  });

  test("faixa menor que uma pílula: ao menos um aparece", () => {
    expect(fit([fam("a", "b"), fam("c")], 10)).toEqual({ shown: ["a"], more: 2, moreFlagged: false });
  });

  test("o +N conta os escondidos e avisa de exceção escondida", () => {
    const families = [fam("a"), fam("b"), fam("c", "d!"), fam("e")];
    expect(fit(families, room(2, 2))).toEqual({ shown: ["a", "b"], more: 3, moreFlagged: true });
  });

  test("exceção à vista não acende o +N", () => {
    const families = [fam("a!"), fam("b"), fam("c")];
    expect(fit(families, room(2, 2))).toEqual({ shown: ["a!", "b"], more: 1, moreFlagged: false });
  });

  test("a pílula do filho pede mais largura a cada nível", () => {
    expect(stripChipWidth(1)).toBeGreaterThan(stripChipWidth(0));
    expect(stripChipWidth(2)).toBeGreaterThan(stripChipWidth(1));
  });
});
