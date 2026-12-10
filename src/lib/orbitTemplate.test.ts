import { describe, expect, test } from "bun:test";

import {
  EMPTY_HISTORY,
  HISTORY_LIMIT,
  plansInHistory,
  record,
  redo as redoShot,
  undo as undoShot,
} from "./graphHistory";
import type { NodeKind, OrbitEdge, OrbitNode } from "./orbit";
import {
  applyMark,
  baseName,
  centeredAt,
  dirOutsideNode,
  mergeApplied,
  previewLayout,
  selectionOf,
  templateBounds,
  templateDirs,
  templateServices,
  templateVariables,
  varsOnStep,
  type Template,
} from "./orbitTemplate";

// Fixtures sintéticas (quadro MoldesOrbit): nada aqui veio de sessão real.
const node = (
  id: string,
  title: string,
  kind: NodeKind,
  x: number,
  y: number,
  w = 100,
  h = 50,
): OrbitNode => ({ id, title, kind, position: { x, y }, size: { w, h } });
const agent = (dir: string): NodeKind => ({ type: "agent", runner: "claude", role: "", prompt: "", dir });
const edge = (id: string, from: string, to: string): OrbitEdge => ({ id, from, to, kind: "diff" });

const revisor = node("a", "revisor", agent(""), 0, 0);
const plano = node("n", "plano.md", { type: "note", markdown: "## Plano" }, 300, 0);
const testes = node("b", "testes", agent("crates/core"), 0, 150);
const api = node(
  "s",
  "api",
  { type: "service", source: { type: "container", containerId: "", name: "api-1" } },
  300,
  160,
);
const shell = node("t", "shell da API", { type: "terminal", dir: "/srv/meu-projeto" }, 0, 400);

const template: Template = {
  id: "t-1",
  name: "revisão-noturna",
  nodes: [revisor, plano, testes, api],
  edges: [edge("e1", "a", "n"), edge("e2", "a", "b")],
  variables: { MODELO: "sonnet", GITHUB_TOKEN: "", API_URL: "http://localhost:3000" },
  secrets: ["GITHUB_TOKEN"],
};

describe("onde o molde entra", () => {
  test("o retângulo dos nós", () => {
    expect(templateBounds(template.nodes)).toEqual({ x: 0, y: 0, w: 400, h: 210 });
    expect(templateBounds([])).toBeNull();
  });

  test("centrado no ponto: arrastar da gaveta e Aplicar no centro", () => {
    expect(centeredAt({ x: 1000, y: 500 }, template.nodes)).toEqual({ x: 800, y: 395 });
    expect(centeredAt({ x: 10.4, y: 20.6 }, [])).toEqual({ x: 10, y: 21 });
  });
});

describe("prévia", () => {
  test("cantos e centros em frações; ligação só com as duas pontas", () => {
    const p = previewLayout(template.nodes, [...template.edges, edge("x", "a", "fora")]);
    expect(p.nodes.map((n) => [n.id, n.x, n.y])).toEqual([
      ["a", 0, 0],
      ["n", 0.75, 0],
      ["b", 0, 150 / 210],
      ["s", 0.75, 160 / 210],
    ]);
    expect(p.edges.map((e) => e.id)).toEqual(["e1", "e2"]);
    expect(p.edges[0].from).toEqual({ x: 50 / 400, y: 25 / 210 });
  });

  test("a seleção diz o que cai: a ligação com a outra ponta fora", () => {
    const edges = [...template.edges, edge("e3", "t", "b")];
    const sel = selectionOf([...template.nodes, shell], edges, new Set(["a", "n", "b", "s"]));
    expect(sel.nodes.map((n) => n.id)).toEqual(["a", "n", "b", "s"]);
    expect(sel.edges.map((e) => e.id)).toEqual(["e1", "e2"]);
    expect(sel.dropped.map((e) => e.id)).toEqual(["e3"]);
  });
});

describe("o que o molde leva (M2)", () => {
  test("variáveis em ordem, a secreta marcada", () => {
    expect(templateVariables(template)).toEqual([
      { name: "API_URL", secret: false },
      { name: "GITHUB_TOKEN", secret: true },
      { name: "MODELO", secret: false },
    ]);
  });

  test("pastas relativas com os nós de cada uma; a do grafo é .", () => {
    expect(templateDirs(template)).toEqual([
      { dir: ".", titles: ["revisor"] },
      { dir: "crates/core", titles: ["testes"] },
    ]);
  });

  test("serviços e o nome da pasta do grafo", () => {
    expect(templateServices(template)).toEqual(["api"]);
    expect(baseName("/srv/meu-projeto/")).toBe("meu-projeto");
  });

  test("a recusa de pasta fora nomeia o nó", () => {
    expect(
      dirOutsideNode(
        'nó "testes": a pasta fica fora da pasta do grafo e o molde não leva caminho absoluto',
      ),
    ).toBe("testes");
    expect(dirOutsideNode("o grafo não tem pasta padrão: escolha uma antes de usar molde")).toBeNull();
  });
});

describe("⌘Z do aplicar tira as variáveis criadas", () => {
  // Retrato da pilha (o formato de `graphShot`): só os ids importam aqui.
  const shot = (...ids: string[]) =>
    JSON.stringify({ nodes: ids.map((id) => ({ id, title: id })), edges: [] });
  const S0 = shot("x");
  const S1 = shot("x", "a1", "a2");
  const mark = applyMark(
    "apply-1",
    { created: ["MODELO"], secretEmpty: ["GITHUB_TOKEN"], existing: ["API_URL"] },
    { variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" } },
  );
  const applied = {
    variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" },
    secrets: ["GITHUB_TOKEN"],
  };
  // O aplicar na pilha, como a tela grava: o retrato de antes com o nome do passo.
  const afterApply = record(EMPTY_HISTORY, S0, "apply-1");

  test("desfazer tira a comum intocada; a que já existia e a secreta ficam", () => {
    const back = undoShot(afterApply, S1)!;
    expect(back.step).toBe("apply-1");
    const step = varsOnStep([mark], back.step, "undo", applied);
    expect(step?.vars).toEqual({
      variables: { API_URL: "meu", GITHUB_TOKEN: "" },
      secrets: ["GITHUB_TOKEN"],
    });
    expect(step?.keptSecrets).toEqual(["GITHUB_TOKEN"]);
  });

  test("secreta preenchida no Keychain e ⌘Z: ela fica", () => {
    // A tela não vê o Keychain: a secreta do molde nunca sai no desfazer.
    const step = varsOnStep([mark], "apply-1", "undo", applied);
    expect(step?.vars.variables).toHaveProperty("GITHUB_TOKEN");
    expect(step?.vars.secrets).toContain("GITHUB_TOKEN");
  });

  test("variável comum editada e ⌘Z: fica com a edição", () => {
    const edited = { ...applied, variables: { ...applied.variables, MODELO: "opus" } };
    expect(varsOnStep([mark], "apply-1", "undo", edited)?.vars.variables.MODELO).toBe("opus");
  });

  test("comum virada secreta pelo dono não sai", () => {
    const secret = { ...applied, secrets: ["GITHUB_TOKEN", "MODELO"] };
    expect(varsOnStep([mark], "apply-1", "undo", secret)?.vars.variables).toHaveProperty("MODELO");
  });

  test("refazer põe de volta a que falta, sem pisar na que existe", () => {
    const redo = varsOnStep([mark], "apply-1", "redo", { variables: { API_URL: "outro" }, secrets: [] });
    expect(redo?.vars).toEqual({ variables: { API_URL: "outro", MODELO: "sonnet" }, secrets: [] });
  });

  test("⌘Z, o dono cria a variável, ⇧⌘Z e ⌘Z de novo: a do dono fica", () => {
    const undone = varsOnStep([mark], "apply-1", "undo", applied)!;
    // O dono cria MODELO (com outro valor) e a secreta com valor.
    const mine = {
      variables: { ...undone.vars.variables, MODELO: "opus", GITHUB_TOKEN: "" },
      secrets: ["GITHUB_TOKEN"],
    };
    const redone = varsOnStep([mark], "apply-1", "redo", mine)!;
    expect(redone.vars).toEqual(mine);
    const again = varsOnStep([mark], "apply-1", "undo", redone.vars)!;
    expect(again.vars.variables).toEqual({ API_URL: "meu", MODELO: "opus", GITHUB_TOKEN: "" });
    expect(again.vars.secrets).toEqual(["GITHUB_TOKEN"]);
  });

  test("passo sem nome ou de outro aplicar não mexe nas variáveis", () => {
    expect(varsOnStep([mark], null, "undo", applied)).toBeNull();
    expect(varsOnStep([mark], "apply-2", "undo", applied)).toBeNull();
    expect(varsOnStep([], "apply-1", "undo", applied)).toBeNull();
  });

  test("⌫ manual dos nós do molde, ⌘Z e ⇧⌘Z: as variáveis ficam", () => {
    const S2 = shot("x"); // o dono apaga a1 e a2 à mão
    const deleted = record(afterApply, S1);
    const back = undoShot(deleted, S2)!; // ⌘Z do ⌫: S2 → S1
    expect(back.step).toBeNull();
    expect(varsOnStep([mark], back.step, "undo", applied)).toBeNull();
    const again = redoShot(back.history, back.shot)!; // ⇧⌘Z do ⌫: S1 → S2
    expect(again.shot).toBe(S2);
    expect(again.step).toBeNull();
    expect(varsOnStep([mark], again.step, "redo", applied)).toBeNull();
  });

  test("aplicar cortado pelo limite da pilha nunca mexe nas variáveis", () => {
    let h = afterApply;
    for (let i = 0; i < HISTORY_LIMIT; i++) h = record(h, shot("x", "a1", "a2", `m${i}`));
    expect(h.past.length).toBe(HISTORY_LIMIT);
    let current = shot("fim");
    const steps: (string | null)[] = [];
    for (let back = undoShot(h, current); back; back = undoShot(h, current)) {
      steps.push(back.step);
      h = back.history;
      current = back.shot;
    }
    expect(steps).toHaveLength(HISTORY_LIMIT);
    expect(steps.every((s) => varsOnStep([mark], s, "undo", applied) === null)).toBe(true);
  });

  test("A, B, desfazer os dois, refazer os dois: cada passo acha o seu aplicar", () => {
    const S2 = shot("x", "a1", "a2", "b1");
    const markB = applyMark("apply-2", { created: ["ALVO"], secretEmpty: [], existing: [] }, {
      variables: { ALVO: "v" },
    });
    const h = record(afterApply, S1, "apply-2");
    const undoB = undoShot(h, S2)!;
    const undoA = undoShot(undoB.history, undoB.shot)!;
    expect([undoB.step, undoA.step]).toEqual(["apply-2", "apply-1"]);
    const redoA = redoShot(undoA.history, undoA.shot)!;
    const redoB = redoShot(redoA.history, redoA.shot)!;
    expect([redoA.step, redoB.step]).toEqual(["apply-1", "apply-2"]);
    expect(varsOnStep([mark, markB], undoB.step, "undo", { variables: { ALVO: "v" }, secrets: [] })?.vars)
      .toEqual({ variables: {}, secrets: [] });
  });

  test("aplicar, mover, ⌘Z, ⌘Z: só o segundo ⌘Z é o do aplicar", () => {
    const moved = shot("x", "a1", "a2", "movido");
    const h = record(afterApply, S1);
    const first = undoShot(h, moved)!;
    const second = undoShot(first.history, first.shot)!;
    expect(first.step).toBeNull();
    expect(second.step).toBe("apply-1");
  });

  test("o mesmo molde aplicado duas vezes: cada ⌘Z acha o seu aplicar", () => {
    // O segundo aplicar achou as variáveis já criadas: não cria nenhuma.
    const second = applyMark(
      "apply-2",
      { created: [], secretEmpty: [], existing: ["MODELO", "GITHUB_TOKEN"] },
      { variables: applied.variables },
    );
    const h = record(afterApply, S1, "apply-2");
    const undo2 = undoShot(h, shot("x", "a1", "a2", "b1", "b2"))!;
    expect(varsOnStep([mark, second], undo2.step, "undo", applied)?.vars).toEqual(applied);
    const undo1 = undoShot(undo2.history, undo2.shot)!;
    expect(varsOnStep([mark, second], undo1.step, "undo", applied)?.vars.variables).not.toHaveProperty(
      "MODELO",
    );
  });

  test("retratos reescritos pelo run ao vivo guardam o nome do passo", () => {
    // `plansInHistory`/`keepInHistory` mudam o texto e somam nós a todo retrato.
    const plan = JSON.stringify({
      nodes: [{ id: "plano", title: "plano", kind: { type: "note", markdown: "- [x] feito" } }],
      edges: [],
    });
    const h = plansInHistory(afterApply, plan, new Set(["plano"]));
    expect(h.past[0]).not.toBe(S0);
    const back = undoShot(h, S1)!;
    expect(back.step).toBe("apply-1");
  });
});

describe("mergeApplied", () => {
  test("edição durante o aplicar em voo fica; o molde entra por cima", () => {
    const n = (id: string, title: string) => ({ id, title });
    const e = (id: string) => ({ id, source: id[0], target: id.slice(1) });
    const g = (id: string, members: string[]) => ({ id, name: id, members });
    const local = {
      nodes: [n("a", "editado no voo"), n("c", "novo do dono")],
      edges: [e("ac")],
      groups: [g("g1", ["a"])],
    };
    const applied = {
      nodes: [n("a", "antes"), n("b", "antigo"), n("m1", "molde"), n("m2", "molde")],
      edges: [e("ab"), { id: "m", source: "m1", target: "m2" }, { id: "x", source: "a", target: "m1" }],
      groups: [g("gm", ["m1", "m2"])],
    };
    const out = mergeApplied(local, applied, new Set(["m1", "m2"]));
    expect(out.nodes.map((x) => x.title)).toEqual(["editado no voo", "novo do dono", "molde", "molde"]);
    expect(out.edges.map((x) => x.id)).toEqual(["ac", "m"]);
    expect(out.groups.map((x) => x.id)).toEqual(["g1", "gm"]);
  });
});
