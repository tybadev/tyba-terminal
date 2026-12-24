// Janela separada (item 21 da 2.2, quadro JanelaSeparada22): o que a tela
// tira da `WindowsView` que o core manda a cada janela. Nenhuma regra mora
// aqui — o core decide o dono de cada sessão, a vista de cada janela e para
// onde as sessões vão; isto só lê a vista.

import type { WindowSummary, WindowsView, WorkspaceId } from "./ipc";

/** A vista vale para a tela: a janela separada está ligada e esta janela
 * está na conta (o splash e a janela de teste ficam fora e veem tudo). */
export function isSeparate(view: WindowsView | null): view is WindowsView {
  return view !== null && view.separate && view.name !== null;
}

/** Os workspaces que a lateral desta janela lista (Q1): com a janela
 * separada, só os dela; senão, todos. */
export function windowWorkspaces<W extends { id: WorkspaceId }>(
  workspaces: W[],
  view: WindowsView | null,
): W[] {
  if (!isSeparate(view)) return workspaces;
  const mine = new Set(view.sessions);
  return workspaces.filter((w) => mine.has(w.id));
}

/** O nome no cabeçalho (Q2): só com a janela separada e 2+ janelas. */
export function headerWindowName(view: WindowsView | null): string | null {
  if (!isSeparate(view) || !view.show_name) return null;
  return view.name;
}

/** O nome da janela dona da sessão quando ela é de outra janela (a etiqueta
 * da seção Agentes, da busca e do ⌘P). Desta janela, ou sem dono, `null`. */
export function otherWindowName(
  view: WindowsView | null,
  workspace: WorkspaceId,
): string | null {
  if (!isSeparate(view)) return null;
  const owner = view.owners[workspace];
  if (!owner || owner === view.id) return null;
  return view.windows.find((w) => w.id === owner)?.name ?? null;
}

/** "Mover para janela" (Q4): as janelas abertas menos a dona da sessão,
 * com a contagem de cada uma, na ordem em que abriram. */
export function moveTargets(
  view: WindowsView | null,
  workspace: WorkspaceId,
): WindowSummary[] {
  if (!isSeparate(view)) return [];
  const owner = view.owners[workspace] ?? view.id;
  return view.windows.filter((w) => w.id !== owner);
}

/** O nome da janela `id`, para o toast do "Mover" e o "Ir". */
export function windowName(view: WindowsView | null, id: string): string | null {
  return view?.windows.find((w) => w.id === id)?.name ?? null;
}

/** Quantas sessões contam para o seletor da janela vazia (Q2): as desta
 * janela, com a janela separada; senão todas (o comportamento de antes). */
export function sessionCountForPrompt(
  total: number,
  view: WindowsView | null,
): number {
  return isSeparate(view) ? view.sessions.length : total;
}
