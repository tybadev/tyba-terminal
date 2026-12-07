// Compositor do Orbit (B2, quadro CompositorOrbit): a caixa que flutua sobre
// o canvas e escreve no nó Agente selecionado, com @menção de nó, nota e
// arquivo. O rascunho, a montagem do texto final e o envio são do core
// (`orbit/compose.rs`); aqui fica a conta pura que a tela desenha — onde
// cada chip está no texto, o que o @ lista e o que chega ao agente.

import { invoke } from "@tauri-apps/api/core";

import {
  nodeSession,
  nodeStatusLabel,
  type Graph,
  type Label,
  type NoteState,
  type OrbitEdge,
  type OrbitNode,
  type Run,
} from "./orbit";
import type { AtQuery } from "./richInput";

/** Espelha `compose::Mention`. `label` é o texto do chip, depois do `@`. */
export type Mention =
  | { kind: "node"; label: string; nodeId: string }
  | { kind: "note"; label: string; nodeId?: string | null; path?: string | null }
  | { kind: "file"; label: string; path: string };

export interface Draft {
  text: string;
  mentions: Mention[];
  /** Onde o cursor estava (índice de string do JS). */
  caret: number;
}

export const EMPTY_DRAFT: Draft = { text: "", mentions: [], caret: 0 };

export interface ComposeFiles {
  /** `.md` da pasta das notas sem nó no canvas (relativos à pasta do grafo). */
  orphans: string[];
  /** Arquivos da pasta do grafo, sem a pasta das notas. */
  files: string[];
}

/** ⌘⇧G com o Orbit aberto: o App avisa o compositor (no Terminal é o Rich Input). */
export const ORBIT_COMPOSE_EVENT = "tyba:orbit-compose";

export const getDraft = (graphId: string, nodeId: string) =>
  invoke<Draft>("orbit_draft_get", { graphId, nodeId });

/** Guarda o rascunho no core; volta os nós do grafo que têm rascunho. */
export const setDraft = (graphId: string, nodeId: string, draft: Draft) =>
  invoke<string[]>("orbit_draft_set", { graphId, nodeId, draft });

export const listDrafts = (graphId: string) => invoke<string[]>("orbit_drafts", { graphId });

export const composeFiles = (graphId: string, query: string, limit: number) =>
  invoke<ComposeFiles>("orbit_compose_files", { graphId, query, limit });

/** O core monta o texto com as menções e envia; volta os nós com rascunho. */
export const composeSend = (graphId: string, nodeId: string, draft: Draft) =>
  invoke<string[]>("orbit_compose_send", { graphId, nodeId, draft });

// ------------------------------------------------------------ chips

export interface Span {
  start: number;
  end: number;
  /** Índice da menção em `mentions`. */
  index: number;
}

/**
 * Onde cada menção aparece: `@label` no começo ou depois de espaço (a régua do
 * `@` do Rich Input), a mais longa primeiro quando duas começam no mesmo
 * ponto. A mesma conta de `compose::spans` no core.
 */
export function mentionSpans(text: string, mentions: readonly Mention[]): Span[] {
  const order = mentions
    .map((_, i) => i)
    .filter((i) => mentions[i].label.length > 0)
    .sort((a, b) => mentions[b].label.length - mentions[a].label.length);
  const out: Span[] = [];
  let i = 0;
  while (i < text.length) {
    if (text[i] === "@" && (i === 0 || /\s/.test(text[i - 1]))) {
      const hit = order.find((m) => text.startsWith(mentions[m].label, i + 1));
      if (hit !== undefined) {
        const end = i + 1 + mentions[hit].label.length;
        out.push({ start: i, end, index: hit });
        i = end;
        continue;
      }
    }
    i += 1;
  }
  return out;
}

const sameMention = (a: Mention, b: Mention) => JSON.stringify(a) === JSON.stringify(b);

/** As menções que ainda aparecem no texto, sem repetir. */
export function liveMentions(text: string, mentions: readonly Mention[]): Mention[] {
  const used = [...new Set(mentionSpans(text, mentions).map((s) => s.index))].sort((a, b) => a - b);
  const out: Mention[] = [];
  for (const i of used) if (!out.some((m) => sameMention(m, mentions[i]))) out.push(mentions[i]);
  return out;
}

export type Segment =
  | { kind: "text"; text: string }
  | { kind: "chip"; text: string; mention: Mention }
  /** O `@pla` que o dono digita: o trecho que casa fica verde (C2). */
  | { kind: "query"; text: string };

/** O texto em pedaços, para o espelho que desenha os chips por trás da caixa. */
export function segments(
  text: string,
  mentions: readonly Mention[],
  query: AtQuery | null,
  caret: number,
): Segment[] {
  const marks: { start: number; end: number; seg: (t: string) => Segment }[] = mentionSpans(
    text,
    mentions,
  ).map((s) => ({
    start: s.start,
    end: s.end,
    seg: (t: string) => ({ kind: "chip", text: t, mention: mentions[s.index] }),
  }));
  if (query && !marks.some((m) => query.start >= m.start && query.start < m.end)) {
    marks.push({ start: query.start, end: caret, seg: (t) => ({ kind: "query", text: t }) });
    marks.sort((a, b) => a.start - b.start);
  }
  const out: Segment[] = [];
  let at = 0;
  for (const m of marks) {
    if (m.start > at) out.push({ kind: "text", text: text.slice(at, m.start) });
    out.push(m.seg(text.slice(m.start, m.end)));
    at = m.end;
  }
  if (at < text.length) out.push({ kind: "text", text: text.slice(at) });
  return out;
}

/** ⌫ logo depois do chip apaga a menção inteira (C3). `null`: ⌫ normal. */
export function eraseChip(
  text: string,
  caret: number,
  selectionEnd: number,
  mentions: readonly Mention[],
): { text: string; caret: number } | null {
  if (caret !== selectionEnd) return null;
  const span = mentionSpans(text, mentions).find((s) => s.end === caret);
  if (!span) return null;
  return { text: text.slice(0, span.start) + text.slice(span.end), caret: span.start };
}

/** Insere a menção no lugar do `@consulta` (com um espaço depois, como o Rich Input). */
export function insertMention(
  text: string,
  caret: number,
  at: AtQuery,
  mention: Mention,
  mentions: readonly Mention[],
): Draft {
  const token = `@${mention.label} `;
  const next = text.slice(0, at.start) + token + text.slice(caret);
  return {
    text: next,
    caret: at.start + token.length,
    mentions: liveMentions(next, [...mentions, mention]),
  };
}

// ------------------------------------------------------------ menu do @

export type MentionTone = "agent" | "terminal" | "note" | "file";
export type MentionGroup = "nodes" | "notes" | "files";

export interface MentionItem {
  group: MentionGroup;
  key: string;
  label: string;
  tone: MentionTone;
  mention: Mention;
  /** O trecho do rótulo que casa com a consulta (verde). */
  match: [number, number] | null;
  /** A linha da direita (i18n), quando há. */
  sub: Label | null;
}

const baseName = (path: string) => path.split("/").filter(Boolean).pop() ?? path;

/** O caminho da nota no disco, quando ela tem `.md` (o @ passa o caminho). */
export function notePath(state: NoteState | undefined): string | null {
  if (!state) return null;
  switch (state.status) {
    case "disk":
    case "sensitive":
    case "conflict":
      return state.path;
    default:
      return null;
  }
}

function matchOf(label: string, query: string): [number, number] | null {
  if (!query) return null;
  const at = label.toLowerCase().indexOf(query.toLowerCase());
  return at === -1 ? null : [at, at + query.length];
}

/**
 * O menu do @ (C2), nesta ordem e sempre separados: Nós (os Agentes e
 * Terminais do grafo, menos o destino), Notas (os nós Nota e os `.md` sem nó
 * no canvas) e Arquivos (a busca do core, já filtrada e sem `.tyba/`). Nós e
 * Notas filtram pela consulta aqui; grupo vazio some.
 */
export function mentionItems(input: {
  nodes: readonly OrbitNode[];
  edges: readonly OrbitEdge[];
  target: string;
  notes: readonly NoteState[];
  orphans: readonly string[];
  files: readonly string[];
  query: string;
  /** "agente · rodando": o estado já traduzido de cada nó. */
  nodeState: (node: OrbitNode) => string;
}): MentionItem[] {
  const { nodes, edges, target, notes, orphans, files, query } = input;
  const keep = (label: string) => !query || matchOf(label, query) !== null;
  const targetTitle = nodes.find((n) => n.id === target)?.title ?? target;
  const out: MentionItem[] = [];
  for (const n of nodes) {
    if (n.id === target) continue;
    if (n.kind.type !== "agent" && n.kind.type !== "terminal") continue;
    if (!keep(n.title)) continue;
    const tone: MentionTone = n.kind.type === "agent" ? "agent" : "terminal";
    out.push({
      group: "nodes",
      key: `node:${n.id}`,
      label: n.title,
      tone,
      mention: { kind: "node", label: n.title, nodeId: n.id },
      match: matchOf(n.title, query),
      sub: {
        key: tone === "agent" ? "orbitComposeSubAgent" : "orbitComposeSubTerminal",
        params: { state: input.nodeState(n) },
      },
    });
  }
  const notePaths = new Set<string>();
  for (const n of nodes) {
    if (n.kind.type !== "note") continue;
    const path = notePath(notes.find((s) => s.nodeId === n.id));
    if (path) notePaths.add(path);
    const label = path ? baseName(path) : n.title;
    if (!keep(label)) continue;
    const link = edges.find(
      (e) => (e.from === target && e.to === n.id) || (e.from === n.id && e.to === target),
    );
    out.push({
      group: "notes",
      key: `note:${n.id}`,
      label,
      tone: "note",
      mention: { kind: "note", label, nodeId: n.id, path: null },
      match: matchOf(label, query),
      sub: link
        ? { key: "orbitComposeSubLinked", params: { node: targetTitle, kind: link.kind } }
        : null,
    });
  }
  for (const path of orphans) {
    if (notePaths.has(path)) continue;
    const label = baseName(path);
    if (!keep(label)) continue;
    out.push({
      group: "notes",
      key: `orphan:${path}`,
      label,
      tone: "note",
      mention: { kind: "note", label, nodeId: null, path },
      match: matchOf(label, query),
      sub: { key: "orbitComposeSubOrphan" },
    });
  }
  for (const path of files) {
    out.push({
      group: "files",
      key: `file:${path}`,
      label: path,
      tone: "file",
      mention: { kind: "file", label: path, path },
      match: matchOf(path, query),
      sub: null,
    });
  }
  return out;
}

/** A cor do chip: a do tipo do nó (Agente âmbar, Terminal verde, Nota violeta, Arquivo azul). */
export function mentionTone(mention: Mention, nodes: readonly OrbitNode[]): MentionTone {
  if (mention.kind === "file") return "file";
  if (mention.kind === "note") return "note";
  const node = nodes.find((n) => n.id === mention.nodeId);
  return node?.kind.type === "terminal" ? "terminal" : "agent";
}

// ------------------------------------------------------- o que chega

export interface Goes {
  /** Caminhos `@…` (arquivo e nota no disco), relativos à pasta do grafo. */
  paths: string[];
  /** Agentes cujo último turno vai junto, redigido. */
  turns: string[];
  /** Terminais cujas últimas linhas vão junto, redigidas. */
  screens: string[];
  /** Notas só no TYBA, cujo texto vai junto, redigido. */
  texts: string[];
}

/** A linha "chega ao revisor:" (C3), do que está no texto agora. */
export function goesOf(
  text: string,
  mentions: readonly Mention[],
  nodes: readonly OrbitNode[],
  notes: readonly NoteState[],
): Goes {
  const goes: Goes = { paths: [], turns: [], screens: [], texts: [] };
  const add = (list: string[], v: string) => {
    if (!list.includes(v)) list.push(v);
  };
  for (const m of liveMentions(text, mentions)) {
    if (m.kind === "file") add(goes.paths, m.path);
    else if (m.kind === "note") {
      if (m.path) add(goes.paths, m.path);
      else {
        const path = notePath(notes.find((s) => s.nodeId === m.nodeId));
        if (path) add(goes.paths, path);
        else add(goes.texts, m.label);
      }
    } else {
      const node = nodes.find((n) => n.id === m.nodeId);
      if (node?.kind.type === "terminal") add(goes.screens, m.label);
      else add(goes.turns, m.label);
    }
  }
  return goes;
}

export const goesEmpty = (g: Goes) =>
  g.paths.length + g.turns.length + g.screens.length + g.texts.length === 0;

// ------------------------------------------------------- destino

/**
 * A sessão viva do agente em qualquer execução do grafo (a mesma conta do
 * `Runs::live_session` do core): rodando, ou vivo depois do turno.
 */
export function liveRunOf(runs: readonly Run[], node: OrbitNode): Run | null {
  return runs.find((r) => nodeSession(node.kind, r, node.id, true) !== null) ?? null;
}

/** O nó Agente que o compositor escreve: o único selecionado, se for Agente. */
export function composeTarget(
  nodes: readonly { selected?: boolean; data: { node: OrbitNode } }[],
): OrbitNode | null {
  const selected = nodes.filter((n) => n.selected);
  if (selected.length !== 1) return null;
  const node = selected[0].data.node;
  return node.kind.type === "agent" ? node : null;
}

/** O estado que o compositor mostra do nó: o do canvas, ou "salvo" sem sessão viva (C5). */
export function composeState(
  graph: Pick<Graph, "nodes" | "edges">,
  run: Run | null,
  nodeId: string,
): Label {
  if (!run) return { key: "orbitComposeSaved" };
  if (run.nodes[nodeId]?.waitingYou) return { key: "orbitWaitingYouStep" };
  return nodeStatusLabel(graph, run, nodeId) ?? { key: "orbitComposeSaved" };
}

/** Caminho escolhido no clipe, relativo à pasta do grafo; `null` se fora dela. */
export function relToGraph(graphDir: string, abs: string): string | null {
  const dir = graphDir.replace(/[\\/]+$/, "");
  if (!dir || !abs.startsWith(`${dir}/`)) return null;
  const rel = abs.slice(dir.length + 1);
  return rel && !rel.split("/").includes("..") ? rel : null;
}
