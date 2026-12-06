import { describe, expect, it } from "bun:test";

import type { PaneNode } from "./ipc";
import {
  computeRects,
  paneDragAlive,
  paneDropAt,
  zoomCapsule,
  zoomedLayout,
  type PaneRect,
} from "./panes";

const leaf = (id: string): PaneNode => ({ type: "leaf", id, session_id: `s-${id}` });

// `a` à esquerda; `b` em cima e `c` embaixo à direita (quadro Z1).
const three: PaneNode = {
  type: "split",
  id: "root",
  split: "v",
  ratio: 0.5,
  first: leaf("a"),
  second: {
    type: "split",
    id: "right",
    split: "h",
    ratio: 0.5,
    first: leaf("b"),
    second: leaf("c"),
  },
};

describe("zoomedLayout (Z2)", () => {
  it("o pane maximizado ocupa a aba e as divisórias somem", () => {
    const z = zoomedLayout(computeRects(three), "b");
    expect(z.panes).toEqual([
      { pane: "b", session: "s-b", x: 0, y: 0, w: 100, h: 100 },
    ]);
    expect(z.dividers).toEqual([]);
  });

  it("sem zoom, ou zoom de pane que não está na aba, não muda nada", () => {
    const full = computeRects(three);
    expect(zoomedLayout(full, null)).toBe(full);
    expect(zoomedLayout(full, "x")).toBe(full);
  });
});

describe("zoomCapsule (Z2)", () => {
  it("diz 1 de N com a aba maximizada", () => {
    expect(zoomCapsule(three, "b")).toEqual({ shown: 1, total: 3 });
  });

  it("sem zoom não há cápsula", () => {
    expect(zoomCapsule(three, null)).toBeNull();
    expect(zoomCapsule(null, "b")).toBeNull();
  });
});

describe("paneDropAt (Z3/Z4)", () => {
  const panes: PaneRect[] = computeRects(three).panes;

  it("o centro do alvo troca", () => {
    expect(paneDropAt(panes, "b", 25, 50)).toEqual({ pane: "a", kind: "swap" });
  });

  it("a borda move para aquele lado", () => {
    expect(paneDropAt(panes, "b", 25, 95)).toEqual({ pane: "a", kind: "move", side: "down" });
    expect(paneDropAt(panes, "b", 2, 50)).toEqual({ pane: "a", kind: "move", side: "left" });
    expect(paneDropAt(panes, "a", 98, 75)).toEqual({ pane: "c", kind: "move", side: "right" });
    expect(paneDropAt(panes, "a", 75, 52)).toEqual({ pane: "c", kind: "move", side: "up" });
  });

  it("sobre a própria origem ou fora de pane, cancela", () => {
    expect(paneDropAt(panes, "b", 75, 25)).toBeNull();
    expect(paneDropAt(panes, "b", 120, 25)).toBeNull();
  });
});

describe("paneDragAlive", () => {
  const panes: PaneRect[] = computeRects(three).panes;

  it("segue enquanto a origem está na tela", () => {
    expect(paneDragAlive("b", panes)).toBe(true);
  });

  it("cancela se a origem sumiu ou a aba ficou com um pane só (zoom)", () => {
    expect(paneDragAlive("x", panes)).toBe(false);
    expect(paneDragAlive("b", zoomedLayout(computeRects(three), "b").panes)).toBe(false);
  });
});
