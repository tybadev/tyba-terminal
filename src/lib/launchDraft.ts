import type { LaunchConfigTab, LaunchSlot, SlotId } from "./ipc";
import { countPanes, findPaneOfSlot, removePane, slotIds } from "./slotTree";

/** O que o editor de launch config edita: abas, slots e o que está escolhido. */
export interface DraftLayout {
  slots: LaunchSlot[];
  tabs: LaunchConfigTab[];
  activeTab: number;
  selected: SlotId | null;
}

/** Troca de aba; o pane escolhido passa a ser o primeiro dela. */
export function selectDraftTab(draft: DraftLayout, index: number): DraftLayout {
  const tab = draft.tabs[index];
  if (!tab) return draft;
  return { ...draft, activeTab: index, selected: slotIds(tab.root)[0] ?? null };
}

export function cycleDraftTab(draft: DraftLayout, dir: 1 | -1): DraftLayout {
  const total = draft.tabs.length;
  if (total < 2) return draft;
  return selectDraftTab(draft, (draft.activeTab + dir + total) % total);
}

/** O próximo pane da aba, na ordem da árvore, dando a volta. */
export function nextDraftPane(draft: DraftLayout): DraftLayout {
  const tab = draft.tabs[draft.activeTab];
  if (!tab) return draft;
  const ids = slotIds(tab.root);
  if (ids.length < 2) return draft;
  const at = draft.selected ? ids.indexOf(draft.selected) : -1;
  return { ...draft, selected: ids[(at + 1) % ids.length] };
}

/** Tira a aba e os slots dela. A última aba fica. */
export function removeDraftTab(draft: DraftLayout, index: number): DraftLayout {
  if (draft.tabs.length < 2 || !draft.tabs[index]) return draft;
  const orphaned = new Set(slotIds(draft.tabs[index].root));
  const tabs = draft.tabs.filter((_, i) => i !== index);
  const slots = draft.slots.filter((s) => !orphaned.has(s.id));
  return selectDraftTab({ ...draft, tabs, slots }, Math.min(index, tabs.length - 1));
}

/** Tira o pane escolhido. O último pane da aba fica. */
export function removeDraftPane(draft: DraftLayout): DraftLayout {
  const tab = draft.tabs[draft.activeTab];
  if (!tab || !draft.selected || countPanes(tab.root) < 2) return draft;
  const pane = findPaneOfSlot(tab.root, draft.selected);
  const root = pane && removePane(tab.root, pane);
  if (!root) return draft;
  return {
    ...draft,
    slots: draft.slots.filter((s) => s.id !== draft.selected),
    tabs: draft.tabs.map((tb, i) => (i === draft.activeTab ? { ...tb, root } : tb)),
    selected: slotIds(root)[0] ?? null,
  };
}

/**
 * O "fechar pane" do teclado: no último pane da aba, fecha a aba; no último
 * da última aba, nada muda (o rascunho não some por um ⌘W).
 */
export function closeDraftPane(draft: DraftLayout): DraftLayout {
  const tab = draft.tabs[draft.activeTab];
  if (!tab) return draft;
  return countPanes(tab.root) > 1 ? removeDraftPane(draft) : removeDraftTab(draft, draft.activeTab);
}
