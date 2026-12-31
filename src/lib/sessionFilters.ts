// Filtros em chip da busca de sessões (quadro SidebarFiltros): Agente,
// Branch, Pasta e Estado. Estado de tela, não persiste. A regra mora aqui,
// testada; o App só junta o que cada linha da lateral já mostra e filtra.

import type { SessionDot } from "./sessionCard";
import { stripVerbatim } from "./utils";

export type SessionFilterKey = "agent" | "branch" | "folder" | "state";

/** Ordem dos chips no quadro. */
export const SESSION_FILTER_KEYS: readonly SessionFilterKey[] = [
  "agent",
  "branch",
  "folder",
  "state",
];

/** O ponto da lateral mais "encerrada": todas as sessões da linha saíram. */
export type SessionFilterState = SessionDot | "ended";

/** Itens do menu de Estado, na ordem do quadro. */
export const SESSION_FILTER_STATES: readonly SessionFilterState[] = [
  "attention",
  "running",
  "idle",
  "ended",
];

/** O que uma linha da lateral mostra, no formato que o filtro compara. */
export interface SessionFacets {
  agent: string | null;
  branch: string | null;
  /** Caminho inteiro; o chip mostra só o nome da pasta. */
  folder: string | null;
  state: SessionFilterState;
}

/** Um valor por chip; chip sem valor não filtra. */
export type SessionFilters = Partial<Record<SessionFilterKey, string>>;

/** Encerrada vence o ponto: sem nenhuma sessão viva não há o que rodar. */
export const sessionFilterState = (
  dot: SessionDot,
  allExited: boolean,
): SessionFilterState => (allExited ? "ended" : dot);

/** Todos os filtros ativos batem (E entre eles). */
export const matchesSessionFilters = (
  facets: SessionFacets,
  filters: SessionFilters,
): boolean =>
  SESSION_FILTER_KEYS.every((key) => {
    const want = filters[key];
    return want === undefined || facets[key] === want;
  });

/** Os valores que aparecem nas linhas, sem repetição e em ordem alfabética. */
export const sessionFilterValues = (
  all: readonly SessionFacets[],
  key: Exclude<SessionFilterKey, "state">,
): string[] =>
  [...new Set(all.map((f) => f[key]).filter((v): v is string => !!v))].sort(
    (a, b) => a.localeCompare(b),
  );

/** Escolher no menu do funil liga o valor; escolher o já marcado desliga. */
export const toggleSessionFilter = (
  filters: SessionFilters,
  key: SessionFilterKey,
  value: string,
): SessionFilters => {
  const next = { ...filters };
  if (next[key] === value) delete next[key];
  else next[key] = value;
  return next;
};

export const activeSessionFilterCount = (filters: SessionFilters): number =>
  SESSION_FILTER_KEYS.filter((key) => filters[key] !== undefined).length;

/** Tecla que tira o filtro de um chip aceso (o X é só do mouse). */
export const isRemoveFilterKey = (key: string): boolean =>
  key === "Backspace" || key === "Delete";

/**
 * A sessão em foco nunca some pelo filtro: a que o dono acabou de abrir nasce
 * ativa e ficaria escondida, sem nada dizendo onde foi parar.
 */
export const showsInFilteredList = (
  facets: SessionFacets,
  filters: SessionFilters,
  isActive: boolean,
): boolean => isActive || matchesSessionFilters(facets, filters);

/**
 * Rótulo de cada pasta no menu Pasta… e no chip: o nome; nome repetido ganha
 * o pai (`api — projetos/` e `api — trabalho/`), subindo até ficar distinto.
 */
export const folderFilterLabels = (paths: readonly string[]): Map<string, string> => {
  const parts = new Map(
    paths.map((p) => [p, stripVerbatim(p).split(/[/\\]+/).filter(Boolean)]),
  );
  const nameOf = (p: string) => parts.get(p)?.at(-1) ?? p;
  const parentOf = (p: string, depth: number) => {
    const segs = parts.get(p) ?? [];
    return segs.slice(Math.max(0, segs.length - 1 - depth), -1).join("/");
  };
  const out = new Map<string, string>();
  for (const p of parts.keys()) {
    const twins = [...parts.keys()].filter((q) => nameOf(q) === nameOf(p));
    if (twins.length === 1) {
      out.set(p, nameOf(p));
      continue;
    }
    const deepest = Math.max(...twins.map((q) => (parts.get(q)?.length ?? 1) - 1));
    let depth = 1;
    while (depth < deepest && new Set(twins.map((q) => parentOf(q, depth))).size < twins.length) {
      depth++;
    }
    const parent = parentOf(p, depth);
    out.set(p, parent ? `${nameOf(p)} — ${parent}/` : nameOf(p));
  }
  return out;
};

/**
 * A busca por texto da lateral: nome, repositório ou a pasta viva contém o
 * texto (sem maiúscula). A pasta viva (`liveDir`) é a que o card mostra: a
 * sessão aberta em `~` que fez `cd` para o projeto aparece com o nome do
 * projeto, e o nome/repositório de quando abriu não o contêm. Grupo que fica
 * sem linha some. Só a lista aberta usa: o trilho lista todas.
 */
export const searchSidebarGroups = <
  W extends { name: string; repo_root?: string | null },
  G extends { list: W[] },
>(
  groups: readonly G[],
  query: string,
  liveDir?: (w: G["list"][number]) => string | null,
): G[] => {
  const q = query.trim().toLowerCase();
  if (!q) return [...groups];
  return groups
    .map((g) => ({
      ...g,
      list: g.list.filter((w) =>
        `${w.name} ${w.repo_root ?? ""} ${liveDir?.(w) ?? ""}`.toLowerCase().includes(q),
      ),
    }))
    .filter((g) => g.list.length > 0);
};
