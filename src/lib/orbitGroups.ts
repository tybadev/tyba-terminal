// Grupos do Orbit na tela (B3, quadro GruposOrbit G1–G6). O grupo é do core
// (`orbit/group.rs`): uma moldura sobre nós Agente, com as ligações do grupo
// desdobradas lá. Aqui fica a conta pura que a tela desenha — onde o card do
// grupo fica, o estado de cada membro, o que a seleção pode agrupar e como a
// ligação com o grupo se calcula.
//
// Posição: o grupo não tem posição no modelo. O card fica no canto de cima à
// esquerda dos membros (`groupAnchor`); ao criar e ao adicionar, os membros
// vão para esse canto (`stackAt`), então tirar um membro não move o card, e
// arrastar o card move todos juntos (`moveMembers`). Os membros seguem nós
// Agente no modelo, mas o canvas não os desenha: cada um é uma linha do card.

import { freeSpot, nodeRect, rightOf, type Rect } from "./graphLayout";
import {
  connectionKinds,
  connectionProblem,
  pickConnection,
  shownStatus,
  type ConnectionProblem,
  type EdgeKind,
  type Graph,
  type Integration,
  type OrbitEdge,
  type OrbitGroup,
  type OrbitNode,
  type Run,
} from "./orbit";
import { composeWaiting, liveRunOf } from "./orbitCompose";

/** Teto de membros por grupo (o mesmo `MAX_GROUP_MEMBERS` do core). */
export const MAX_GROUP_MEMBERS = 8;

/** Largura do card do grupo, na régua dos nós Agente. */
export const GROUP_W = 520;
/** Altura de uma linha de membro. */
export const GROUP_ROW_H = 36;
/** Cápsula (22 acima da janela), respiro da janela e rodapé. */
const GROUP_CHROME_H = 22 + 26 + 8 + 30;

/** Altura do card com `members` linhas. */
export const groupHeight = (members: number) => GROUP_CHROME_H + members * GROUP_ROW_H;

type Positioned = { id: string; position: { x: number; y: number } };

/** O grupo de que `nodeId` é membro. */
export function groupOfNode(
  groups: readonly OrbitGroup[],
  nodeId: string,
): OrbitGroup | null {
  return groups.find((g) => g.members.includes(nodeId)) ?? null;
}

/** Todos os membros de todos os grupos (nós que o canvas não desenha). */
export function memberIds(groups: readonly OrbitGroup[]): Set<string> {
  return new Set(groups.flatMap((g) => g.members));
}

/** Onde o card do grupo fica: o canto de cima à esquerda dos membros. */
export function groupAnchor(
  group: OrbitGroup,
  nodes: readonly Positioned[],
): { x: number; y: number } | null {
  const ps = group.members.flatMap((m) => {
    const n = nodes.find((x) => x.id === m);
    return n ? [n.position] : [];
  });
  if (ps.length === 0) return null;
  return { x: Math.min(...ps.map((p) => p.x)), y: Math.min(...ps.map((p) => p.y)) };
}

/** O retângulo do card do grupo no canvas. */
export function groupRect(group: OrbitGroup, nodes: readonly Positioned[]): Rect | null {
  const at = groupAnchor(group, nodes);
  return at ? { ...at, w: GROUP_W, h: groupHeight(group.members.length) } : null;
}

/** Os nós `ids` todos em `at` (o canto do card). */
export function stackAt<T extends Positioned>(
  nodes: readonly T[],
  ids: readonly string[],
  at: { x: number; y: number },
): T[] {
  const set = new Set(ids);
  return nodes.map((n) => (set.has(n.id) ? { ...n, position: { x: at.x, y: at.y } } : n));
}

/**
 * Arrastar o card: o card vai para `to`, e cada membro anda o mesmo tanto
 * (com `dragging`, para o ⌘Z esperar o fim do gesto).
 */
export function moveMembers<T extends Positioned & { dragging?: boolean }>(
  nodes: readonly T[],
  group: OrbitGroup,
  to: { x: number; y: number },
  dragging?: boolean,
): T[] {
  const from = groupAnchor(group, nodes);
  if (!from) return [...nodes];
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const set = new Set(group.members);
  return nodes.map((n) =>
    set.has(n.id)
      ? {
          ...n,
          position: { x: n.position.x + dx, y: n.position.y + dy },
          ...(dragging === undefined ? {} : { dragging }),
        }
      : n,
  );
}

type SizedNode = Positioned & { width?: number; height?: number; data?: unknown };

/**
 * Desagrupar: os membros voltam ao canvas em coluna a partir do canto do
 * card, cada um num espaço livre (os outros nós à vista contam).
 */
export function ungroupLayout<T extends SizedNode>(
  nodes: readonly T[],
  members: readonly string[],
  at: { x: number; y: number },
  others: readonly Rect[],
): T[] {
  const occupied = [...others];
  const placed = new Map<string, { x: number; y: number }>();
  let y = at.y;
  for (const id of members) {
    const n = nodes.find((x) => x.id === id);
    if (!n) continue;
    const r = nodeRect(n);
    const spot = freeSpot({ x: at.x, y }, { w: r.w, h: r.h }, occupied);
    placed.set(id, spot);
    occupied.push({ ...spot, w: r.w, h: r.h });
    y = spot.y + r.h + 40;
  }
  return nodes.map((n) => {
    const p = placed.get(n.id);
    return p ? { ...n, position: p } : n;
  });
}

/** "−" na gaveta: o agente volta como nó solto ao lado do card. */
export function besideGroup<T extends SizedNode>(
  nodes: readonly T[],
  nodeId: string,
  card: Rect,
  others: readonly Rect[],
): T[] {
  const n = nodes.find((x) => x.id === nodeId);
  if (!n) return [...nodes];
  const r = nodeRect(n);
  const spot = freeSpot(rightOf(card, 80), { w: r.w, h: r.h }, others);
  return nodes.map((x) => (x.id === nodeId ? { ...x, position: spot } : x));
}

// ------------------------------------------------------- estado

/**
 * O estado de um membro na linha do card (G2): os rótulos de hoje
 * (`orbitStatus_*`) e "esperando você" do chip. Sem execução: salvo.
 */
export type MemberState = "wait" | "fail" | "run" | "idle" | "stop" | "done" | "skip" | "saved";

/** O mais urgente primeiro: esperando você, falhou, rodando, aguardando… */
export const STATE_RANK: readonly MemberState[] = [
  "wait",
  "fail",
  "run",
  "idle",
  "stop",
  "skip",
  "done",
  "saved",
];

export function memberState(run: Run | null, nodeId: string, approval = false): MemberState {
  const n = run?.nodes[nodeId];
  if (!n) return "saved";
  const alive = n.status === "running" || n.status === "done";
  if (alive && (approval || n.waitingYou)) return "wait";
  switch (shownStatus(run, n)) {
    case "running":
      return "run";
    case "failed":
      return "fail";
    case "done":
      return "done";
    case "waiting":
      return "idle";
    case "stopped":
      return "stop";
    case "skipped":
      return "skip";
  }
}

/** O rótulo de cada estado: os `orbitStatus_*` de hoje e o "esperando você" do chip. */
export const MEMBER_LABEL: Record<MemberState, string> = {
  wait: "orbitWaitingYouStep",
  fail: "orbitStatus_failed",
  run: "orbitStatus_running",
  idle: "orbitStatus_waiting",
  stop: "orbitStatus_stopped",
  skip: "orbitStatus_skipped",
  done: "orbitStatus_done",
  saved: "orbitComposeSaved",
};

/** O chip do cabeçalho: o estado mais urgente entre os membros. */
export function worstState(states: readonly MemberState[]): MemberState {
  return STATE_RANK.find((k) => states.includes(k)) ?? "saved";
}

/** Os membros que falharam no run (o "↻ o que falhou (N)" do rodapé, G6). */
export function failedMembers(run: Run | null, group: OrbitGroup): string[] {
  return group.members.filter((m) => run?.nodes[m]?.status === "failed");
}

// ------------------------------------------------------- seleção (G1)

export type GroupBlock = "notAgent" | "tooMany" | "inGroup" | null;

/**
 * A placa "N agentes selecionados · Agrupar ⌘G": aparece com dois ou mais
 * Agentes na seleção; o Agrupar apaga se a seleção tem outro tipo, passa do
 * teto ou tem agente que já está num grupo.
 */
export function groupSelection(
  selected: readonly OrbitNode[],
  groups: readonly OrbitGroup[],
): { agents: number; block: GroupBlock } {
  const agents = selected.filter((n) => n.kind.type === "agent").length;
  const block: GroupBlock =
    agents !== selected.length
      ? "notAgent"
      : selected.length > MAX_GROUP_MEMBERS
        ? "tooMany"
        : selected.some((n) => groupOfNode(groups, n.id))
          ? "inGroup"
          : null;
  return { agents, block };
}

/**
 * Soltar um nó Agente em cima de outro (G1 "Soltar para agrupar"): o alvo é
 * o Agente solto ou o grupo sob o centro do nó arrastado.
 */
export function dropTargetAt(
  dragged: Rect,
  candidates: readonly { id: string; rect: Rect }[],
): string | null {
  const cx = dragged.x + dragged.w / 2;
  const cy = dragged.y + Math.min(dragged.h / 2, 40);
  const hit = candidates.find(
    (c) => cx >= c.rect.x && cx <= c.rect.x + c.rect.w && cy >= c.rect.y && cy <= c.rect.y + c.rect.h,
  );
  return hit?.id ?? null;
}

// ------------------------------------------------------- ligações (G3)

/**
 * O grupo como um nó Agente para a conta da ligação: o tipo do primeiro
 * membro, o id e o nome do grupo. O core desdobra a ligação por membro.
 */
export function withGroupProxies(
  nodes: readonly OrbitNode[],
  groups: readonly OrbitGroup[],
): OrbitNode[] {
  const proxies = groups.flatMap((g) => {
    const first = nodes.find((n) => n.id === g.members[0]);
    return first ? [{ ...first, id: g.id, title: g.name }] : [];
  });
  return proxies.length ? [...nodes, ...proxies] : [...nodes];
}

/** O que sai do grupo: nem diff nem plano (decisão 5 do B3; o core recusa). */
const outOfGroup = (k: EdgeKind) => k !== "diff" && k !== "plan";

export type GroupConnectionProblem = ConnectionProblem | "groupToGroup" | "groupMember";

/**
 * A ligação que soltar `from` em `to` cria, com o grupo numa ponta: as
 * regras do core (`group::check`) antes das de sempre.
 */
export function groupConnection(
  nodes: readonly OrbitNode[],
  edges: readonly OrbitEdge[],
  groups: readonly OrbitGroup[],
  integrations: ReadonlyMap<string, Integration>,
  from: string,
  to: string,
): { kind: EdgeKind } | { problem: GroupConnectionProblem } {
  const gFrom = groups.find((g) => g.id === from);
  const gTo = groups.find((g) => g.id === to);
  if (!gFrom && !gTo) return pickConnection(nodes, edges, integrations, from, to);
  if (gFrom && gTo) return from === to ? { problem: "self" } : { problem: "groupToGroup" };
  if (gFrom?.members.includes(to) || gTo?.members.includes(from)) {
    return { problem: "groupMember" };
  }
  const all = withGroupProxies(nodes, groups);
  if (!gFrom) return pickConnection(all, edges, integrations, from, to);
  const source = all.find((n) => n.id === from);
  const target = all.find((n) => n.id === to);
  if (!source || !target) return { problem: "unknownNode" };
  const kinds = connectionKinds(source.kind, target.kind, integrations).filter(outOfGroup);
  if (kinds.length === 0) return { problem: "notAccepted" };
  if (edges.some((e) => e.from === from && e.to === to)) return { problem: "duplicate" };
  const problem = connectionProblem(all, edges, integrations, from, to, kinds[0]);
  return problem ? { problem } : { kind: kinds[0] };
}

/** Os tipos da etiqueta "contexto ▾" de uma ligação com o grupo numa ponta. */
export function groupEdgeChoices(
  nodes: readonly OrbitNode[],
  edges: readonly OrbitEdge[],
  groups: readonly OrbitGroup[],
  integrations: ReadonlyMap<string, Integration>,
  edgeId: string,
): EdgeKind[] {
  const edge = edges.find((e) => e.id === edgeId);
  if (!edge || edge.kind === "plan") return [];
  const all = withGroupProxies(nodes, groups);
  const source = all.find((n) => n.id === edge.from);
  const target = all.find((n) => n.id === edge.to);
  if (!source || !target) return [];
  const fromGroup = groups.some((g) => g.id === edge.from);
  const taken = new Set(
    edges
      .filter((e) => e.id !== edgeId && e.from === edge.from && e.to === edge.to)
      .map((e) => e.kind),
  );
  return connectionKinds(source.kind, target.kind, integrations).filter(
    (k) => !taken.has(k) && (!fromGroup || outOfGroup(k)),
  );
}

/**
 * As ligações como o canvas as desenha: a ponta num membro passa para o
 * card do grupo (as ligações próprias do membro continuam dele, G1). A que
 * fica dentro do mesmo grupo não aparece.
 */
export function shownEdgeEnds<E extends { source: string; target: string }>(
  edges: readonly E[],
  groups: readonly OrbitGroup[],
): E[] {
  if (groups.length === 0) return [...edges];
  const owner = new Map(groups.flatMap((g) => g.members.map((m) => [m, g.id] as const)));
  const out: E[] = [];
  for (const e of edges) {
    const source = owner.get(e.source) ?? e.source;
    const target = owner.get(e.target) ?? e.target;
    if (source === target) continue;
    out.push(source === e.source && target === e.target ? e : { ...e, source, target });
  }
  return out;
}

/**
 * "Ligações do grupo" da gaveta (G4): o que entra (para cada um) e o que sai
 * (espera todos), com o nome da outra ponta.
 */
export function groupLinks(
  edges: readonly OrbitEdge[],
  nodes: readonly OrbitNode[],
  group: OrbitGroup,
): { edge: OrbitEdge; other: string; into: boolean }[] {
  const title = (id: string) => nodes.find((n) => n.id === id)?.title || id;
  return edges.flatMap((e): { edge: OrbitEdge; other: string; into: boolean }[] =>
    e.to === group.id
      ? [{ edge: e, other: title(e.from), into: true }]
      : e.from === group.id
        ? [{ edge: e, other: title(e.to), into: false }]
        : [],
  );
}

// ------------------------------------------------------- compositor (G5)

/**
 * Quem recebe agora o envio ao grupo, pela conta do B2 de cada membro: com
 * sessão viva e sem prompt nativo aberto. O core confere de novo na hora.
 */
export function groupReach(
  members: readonly OrbitNode[],
  runs: readonly Run[],
): { now: OrbitNode[]; waiting: OrbitNode[]; off: OrbitNode[] } {
  const now: OrbitNode[] = [];
  const waiting: OrbitNode[] = [];
  const off: OrbitNode[] = [];
  for (const m of members) {
    const run = liveRunOf(runs, m);
    if (!run) off.push(m);
    else if (composeWaiting(run, m.id)) waiting.push(m);
    else now.push(m);
  }
  return { now, waiting, off };
}

// ------------------------------------------------------- ⌘Z

/**
 * A guarda do contrato do ⌘Z (gate do core B3): toda ponta de ligação que não
 * é nó é um grupo, e todo membro de grupo é nó Agente do grafo. Um retrato
 * que volta ligação de grupo sem o grupo faria o core recusar todo salvar.
 */
export function groupsConsistent(
  graph: Pick<Graph, "nodes" | "edges"> & { groups?: OrbitGroup[] },
): boolean {
  const agents = new Set(graph.nodes.filter((n) => n.kind.type === "agent").map((n) => n.id));
  const ids = new Set(graph.nodes.map((n) => n.id));
  const groups = new Set((graph.groups ?? []).map((g) => g.id));
  const endsOk = graph.edges.every(
    (e) => (ids.has(e.from) || groups.has(e.from)) && (ids.has(e.to) || groups.has(e.to)),
  );
  const membersOk = (graph.groups ?? []).every(
    (g) => g.members.length > 0 && g.members.every((m) => agents.has(m)),
  );
  return endsOk && membersOk;
}
