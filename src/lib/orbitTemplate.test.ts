import { describe, expect, test } from "bun:test";

import type { NodeKind, OrbitEdge, OrbitNode } from "./orbit";
import {
  applyMark,
  baseName,
  centeredAt,
  dirOutsideNode,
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
  const before = shot("x");
  const after = shot("x", "a1", "a2");
  const mark = applyMark(
    ["a1", "a2"],
    { created: ["MODELO"], secretEmpty: ["GITHUB_TOKEN"], existing: ["API_URL"] },
    { variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" } },
  );
  const applied = {
    variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" },
    secrets: ["GITHUB_TOKEN"],
  };

  test("desfazer tira a comum intocada; a que já existia e a secreta ficam", () => {
    const step = varsOnStep([mark], after, before, applied);
    expect(step?.vars).toEqual({
      variables: { API_URL: "meu", GITHUB_TOKEN: "" },
      secrets: ["GITHUB_TOKEN"],
    });
    expect(step?.keptSecrets).toEqual(["GITHUB_TOKEN"]);
    expect(step?.marks[0].live).toBe(false);
  });

  test("secreta preenchida no Keychain e ⌘Z: ela fica", () => {
    // A tela não vê o Keychain: a secreta do molde nunca sai no desfazer.
    const step = varsOnStep([mark], after, before, applied);
    expect(step?.vars.variables).toHaveProperty("GITHUB_TOKEN");
    expect(step?.vars.secrets).toContain("GITHUB_TOKEN");
  });

  test("variável comum editada e ⌘Z: fica com a edição", () => {
    const edited = { ...applied, variables: { ...applied.variables, MODELO: "opus" } };
    expect(varsOnStep([mark], after, before, edited)?.vars.variables.MODELO).toBe("opus");
  });

  test("comum virada secreta pelo dono não sai", () => {
    const secret = { ...applied, secrets: ["GITHUB_TOKEN", "MODELO"] };
    expect(varsOnStep([mark], after, before, secret)?.vars.variables).toHaveProperty("MODELO");
  });

  test("refazer põe de volta a que falta, sem pisar na que existe", () => {
    const undone = varsOnStep([mark], after, before, applied)!;
    const redo = varsOnStep(undone.marks, before, after, {
      variables: { API_URL: "outro" },
      secrets: [],
    });
    expect(redo?.vars).toEqual({ variables: { API_URL: "outro", MODELO: "sonnet" }, secrets: [] });
    expect(redo?.marks[0].live).toBe(true);
  });

  test("⌘Z, o dono cria a variável, ⇧⌘Z e ⌘Z de novo: a do dono fica", () => {
    const undone = varsOnStep([mark], after, before, applied)!;
    // O dono cria MODELO (com outro valor) e a secreta com valor.
    const mine = {
      variables: { ...undone.vars.variables, MODELO: "opus", GITHUB_TOKEN: "" },
      secrets: ["GITHUB_TOKEN"],
    };
    const redone = varsOnStep(undone.marks, before, after, mine)!;
    expect(redone.vars).toEqual(mine);
    const again = varsOnStep(redone.marks, after, before, redone.vars)!;
    expect(again.vars.variables).toEqual({ API_URL: "meu", MODELO: "opus", GITHUB_TOKEN: "" });
    expect(again.vars.secrets).toEqual(["GITHUB_TOKEN"]);
  });

  test("outro passo da pilha não mexe nas variáveis", () => {
    expect(varsOnStep([mark], after, shot("x", "a1", "a2", "y"), applied)).toBeNull();
    expect(varsOnStep([], after, before, applied)).toBeNull();
    // Refazer de um aplicar que vale não conta (o ⌫ de todos os nós desfeito).
    expect(varsOnStep([mark], before, after, applied)).toBeNull();
  });

  test("o mesmo molde aplicado duas vezes: cada ⌘Z acha o seu aplicar", () => {
    // O segundo aplicar achou as variáveis já criadas: não cria nenhuma.
    const second = applyMark(
      ["b1", "b2"],
      { created: [], secretEmpty: [], existing: ["MODELO", "GITHUB_TOKEN"] },
      { variables: applied.variables },
    );
    const twice = shot("x", "a1", "a2", "b1", "b2");
    const first = varsOnStep([mark, second], twice, after, applied)!;
    expect(first.vars).toEqual(applied);
    expect(first.marks.map((m) => m.live)).toEqual([true, false]);
    const both = varsOnStep(first.marks, after, before, first.vars)!;
    expect(both.vars.variables).not.toHaveProperty("MODELO");
    expect(both.marks.map((m) => m.live)).toEqual([false, false]);
  });

  test("retratos reescritos pelo run ao vivo ainda acham o aplicar", () => {
    // `plansInHistory`/`keepInHistory` mudam o texto e somam nós a todo retrato.
    const rewritten = (...ids: string[]) =>
      JSON.stringify({
        nodes: [...ids, "plano"].map((id) => ({ id, title: id, kind: { markdown: "- [x] feito" } })),
        edges: [],
      });
    const step = varsOnStep([mark], rewritten("x", "a1", "a2"), rewritten("x"), applied);
    expect(step?.vars.variables).not.toHaveProperty("MODELO");
  });
});
