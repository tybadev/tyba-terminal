// A relação pai e filho na doca do pane (quadro DocaSubDoSub22): a ordem das
// famílias e o que cabe na faixa. É ordem de apresentação, derivada do
// `parent_agent_id` que o core já manda; nenhum estado mora aqui.
import type { SubagentRun } from "./ipc";
import { buildSubagentTree } from "./subagentTree";

interface DockRow {
  key: string;
  run: SubagentRun;
}

/** Onde a linha fica na família: o recuo, quem abriu e se espera um filho. */
export interface DockNest<R> {
  depth: 0 | 1 | 2;
  /** Quem abriu, mesmo que já tenha concluído; `null` quando foi o agente. */
  parent: R | null;
  /** Filhos diretos rodando: o pai fica apagado enquanto for maior que zero. */
  waitingOn: number;
}

export interface DockFamilies<R> {
  /** Cada família começa pela raiz; quem não abriu ninguém é família de um. */
  families: R[][];
  nest: Map<string, DockNest<R>>;
}

/**
 * Põe cada subagente logo depois de quem o abriu (`buildSubagentTree`, a
 * mesma árvore do cartão da lateral) e ordena as famílias por `rank`, o
 * menor primeiro: a família anda junta e ocupa o lugar da pior exceção de
 * dentro dela. Quem concluiu sai da família e vai para o fim, na ordem de
 * `rank`; o filho de um pai concluído vira raiz.
 */
export function orderDockFamilies<R extends DockRow>(
  rows: R[],
  rank: (row: R) => number,
): DockFamilies<R> {
  const ranked = [...rows].sort((a, b) => rank(a) - rank(b));
  const rowOf = new Map(ranked.map((r) => [r.run, r]));
  const families: R[][] = [];
  const depthOf = new Map<string, 0 | 1 | 2>();
  for (const node of buildSubagentTree(ranked.map((r) => r.run), Infinity).rows) {
    const row = rowOf.get(node.run);
    if (!row) continue;
    depthOf.set(row.key, node.depth);
    if (node.depth === 0) families.push([row]);
    else families[families.length - 1]?.push(row);
  }
  const worst = (family: R[]) => Math.min(...family.map(rank));
  families.sort((a, b) => worst(a) - worst(b));
  for (const r of ranked) if (!depthOf.has(r.key)) families.push([r]);

  const byId = new Map(rows.filter((r) => r.run.agent_id).map((r) => [r.run.agent_id, r]));
  const parentOf = (r: R) =>
    (r.run.parent_agent_id != null && r.run.parent_agent_id !== r.run.agent_id
      ? byId.get(r.run.parent_agent_id)
      : null) ?? null;
  const nest = new Map<string, DockNest<R>>();
  for (const r of ranked) {
    nest.set(r.key, {
      depth: depthOf.get(r.key) ?? 0,
      parent: parentOf(r),
      waitingOn: ranked.filter(
        (c) => c.run.status === "running" && (depthOf.get(c.key) ?? 0) > 0 && parentOf(c) === r,
      ).length,
    });
  }
  return { families, nest };
}

/** Quem abriu `row`, do mais antigo para o mais novo: no máximo os dois
 *  últimos pais, para a trilha do foco ter até três níveis. */
export function dockTrail<R extends DockRow>(row: R, nest: Map<string, DockNest<R>>): R[] {
  const trail: R[] = [];
  const parentOf = (r: R) => nest.get(r.key)?.parent ?? null;
  for (let p = parentOf(row); p && trail.length < 2 && p !== row && !trail.includes(p); p = parentOf(p)) {
    trail.unshift(p);
  }
  return trail;
}

/** Vão entre as pílulas da faixa (`gap-1`). */
export const STRIP_GAP = 4;
/** Lugar do "+N" com o triângulo. */
export const STRIP_MORE_WIDTH = 52;
/** Menor pílula em que o nome ainda se lê: o ponto e uns seis caracteres. */
const STRIP_CHIP_MIN = 76;
/** Cada "↳" a mais na pílula. */
const STRIP_ELBOW = 14;

export const stripChipWidth = (depth: number) => STRIP_CHIP_MIN + depth * STRIP_ELBOW;

export interface DockStripFit<R> {
  /** As famílias que aparecem; a última pode vir cortada. */
  shown: R[][];
  /** Quantos subagentes ficaram no "+N". */
  more: number;
  /** Algum escondido tem exceção. */
  moreFlagged: boolean;
}

/**
 * O que cabe na faixa de largura `available`, com cada pílula ocupando
 * `widthOf`. O corte cai na fronteira de família; só quando a primeira
 * família sozinha não cabe ele cai dentro dela. Sem largura medida
 * (`null`), aparecem todos.
 */
export function fitDockStrip<R>(
  families: R[][],
  available: number | null,
  widthOf: (row: R) => number,
  flagged: (row: R) => boolean,
): DockStripFit<R> {
  const all = { shown: families, more: 0, moreFlagged: false };
  if (available === null || families.length === 0) return all;
  const widthOfFamily = (family: R[]) => family.reduce((sum, r) => sum + widthOf(r), 0);
  const total = families.reduce((sum, f) => sum + widthOfFamily(f) + STRIP_GAP, -STRIP_GAP);
  if (total <= available) return all;

  let left = available - STRIP_MORE_WIDTH;
  const shown: R[][] = [];
  for (const family of families) {
    const width = widthOfFamily(family) + STRIP_GAP;
    if (width > left) break;
    shown.push(family);
    left -= width;
  }
  if (shown.length === 0) {
    // Nem a primeira família cabe: corta dentro dela, e ao menos um aparece.
    const cut = [families[0][0]];
    left -= widthOf(cut[0]) + STRIP_GAP;
    for (const r of families[0].slice(1)) {
      if (widthOf(r) > left) break;
      cut.push(r);
      left -= widthOf(r);
    }
    shown.push(cut);
  }
  const seen = new Set(shown.flat());
  const hidden = families.flat().filter((r) => !seen.has(r));
  return { shown, more: hidden.length, moreFlagged: hidden.some(flagged) };
}
