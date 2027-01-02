import { describe, expect, it } from "bun:test";
import type { LaunchSlot, SlotNode } from "./ipc";
import {
  closeDraftPane,
  cycleDraftTab,
  nextDraftPane,
  removeDraftTab,
  selectDraftTab,
  type DraftLayout,
} from "./launchDraft";

const slot = (id: string): LaunchSlot => ({
  id,
  name: id,
  kind: { type: "shell" },
  cwd_rel: null,
  isolate: false,
  initial_prompt: null,
});
const leaf = (slotId: string): SlotNode => ({ type: "leaf", id: `p-${slotId}`, slot_id: slotId });
const split = (first: SlotNode, second: SlotNode): SlotNode => ({
  type: "split",
  id: "s",
  split: "v",
  ratio: 0.5,
  first,
  second,
});

/** Aba 1 com a e b lado a lado; aba 2 só com c. */
const draft = (over: Partial<DraftLayout> = {}): DraftLayout => ({
  slots: [slot("a"), slot("b"), slot("c")],
  tabs: [
    { id: "t1", title: null, root: split(leaf("a"), leaf("b")) },
    { id: "t2", title: null, root: leaf("c") },
  ],
  activeTab: 0,
  selected: "b",
  ...over,
});

describe("closeDraftPane", () => {
  it("tira só o pane escolhido quando a aba tem outros", () => {
    const next = closeDraftPane(draft());
    expect(next.tabs.map((t) => t.root)).toEqual([leaf("a"), leaf("c")]);
    expect(next.slots.map((s) => s.id)).toEqual(["a", "c"]);
    expect(next.selected).toBe("a");
  });

  it("no último pane da aba, remove a aba e o slot dela", () => {
    const next = closeDraftPane(draft({ activeTab: 1, selected: "c" }));
    expect(next.tabs.map((t) => t.id)).toEqual(["t1"]);
    expect(next.slots.map((s) => s.id)).toEqual(["a", "b"]);
    expect(next.activeTab).toBe(0);
    expect(next.selected).toBe("a");
  });

  it("no último pane da última aba, não muda nada", () => {
    const only = draft({
      slots: [slot("c")],
      tabs: [{ id: "t2", title: null, root: leaf("c") }],
      selected: "c",
    });
    expect(closeDraftPane(only)).toBe(only);
  });

  it("sem pane escolhido numa aba com vários, não muda nada", () => {
    const none = draft({ selected: null });
    expect(closeDraftPane(none)).toBe(none);
  });
});

describe("removeDraftTab", () => {
  it("remove a aba pedida e escolhe o primeiro pane da que ficou", () => {
    const next = removeDraftTab(draft(), 0);
    expect(next.tabs.map((t) => t.id)).toEqual(["t2"]);
    expect(next.slots.map((s) => s.id)).toEqual(["c"]);
    expect(next.selected).toBe("c");
  });
});

describe("navegar no rascunho", () => {
  it("troca de aba nos dois sentidos, dando a volta", () => {
    expect(cycleDraftTab(draft(), 1)).toMatchObject({ activeTab: 1, selected: "c" });
    expect(cycleDraftTab(draft(), -1)).toMatchObject({ activeTab: 1, selected: "c" });
    expect(cycleDraftTab(draft({ activeTab: 1, selected: "c" }), 1)).toMatchObject({
      activeTab: 0,
      selected: "a",
    });
  });

  it("⌘1…9 vai à aba N e escolhe o primeiro pane dela", () => {
    expect(selectDraftTab(draft(), 1)).toMatchObject({ activeTab: 1, selected: "c" });
    expect(selectDraftTab(draft({ activeTab: 1, selected: "c" }), 0)).toMatchObject({
      activeTab: 0,
      selected: "a",
    });
  });

  it("⌘N de uma aba que não existe não muda nada", () => {
    const two = draft();
    expect(selectDraftTab(two, 8)).toBe(two);
    expect(selectDraftTab(two, -1)).toBe(two);
  });

  it("o próximo pane segue a ordem da árvore e dá a volta", () => {
    expect(nextDraftPane(draft({ selected: "a" })).selected).toBe("b");
    expect(nextDraftPane(draft({ selected: "b" })).selected).toBe("a");
  });

  it("com uma aba ou um pane só, não muda nada", () => {
    const one = draft({ activeTab: 1, selected: "c" });
    expect(nextDraftPane(one)).toBe(one);
    const oneTab = removeDraftTab(draft(), 1);
    expect(cycleDraftTab(oneTab, 1)).toBe(oneTab);
  });
});
