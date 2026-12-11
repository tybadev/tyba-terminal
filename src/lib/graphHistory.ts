// Desfazer/refazer do canvas (canvas-5): uma pilha de retratos do grafo.
// O retrato é o grafo inteiro (nós com posição e tamanho, ligações) em JSON,
// o mesmo `fromFlow` que vai ao core — voltar a um retrato é trocar o canvas
// por ele, e o salvar com debounce leva a volta ao banco como qualquer edição.

import {
  fromFlow,
  toFlow,
  type FlowEdgeLike,
  type FlowNode,
  type Graph,
  type OrbitGroup,
} from "./orbit";

/** Quantos passos o ⌘Z alcança. */
export const HISTORY_LIMIT = 100;

export interface History {
  /** Retratos anteriores, o mais novo no fim. */
  past: readonly string[];
  /** Retratos desfeitos, o próximo do ⇧⌘Z no fim. */
  future: readonly string[];
  /**
   * A identidade de cada passo, paralela a `past` e `future` (`null` = passo
   * sem nome). Só existe quando algum passo tem nome: hoje, o aplicar molde
   * (B4), cujo ⌘Z leva junto as variáveis que ele criou.
   */
  steps?: { past: readonly (string | null)[]; future: readonly (string | null)[] };
}

export const EMPTY_HISTORY: History = { past: [], future: [] };

type Steps = NonNullable<History["steps"]>;

function stepsOf(h: History): Steps {
  return h.steps ?? { past: h.past.map(() => null), future: h.future.map(() => null) };
}

function withSteps(past: readonly string[], future: readonly string[], steps: Steps): History {
  const named = steps.past.some((s) => s !== null) || steps.future.some((s) => s !== null);
  return named ? { past, future, steps } : { past, future };
}

/**
 * Uma edição terminou: `previous` (o retrato de antes) entra na pilha e o
 * refazer se perde. `step` dá nome ao passo (o ⌘Z e o ⇧⌘Z o devolvem).
 */
export function record(h: History, previous: string, step?: string): History {
  const s = stepsOf(h);
  if (step === undefined && h.past[h.past.length - 1] === previous) {
    return withSteps(h.past, [], { past: s.past, future: [] });
  }
  const past = [...h.past, previous];
  const names = [...s.past, step ?? null];
  const cut = Math.max(0, past.length - HISTORY_LIMIT);
  return withSteps(past.slice(cut), [], { past: names.slice(cut), future: [] });
}

/** O passo que o ⌘Z/⇧⌘Z desfez ou refez, com o nome dele (`null` = sem nome). */
export interface Step {
  history: History;
  shot: string;
  step: string | null;
}

/** ⌘Z: volta ao retrato anterior; `current` vai para o refazer. `null` = nada a desfazer. */
export function undo(h: History, current: string): Step | null {
  const shot = h.past[h.past.length - 1];
  if (shot === undefined) return null;
  const s = stepsOf(h);
  const step = s.past[s.past.length - 1] ?? null;
  const history = withSteps(h.past.slice(0, -1), [...h.future, current], {
    past: s.past.slice(0, -1),
    future: [...s.future, step],
  });
  return { history, shot, step };
}

/** ⇧⌘Z: refaz o último desfeito. `null` = nada a refazer. */
export function redo(h: History, current: string): Step | null {
  const shot = h.future[h.future.length - 1];
  if (shot === undefined) return null;
  const s = stepsOf(h);
  const step = s.future[s.future.length - 1] ?? null;
  const history = withSteps([...h.past, current], h.future.slice(0, -1), {
    past: [...s.past, step],
    future: s.future.slice(0, -1),
  });
  return { history, shot, step };
}

const NO_META = { id: "", name: "", dir: "", variables: {} };

/**
 * O retrato do canvas: nós, ligações e os grupos (B3) — nome e variáveis têm
 * o próprio campo. O grupo entra porque a ligação dele aponta para o id do
 * grupo: um retrato com a ligação e sem o grupo faria o core recusar todo
 * salvar (contrato do gate do core B3). Sem grupo, o retrato é o de antes.
 */
export function graphShot(
  nodes: readonly Pick<FlowNode, "id" | "position" | "width" | "height" | "data">[],
  edges: readonly FlowEdgeLike[],
  groups?: readonly OrbitGroup[],
): string {
  const g = fromFlow(NO_META, nodes, edges);
  return JSON.stringify(
    groups && groups.length > 0
      ? { nodes: g.nodes, edges: g.edges, groups: groups.map((x) => ({ ...x, members: [...x.members] })) }
      : { nodes: g.nodes, edges: g.edges },
  );
}

/** O retrato de volta em nós e ligações do canvas, e os grupos dele (vazio: nenhum). */
export function restoreShot(
  shot: string,
): ReturnType<typeof toFlow> & { groups: OrbitGroup[] } {
  const { nodes, edges, groups } = JSON.parse(shot) as Pick<Graph, "nodes" | "edges" | "groups">;
  return { ...toFlow({ ...NO_META, nodes, edges }), groups: groups ?? [] };
}

/** Ids dos nós que saíram de `before` para `after` (o aviso "Nó apagado · Desfazer"). */
export function removedNodes(before: string, after: string): string[] {
  const ids = (shot: string) => (JSON.parse(shot) as Pick<Graph, "nodes">).nodes.map((n) => n.id);
  const kept = new Set(ids(after));
  return ids(before).filter((id) => !kept.has(id));
}

/**
 * "Manter no grafo" não é passo do ⌘Z. Quem decide é o core: ele grava os
 * criados no grafo e marca `kept` no run, e daí o canvas deixa de desenhá-los
 * como efêmeros. Um retrato de antes do Manter, sem eles, os tiraria do grafo
 * salvo com o run ainda dizendo "mantido" — o nó sumiria do canvas com o
 * processo vivo. Então os nós `ids` (com as ligações deles, como estão em
 * `shot`) passam a existir em todo retrato da pilha: desfazer e refazer
 * mexem só no que o dono fez. Ligação só entra onde as duas pontas existem.
 */
export function keepInHistory(h: History, shot: string, ids: ReadonlySet<string>): History {
  if (ids.size === 0) return h;
  const kept = JSON.parse(shot) as Pick<Graph, "nodes" | "edges">;
  const nodes = kept.nodes.filter((n) => ids.has(n.id));
  const edges = kept.edges.filter((e) => ids.has(e.from) || ids.has(e.to));
  const adopt = (s: string): string => {
    const g = JSON.parse(s) as Pick<Graph, "nodes" | "edges" | "groups">;
    const have = new Set(g.nodes.map((n) => n.id));
    const addNodes = nodes.filter((n) => !have.has(n.id));
    for (const n of addNodes) have.add(n.id);
    const haveEdges = new Set(g.edges.map((e) => e.id));
    const addEdges = edges.filter(
      (e) => !haveEdges.has(e.id) && have.has(e.from) && have.has(e.to),
    );
    if (addNodes.length === 0 && addEdges.length === 0) return s;
    // Os grupos do retrato ficam como estão (o retrato segue inteiro).
    return JSON.stringify({ ...g, nodes: [...g.nodes, ...addNodes], edges: [...g.edges, ...addEdges] });
  };
  return { ...h, past: h.past.map(adopt), future: h.future.map(adopt) };
}

/**
 * A nota de plano que o core escreve (`orbit_plan`) também não é passo do
 * ⌘Z: um retrato de antes dela, posto de volta, apagaria a nota (ou voltaria
 * o texto velho) e o salvar levaria isso ao core. Como no `keepInHistory`, as
 * notas `ids` e as ligações delas, como estão em `shot`, entram em todo
 * retrato da pilha; nos que já têm a nota, só o texto troca (a posição é a
 * que o dono deixou naquele passo).
 */
export function plansInHistory(h: History, shot: string, ids: ReadonlySet<string>): History {
  if (ids.size === 0) return h;
  const plans = JSON.parse(shot) as Pick<Graph, "nodes" | "edges">;
  const kinds = new Map(plans.nodes.filter((n) => ids.has(n.id)).map((n) => [n.id, n.kind]));
  const withText = (s: string): string => {
    const g = JSON.parse(s) as Pick<Graph, "nodes" | "edges">;
    let changed = false;
    const nodes = g.nodes.map((n) => {
      const kind = kinds.get(n.id);
      if (!kind || JSON.stringify(kind) === JSON.stringify(n.kind)) return n;
      changed = true;
      return { ...n, kind };
    });
    return changed ? JSON.stringify({ ...g, nodes }) : s;
  };
  const adopted = keepInHistory(h, shot, ids);
  return { ...adopted, past: adopted.past.map(withText), future: adopted.future.map(withText) };
}
