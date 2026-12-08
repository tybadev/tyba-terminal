import { describe, expect, test } from "bun:test";

import { newNode, type NodeRun, type NoteState, type OrbitEdge, type Run } from "./orbit";
import {
  composeState,
  composeTarget,
  composeWaiting,
  draftFits,
  carryClip,
  EMPTY_DRAFT,
  clipNotice,
  type Goes,
  draftOf,
  eraseChip,
  goesEmpty,
  insertMention,
  MAX_DRAFT_CHARS,
  liveMentions,
  liveRunOf,
  mentionItems,
  mentionSpans,
  mentionTone,
  NO_GOES,
  relToGraph,
  segments,
  sendBlocked,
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

  test("inserir com o rótulo de outra menção: a nova fica, nada colapsa no primeiro", () => {
    const outro: Mention = { kind: "node", label: "testes", nodeId: "u" };
    const d = insertMention("@testes e @", 11, { start: 10, query: "" }, outro, [testes]);
    expect(d.mentions).toEqual([outro]);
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

  test("títulos repetidos ganham rótulo único, cada um com o seu nó", () => {
    const dup = mentionItems({
      nodes: [agent("r"), agent("a", "Claude"), agent("b", "Claude"), note("n", "Claude")],
      edges: [],
      target: "r",
      notes: [],
      orphans: [],
      files: ["Claude"],
      query: "",
      nodeState: () => "salvo",
    });
    expect(dup.map((i) => i.mention)).toEqual([
      { kind: "node", label: "Claude", nodeId: "a" },
      { kind: "node", label: "Claude · 2", nodeId: "b" },
      { kind: "note", label: "Claude · 3", nodeId: "n", path: null },
      { kind: "file", label: "Claude · 4", path: "Claude" },
    ]);
    // A consulta não muda o rótulo de ninguém.
    const two = mentionItems({
      nodes: [agent("r"), agent("a", "Claude"), agent("b", "Claude")],
      edges: [],
      target: "r",
      notes: [],
      orphans: [],
      files: [],
      query: "· 2",
      nodeState: () => "salvo",
    });
    expect(two.map((i) => i.label)).toEqual(["Claude · 2"]);
    // No texto, cada chip casa com o seu alvo.
    const ms = dup.slice(0, 2).map((i) => i.mention);
    expect(mentionSpans("@Claude e @Claude · 2", ms).map((s) => s.index)).toEqual([0, 1]);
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

describe("tetos e trava do envio", () => {
  test("o teto do rascunho conta caracteres, como o core", () => {
    expect(draftFits("x".repeat(MAX_DRAFT_CHARS))).toBe(true);
    expect(draftFits("x".repeat(MAX_DRAFT_CHARS + 1))).toBe(false);
    // Emoji é 2 unidades UTF-16 e 1 caractere.
    expect(draftFits("😀".repeat(MAX_DRAFT_CHARS))).toBe(true);
  });

  test("Enter repetido ou envio em curso não mandam de novo", () => {
    expect(sendBlocked({ repeat: false, sending: false })).toBe(false);
    expect(sendBlocked({ repeat: true, sending: false })).toBe(true);
    expect(sendBlocked({ repeat: false, sending: true })).toBe(true);
  });

  test("agente esperando o dono apaga o Enviar", () => {
    const r = run("r", {
      a: nodeRun({ status: "running", waitingYou: { reason: "permission", since: 1 } }),
      q: nodeRun({ status: "running", waitingYou: { reason: "question", since: 1 } }),
      t: nodeRun({ status: "running", waitingYou: { reason: "turnEnd", since: 1 } }),
      b: nodeRun({ status: "running" }),
    });
    expect(composeWaiting(r, "a")).toBe(true);
    expect(composeWaiting(r, "q")).toBe(true);
    // Fim de turno: o envio é o próximo turno.
    expect(composeWaiting(r, "t")).toBe(false);
    expect(composeWaiting(r, "b")).toBe(false);
    expect(composeWaiting(null, "a")).toBe(false);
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

describe("recorte do Design Mode no rascunho (B7)", () => {
  test("o rascunho leva o recorte junto, sempre, e só as menções vivas", () => {
    const ms: Mention[] = [
      { kind: "node", label: "revisor", nodeId: "a" },
      { kind: "file", label: "x.ts", path: "x.ts" },
    ];
    expect(draftOf("veja @revisor", 3, ms, "clip-1")).toEqual({
      text: "veja @revisor",
      caret: 3,
      mentions: [ms[0]],
      clip: "clip-1",
    });
    expect(draftOf("", 0, [], null).clip).toBeNull();
  });

  test("a linha do que chega existe só com o recorte", () => {
    expect(goesEmpty(NO_GOES)).toBe(true);
    expect(goesEmpty({ ...NO_GOES, clip: { path: null, marks: 2, readsImage: false, blocked: null } })).toBe(false);
  });
});

describe("o aviso do recorte só culpa o runner quando é ele (B7)", () => {
  const clip = (o: Partial<NonNullable<Goes["clip"]>>) => ({
    path: null,
    marks: 2,
    readsImage: true,
    blocked: null,
    ...o,
  });

  test("com caminho, nenhum aviso", () => {
    expect(clipNotice([{ name: "front", clip: clip({ path: "@x.png" }) }])).toBeNull();
  });

  test("runner que não lê imagem: diz quem", () => {
    expect(clipNotice([{ name: "codex", clip: clip({ readsImage: false }) }])).toEqual({
      kind: "noImage",
      names: ["codex"],
    });
  });

  test("lê imagem mas o core não tem caminho: o motivo do core, não 'não vê imagem'", () => {
    expect(
      clipNotice([{ name: "front", clip: clip({ blocked: "o grafo não tem pasta: …" }) }]),
    ).toEqual({ kind: "blocked", why: "o grafo não tem pasta: …" });
  });

  test("grupo: os membros que não leem imagem, pelo nome", () => {
    expect(
      clipNotice([
        { name: "a", clip: clip({ path: "@x.png" }) },
        { name: "b", clip: clip({ readsImage: false }) },
        { name: "c", clip: clip({ readsImage: false }) },
      ]),
    ).toEqual({ kind: "noImage", names: ["b", "c"] });
  });
});

describe("trocar o destino leva o recorte (B7, D1)", () => {
  const m = { kind: "file", label: "a.ts", path: "a.ts", start: 0 } as unknown as Mention;
  const x = { text: "ajuste @a.ts", caret: 12, mentions: [m], clip: "clip-1" };

  test("Y vazio: texto e recorte vão; X fica vazio", () => {
    expect(carryClip(x, EMPTY_DRAFT)).toEqual({
      from: { text: "", caret: 0, mentions: [], clip: null },
      to: { text: "ajuste @a.ts", caret: 12, mentions: [m], clip: "clip-1" },
    });
  });

  test("Y com texto: o texto de X fica em X; só o recorte muda", () => {
    const y = { text: "o de Y", caret: 3, mentions: [], clip: null };
    expect(carryClip(x, y)).toEqual({
      from: { ...x, clip: null },
      to: { ...y, clip: "clip-1" },
    });
  });

  test("X sem recorte: nada muda", () => {
    expect(carryClip({ ...x, clip: null }, EMPTY_DRAFT)).toBeNull();
  });

  test("grupo: a mesma regra no rascunho do grupo (Y só de espaços conta como vazio)", () => {
    const group = { text: "   ", caret: 0, mentions: [], clip: null };
    expect(carryClip(x, group)?.to).toEqual({ ...x });
    expect(carryClip(x, group)?.from.clip).toBeNull();
    // Nunca o mesmo recorte nos dois lados.
    const both = carryClip(x, { text: "texto do grupo", caret: 0, mentions: [] })!;
    expect(both.from.clip).toBeNull();
    expect(both.to.clip).toBe("clip-1");
  });
});
