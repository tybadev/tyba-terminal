import type { PaneId, PaneNode, SessionId, SplitKind, Workspace } from "./ipc";
import { leafSessions } from "./ipc";

export interface PaneRect {
  pane: PaneId;
  session: SessionId;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface DividerRect {
  split: PaneId;
  kind: SplitKind;
  at: number;
  start: number;
  length: number;
  crossStart: number;
  crossLength: number;
}

export interface PaneLayout {
  panes: PaneRect[];
  dividers: DividerRect[];
}

export function computeRects(root: PaneNode): PaneLayout {
  const panes: PaneRect[] = [];
  const dividers: DividerRect[] = [];

  const walk = (n: PaneNode, x: number, y: number, w: number, h: number) => {
    if (n.type === "leaf") {
      panes.push({ pane: n.id, session: n.session_id, x, y, w, h });
      return;
    }
    if (n.split === "v") {
      const first = w * n.ratio;
      walk(n.first, x, y, first, h);
      dividers.push({
        split: n.id,
        kind: "v",
        at: x + first,
        start: x,
        length: w,
        crossStart: y,
        crossLength: h,
      });
      walk(n.second, x + first, y, w - first, h);
    } else {
      const first = h * n.ratio;
      walk(n.first, x, y, w, first);
      dividers.push({
        split: n.id,
        kind: "h",
        at: y + first,
        start: y,
        length: h,
        crossStart: x,
        crossLength: w,
      });
      walk(n.second, x, y + first, w, h - first);
    }
  };

  walk(root, 0, 0, 100, 100);
  return { panes, dividers };
}

export function findAncestorSplit(
  root: PaneNode,
  pane: PaneId,
  kind: SplitKind,
): { id: PaneId; ratio: number } | null {
  let found: { id: PaneId; ratio: number } | null = null;

  const contains = (n: PaneNode): boolean => {
    if (n.type === "leaf") return n.id === pane;
    const inside = n.id === pane || contains(n.first) || contains(n.second);
    if (inside && n.split === kind && !found) {
      found = { id: n.id, ratio: n.ratio };
    }
    return inside;
  };

  contains(root);
  return found;
}

/**
 * A aba com um pane maximizado (quadro PanesZoomTroca Z2): só ele, na aba
 * inteira, sem divisórias. Os outros seguem montados (sem retângulo, ficam
 * escondidos). Zoom num pane que não está na aba não muda nada: quem decide
 * quando o zoom cai é o core.
 */
export function zoomedLayout(
  layout: PaneLayout,
  zoomed: PaneId | null | undefined,
): PaneLayout {
  if (!zoomed) return layout;
  const full = { x: 0, y: 0, w: 100, h: 100 };
  const pane = layout.panes.find((p) => p.pane === zoomed);
  if (!pane) return layout;
  return { panes: [{ ...pane, ...full }], dividers: [] };
}

/** Quantos panes a aba tem. */
export function paneCount(layout: PaneLayout): number {
  return layout.panes.length;
}

/** A cápsula "⤢ 1 de N" da aba maximizada; `null` sem zoom. */
export function zoomCapsule(
  root: PaneNode | null,
  zoomed: PaneId | null | undefined,
): { shown: number; total: number } | null {
  if (!root || !zoomed) return null;
  const total = paneCount(computeRects(root));
  return total > 1 ? { shown: 1, total } : null;
}

export type DropSide = "left" | "right" | "up" | "down";

/** Onde soltar o pane arrastado: no centro troca, na borda move. */
export type PaneDrop =
  | { pane: PaneId; kind: "swap" }
  | { pane: PaneId; kind: "move"; side: DropSide };

/** O miolo que troca: o retângulo sem 22% de cada lado (quadro Z3). */
export const DROP_SWAP_INSET = 0.22;

/** O arrasto segue só enquanto o pane de origem está na tela. */
export function paneDragAlive(from: PaneId, shown: PaneRect[]): boolean {
  return shown.length > 1 && shown.some((p) => p.pane === from);
}

/**
 * O alvo do arrasto no ponto (x, y), em % da área dos panes. Fora de pane,
 * ou sobre o próprio pane arrastado, `null` (soltar ali cancela).
 */
export function paneDropAt(
  panes: PaneRect[],
  from: PaneId,
  x: number,
  y: number,
): PaneDrop | null {
  const target = panes.find(
    (p) => x >= p.x && x <= p.x + p.w && y >= p.y && y <= p.y + p.h,
  );
  if (!target || target.pane === from) return null;
  const fx = (x - target.x) / target.w;
  const fy = (y - target.y) / target.h;
  const lo = DROP_SWAP_INSET;
  const hi = 1 - DROP_SWAP_INSET;
  if (fx >= lo && fx <= hi && fy >= lo && fy <= hi) {
    return { pane: target.pane, kind: "swap" };
  }
  const edges: [DropSide, number][] = [
    ["left", fx],
    ["right", 1 - fx],
    ["up", fy],
    ["down", 1 - fy],
  ];
  const [side] = edges.reduce((best, e) => (e[1] < best[1] ? e : best));
  return { pane: target.pane, kind: "move", side };
}

/**
 * Se alguma sessão que estava num pane saiu do layout. O core descarta sessão
 * sem avisar a lista (o × do pane, `tyba close`, a SSH Session que acabou no
 * Host): sem reler, a sessão fechada seguia "viva" na lista do `App`, e o
 * cartão de Conexões SSH dizia "Conectado · 1 sessão" sem sessão nenhuma.
 */
export function layoutLostSession(prev: Workspace[], next: Workspace[]): boolean {
  const panned = (workspaces: Workspace[]) =>
    new Set(workspaces.flatMap((w) => w.tabs.flatMap((t) => (t.root ? leafSessions(t.root) : []))));
  const now = panned(next);
  return [...panned(prev)].some((id) => !now.has(id));
}
