import { describe, expect, test } from "bun:test";

import { newNode, type NodeRun, type NoteState, type OrbitEdge, type Run } from "./orbit";
import {
  composeState,
  composeTarget,
  eraseChip,
  goesOf,
  insertMention,
  liveMentions,
  liveRunOf,
  mentionItems,
  mentionSpans,
  mentionTone,
  relToGraph,
  segments,
  type Mention,
} from "./orbitCompose";

// Fixtures sintéticas (quadro CompositorOrbit): nomes e pastas de exemplo.
const at = { x: 0, y: 0 };
const agent = (id: string, title = id) =>
  newNode(id, title, { type: "agent", runner: "claude", role: "", prompt: "", dir: "" }, at);
const terminal = (id: string, title = id) => newNode(id, title, { type: "terminal", dir: "" }, at);
const note = (id: string, title = id) =>
  newNode(id, title, { type: "note", markdown: "", locked: false }, at);
const proc = (id: string) =>
  newNode(id, id, { type: "process", command: "x", output: "log", file: null, dir: "" }, at);

const nodeRun = (patch: Partial<NodeRun> = {}): NodeRun => ({
  status: "waiting",
  sessionId: null,
  startedAt: null,
  finishedAt: null,
  exitCode: null,
  outputs: {},
  reason: null,
  ...patch,
});
const run = (id: string, nodes: Record<string, NodeRun>, patch: Partial<Run> = {}): Run => ({
  id,
  graphId: "g",
  startedAt: 0,
  finishedAt: null,
  status: "running",
  nodes,
  ...patch,
});

const plano: Mention = { kind: "note", label: "plano.md", nodeId: "n", path: null };
const health: Mention = {
  kind: "file",
  label: "api/routes/health.ts",
  path: "api/routes/health.ts",
};
const testes: Mention = { kind: "node", label: "testes", nodeId: "t" };

describe("chips no texto", () => {
  test("@ no começo de palavra, o rótulo mais longo vence", () => {
    const ms: Mention[] = [
      { kind: "note", label: "plano", nodeId: "a" },
      { kind: "note", label: "plano.md", nodeId: "b" },
    ];
    const text = "siga @plano.md e x@plano, e @plano";
    const spans = mentionSpans(text, ms);
    expect(spans.map((s) => text.slice(s.start, s.end))).toEqual(["@plano.md", "@plano"]);
    expect(spans[0].index).toBe(1);
  });

  test("rótulo com espaço e acento casa inteiro", () => {
    const ms: Mention[] = [{ kind: "node", label: "shell da API", nodeId: "s" }];
    expect(mentionSpans("olhe @shell da API.", ms)).toEqual([{ start: 5, end: 18, index: 0 }]);
  });

  test("menção que saiu do texto some, sem repetir", () => {
    expect(liveMentions("@testes e @testes", [testes, health, testes])).toEqual([testes]);
  });

  test("segmentos: texto, chip e a consulta do @ em verde", () => {
    const text = "Siga @plano.md e @pla";
    const segs = segments(text, [plano], { start: 17, query: "pla" }, text.length);
    expect(segs).toEqual([
      { kind: "text", text: "Siga " },
      { kind: "chip", text: "@plano.md", mention: plano },
      { kind: "text", text: " e " },
      { kind: "query", text: "@pla" },
    ]);
  });

  test("⌫ logo depois do chip apaga a menção inteira", () => {
    const text = "veja @plano.md agora";
    expect(eraseChip(text, 14, 14, [plano])).toEqual({ text: "veja  agora", caret: 5 });
    // No meio do texto, ou com seleção: ⌫ normal.
    expect(eraseChip(text, 16, 16, [plano])).toBeNull();
    expect(eraseChip(text, 10, 14, [plano])).toBeNull();
  });

  test("inserir troca o @consulta pelo chip e um espaço", () => {
    const d = insertMention("Siga @pla agora", 9, { start: 5, query: "pla" }, plano, []);
    expect(d).toEqual({ text: "Siga @plano.md  agora", caret: 15, mentions: [plano] });
  });
});

describe("menu do @ (C2)", () => {
  const nodes = [
    agent("r", "revisor"),
    agent("p", "planejador"),
    terminal("s", "shell da API"),
    note("n", "plano.md"),
    note("l", "rascunho local"),
    proc("x"),
  ];
  const edges: OrbitEdge[] = [{ id: "e", from: "r", to: "n", kind: "memory" }];
  const notes: NoteState[] = [
    { nodeId: "n", hash: "h", status: "disk", path: ".tyba/notas/plano.md" },
    { nodeId: "l", hash: "h", status: "local" },
  ];
  const items = (query: string, files: string[] = []) =>
    mentionItems({
      nodes,
      edges,
      target: "r",
      notes,
      orphans: [".tyba/notas/decisoes-plataforma.md", ".tyba/notas/plano.md"],
      files,
      query,
      nodeState: () => "salvo",
    });

  test("três grupos em ordem; destino, processo e nota fora de grupo ficam de fora", () => {
    const all = items("");
    expect(all.map((i) => `${i.group}:${i.label}`)).toEqual([
      "nodes:planejador",
      "nodes:shell da API",
      "notes:plano.md",
      "notes:rascunho local",
      "notes:decisoes-plataforma.md",
    ]);
  });

  test("filtra pela consulta e marca o trecho que casa", () => {
    const found = items("pla", ["docs/plano-antigo.md"]);
    expect(found.map((i) => i.label)).toEqual([
      "planejador",
      "plano.md",
      "decisoes-plataforma.md",
      "docs/plano-antigo.md",
    ]);
    expect(found[0].match).toEqual([0, 3]);
    expect(found[2].match).toEqual([9, 12]);
  });

  test("linha da direita: estado do nó, ligação com o destino, sem nó no canvas", () => {
    const all = items("");
    expect(all[0].sub).toEqual({ key: "orbitComposeSubAgent", params: { state: "salvo" } });
    expect(all[1].sub?.key).toBe("orbitComposeSubTerminal");
    expect(all[2].sub).toEqual({
      key: "orbitComposeSubLinked",
      params: { node: "revisor", kind: "memory" },
    });
    expect(all[3].sub).toBeNull();
    expect(all[4].sub).toEqual({ key: "orbitComposeSubOrphan" });
    expect(all[4].mention).toEqual({
      kind: "note",
      label: "decisoes-plataforma.md",
      nodeId: null,
      path: ".tyba/notas/decisoes-plataforma.md",
    });
  });

  test("cor do chip pelo tipo", () => {
    expect(mentionTone(testes, [agent("t")])).toBe("agent");
    expect(mentionTone({ kind: "node", label: "s", nodeId: "s" }, [terminal("s")])).toBe(
      "terminal",
    );
    expect(mentionTone(plano, [])).toBe("note");
    expect(mentionTone(health, [])).toBe("file");
  });
});

describe("o que chega ao agente (C3)", () => {
  test("arquivo e nota no disco vão como caminho; nó como turno ou tela; nota só no TYBA como texto", () => {
    const nodes = [agent("t", "testes"), terminal("s", "shell"), note("n"), note("l")];
    const notes: NoteState[] = [
      { nodeId: "n", hash: "h", status: "sensitive", path: ".tyba/notas/plano.md" },
      { nodeId: "l", hash: "h", status: "local" },
    ];
    const ms: Mention[] = [
      plano,
      health,
      testes,
      { kind: "node", label: "shell", nodeId: "s" },
      { kind: "note", label: "ideia", nodeId: "l" },
      { kind: "note", label: "fora.md", path: ".tyba/notas/fora.md" },
    ];
    const text = "@plano.md @api/routes/health.ts @testes @shell @ideia @fora.md";
    expect(goesOf(text, ms, nodes, notes)).toEqual({
      paths: [".tyba/notas/plano.md", "api/routes/health.ts", ".tyba/notas/fora.md"],
      turns: ["testes"],
      screens: ["shell"],
      texts: ["ideia"],
    });
  });
});

describe("destino", () => {
  test("só um nó selecionado, e Agente", () => {
    const a = { selected: true, data: { node: agent("a") } };
    const t = { selected: true, data: { node: terminal("t") } };
    const off = { selected: false, data: { node: agent("b") } };
    expect(composeTarget([a, off])?.id).toBe("a");
    expect(composeTarget([t, off])).toBeNull();
    expect(composeTarget([a, { ...off, selected: true }])).toBeNull();
    expect(composeTarget([off])).toBeNull();
  });

  test("vivo em qualquer execução do grafo: rodando, ou vivo depois do turno", () => {
    const a = agent("a");
    const old = run(
      "old",
      { a: nodeRun({ status: "done", sessionId: "s1" }) },
      { liveAgents: ["s1"] },
    );
    const gone = run(
      "new",
      { a: nodeRun({ status: "done", sessionId: "s2" }) },
      { liveAgents: [] },
    );
    expect(liveRunOf([gone, old], a)?.id).toBe("old");
    expect(liveRunOf([gone], a)).toBeNull();
    const busy = run("x", { a: nodeRun({ status: "running", sessionId: "s3" }) });
    expect(liveRunOf([busy], a)?.id).toBe("x");
  });

  test("estado: o do canvas, ou salvo sem sessão viva", () => {
    const graph = { nodes: [agent("a")], edges: [] };
    expect(composeState(graph, null, "a")).toEqual({ key: "orbitComposeSaved" });
    const r = run("r", { a: nodeRun({ status: "running", sessionId: "s" }) });
    expect(composeState(graph, r, "a")).toEqual({ key: "orbitStatus_running" });
    const waiting = run("w", {
      a: nodeRun({
        status: "running",
        sessionId: "s",
        waitingYou: { reason: "permission", since: 0, hint: null },
      }),
    });
    expect(composeState(graph, waiting, "a")).toEqual({ key: "orbitWaitingYouStep" });
  });

  test("clipe: caminho relativo à pasta do grafo, ou nada fora dela", () => {
    expect(relToGraph("/srv/api/", "/srv/api/src/x.ts")).toBe("src/x.ts");
    expect(relToGraph("/srv/api", "/srv/api-2/x.ts")).toBeNull();
    expect(relToGraph("", "/x")).toBeNull();
  });
});
