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
  const mark = applyMark(
    "antes",
    "depois",
    { created: ["MODELO"], secretEmpty: ["GITHUB_TOKEN"], existing: ["API_URL"] },
    { variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" } },
  );
  const after = {
    variables: { API_URL: "meu", MODELO: "sonnet", GITHUB_TOKEN: "" },
    secrets: ["GITHUB_TOKEN"],
  };

  test("desfazer tira as criadas; a que já existia fica", () => {
    expect(varsOnStep(mark, "depois", "antes", after)).toEqual({
      variables: { API_URL: "meu" },
      secrets: [],
    });
  });

  test("refazer põe de volta, sem pisar na que o dono criou no meio", () => {
    expect(
      varsOnStep(mark, "antes", "depois", { variables: { API_URL: "meu", MODELO: "opus" }, secrets: [] }),
    ).toEqual({
      variables: { API_URL: "meu", MODELO: "opus", GITHUB_TOKEN: "" },
      secrets: ["GITHUB_TOKEN"],
    });
  });

  test("outro passo da pilha não mexe nas variáveis", () => {
    expect(varsOnStep(mark, "depois", "outro", after)).toBeNull();
    expect(varsOnStep(null, "depois", "antes", after)).toBeNull();
  });
});
