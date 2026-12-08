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
  /** O recorte do Design Mode anexado (B7): id do recorte em memória no core. */
  clip?: string | null;
}

export const EMPTY_DRAFT: Draft = { text: "", mentions: [], caret: 0 };

/**
 * B7, D1: o Para troca o destino de X para Y com um recorte no rascunho de
 * X. X perde o recorte, sempre. Y vazio: o texto de X vai junto e X fica
 * vazio. Y com texto: o texto de X fica em X (o do dono nunca se perde) e
 * só o recorte muda. Sem recorte em X, nada (`null`).
 */
export function carryClip(from: Draft, to: Draft): { from: Draft; to: Draft } | null {
  if (!from.clip) return null;
  if (to.text.trim() === "") {
    return {
      from: { text: "", caret: 0, mentions: [], clip: null },
      to: { text: from.text, caret: from.caret, mentions: from.mentions, clip: from.clip },
    };
  }
  return { from: { ...from, clip: null }, to: { ...to, clip: from.clip } };
}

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

/** Envio para o grupo (G5): quem recebeu, quem ficou e por quê. */
export interface GroupSent {
  sent: string[];
  /** `kept`: o texto ficou no rascunho dele (falso se já tinha rascunho próprio). */
  left: { nodeId: string; title: string; reason: string; kept: boolean }[];
  total: number;
  /** "enviado para N de M". */
  message: string;
  drafts: string[];
}

export const composeSendGroup = (graphId: string, groupId: string, draft: Draft) =>
  invoke<GroupSent>("orbit_compose_send_group", { graphId, groupId, draft });

/** A linha "chega ao…": o core resolve as menções como no envio. */
export const composeGoes = (graphId: string, nodeId: string, draft: Draft) =>
  invoke<Goes>("orbit_compose_goes", { graphId, nodeId, draft });

/** Os tetos do core (`compose::MAX_DRAFT_CHARS`, `MAX_MENTIONS`). */
export const MAX_DRAFT_CHARS = 64 * 1024;
export const MAX_MENTIONS = 64;

/** O texto cabe no teto do rascunho (o core conta caracteres, não UTF-16). */
export const draftFits = (text: string) =>
  text.length <= MAX_DRAFT_CHARS || [...text].length <= MAX_DRAFT_CHARS;

/**
 * A trava do ⌘↵: tecla repetida (segurar o Enter) ou envio já em curso não
 * mandam de novo.
 */
export const sendBlocked = (p: { repeat: boolean; sending: boolean }) => p.repeat || p.sending;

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

/**
 * Insere a menção no lugar do `@consulta` (com um espaço depois, como o Rich
 * Input). Outra menção com o mesmo rótulo sai: o rótulo é o que o chip casa,
 * e dois alvos com o mesmo nome levariam o chip ao primeiro.
 */
export function insertMention(
  text: string,
  caret: number,
  at: AtQuery,
  mention: Mention,
  mentions: readonly Mention[],
): Draft {
  const token = `@${mention.label} `;
  const next = text.slice(0, at.start) + token + text.slice(caret);
  const others = mentions.filter((m) => m.label !== mention.label);
  return {
    text: next,
    caret: at.start + token.length,
    mentions: liveMentions(next, [...others, mention]),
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
  // Rótulo único: nomes repetidos ganham " · 2", " · 3", na ordem do grafo
  // (nós, notas, depois arquivos) — a contagem não depende da consulta.
  const used = new Set<string>();
  const unique = (label: string) => {
    let out = label;
    for (let i = 2; used.has(out); i += 1) out = `${label} · ${i}`;
    used.add(out);
    return out;
  };
  const out: MentionItem[] = [];
  for (const n of nodes) {
    if (n.id === target) continue;
    if (n.kind.type !== "agent" && n.kind.type !== "terminal") continue;
    const label = unique(n.title);
    if (!keep(label)) continue;
    const tone: MentionTone = n.kind.type === "agent" ? "agent" : "terminal";
    out.push({
      group: "nodes",
      key: `node:${n.id}`,
      label,
      tone,
      mention: { kind: "node", label, nodeId: n.id },
      match: matchOf(label, query),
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
    const label = unique(path ? baseName(path) : n.title);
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
    const label = unique(baseName(path));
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
    const label = unique(path);
    out.push({
      group: "files",
      key: `file:${path}`,
      label,
      tone: "file",
      mention: { kind: "file", label, path },
      match: matchOf(label, query),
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

/** Espelha `compose::Goes`: o que o core levaria agora, além do texto. */
export interface Goes {
  /** Caminhos `@…`, como chegam (relativos à pasta do agente). */
  paths: string[];
  /** Agentes cujo último turno vai junto, redigido. */
  turns: string[];
  /** Terminais cujas últimas linhas vão junto, redigidas. */
  screens: string[];
  /** Notas só no TYBA, cujo texto vai junto, redigido. */
  texts: string[];
  /** O recorte (B7). `path` nulo: vai só o texto; `readsImage` e `blocked` dizem por quê. */
  clip?: ClipGoes | null;
}

/** Espelha `compose::ClipGoes`. */
export interface ClipGoes {
  path: string | null;
  marks: number;
  /** O runner do destino lê imagem (só `false` vira "não vê imagem"). */
  readsImage: boolean;
  /** Lê imagem mas não há caminho: o motivo do core (sem pasta, `.gitignore`). */
  blocked: string | null;
}

/**
 * O aviso do anexo: os destinos (um, ou cada membro do grupo) cujo runner
 * não lê imagem, ou o motivo do core para não haver caminho. Só o runner
 * vira "não vê imagem".
 */
export function clipNotice(
  goes: { name: string; clip: ClipGoes | null | undefined }[],
): { kind: "noImage"; names: string[] } | { kind: "blocked"; why: string } | null {
  const names = goes.filter((g) => g.clip && !g.clip.readsImage).map((g) => g.name);
  if (names.length > 0) return { kind: "noImage", names };
  const why = goes.find((g) => g.clip?.blocked)?.clip?.blocked;
  return why ? { kind: "blocked", why } : null;
}

export const NO_GOES: Goes = { paths: [], turns: [], screens: [], texts: [] };

export const goesEmpty = (g: Goes) =>
  g.paths.length + g.turns.length + g.screens.length + g.texts.length === 0 && !g.clip;

/** O rascunho como vai ao core: menções vivas e o recorte junto, sempre (B7). */
export const draftOf = (
  text: string,
  caret: number,
  mentions: readonly Mention[],
  clip: string | null,
): Draft => ({ text, caret, mentions: liveMentions(text, mentions), clip });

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

/**
 * O agente está esperando o dono no terminal (pedido de permissão, pergunta):
 * o Enviar apaga — o Enter responderia ao pedido. O core confere de novo na
 * hora da escrita.
 */
export function composeWaiting(run: Run | null, nodeId: string): boolean {
  const reason = run?.nodes[nodeId]?.waitingYou?.reason;
  // Fim de turno também é "esperando você", mas ali o envio é o próximo turno.
  return reason === "permission" || reason === "question";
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
