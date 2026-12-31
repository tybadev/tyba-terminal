// O painel lateral de agentes e a rodada na gaveta (protótipo 2.2): a largura
// do painel, que o dono arrasta, a ordem pai → filho e a régua de tempo.
// Nenhum estado mora aqui: a largura é pref do core, o parentesco vem do
// `parent_agent_id`.
import type { SubagentRun } from "./ipc";

/** Detalhe de 520px (quadro S1). */
export const AGENTS_SIDE_DEFAULT_WIDTH = 520;
/** Abaixo disto o detalhe vira fresta. */
export const AGENTS_SIDE_MIN_WIDTH = 400;
export const AGENTS_SIDE_WIDTH_KEY = "pref.agents_side_width";

/** Largura pedida → largura válida, sem deixar o terminal abaixo de `mainMin`. */
export function agentsSideWidth(px: number, available: number, mainMin: number): number {
  const max = Math.max(AGENTS_SIDE_MIN_WIDTH, available - mainMin);
  return Math.min(max, Math.max(AGENTS_SIDE_MIN_WIDTH, Math.round(px)));
}

/** Pref gravada → largura; ausente ou lixo volta ao padrão. */
export function parseAgentsSideWidth(raw: string | null): number {
  const n = raw === null || raw.trim() === "" ? NaN : Number(raw);
  return Number.isFinite(n)
    ? Math.max(AGENTS_SIDE_MIN_WIDTH, Math.round(n))
    : AGENTS_SIDE_DEFAULT_WIDTH;
}

/** No split o painel desce para baixo dos panes: altura arrastável. */
export const AGENTS_BELOW_DEFAULT_HEIGHT = 320;
export const AGENTS_BELOW_MIN_HEIGHT = 200;
export const AGENTS_BELOW_HEIGHT_KEY = "pref.agents_below_height";

/** Altura pedida → altura válida, sem deixar os panes abaixo de `mainMin`. */
export function agentsBelowHeight(px: number, available: number, mainMin: number): number {
  const max = Math.max(AGENTS_BELOW_MIN_HEIGHT, available - mainMin);
  return Math.min(max, Math.max(AGENTS_BELOW_MIN_HEIGHT, Math.round(px)));
}

export function parseAgentsBelowHeight(raw: string | null): number {
  const n = raw === null || raw.trim() === "" ? NaN : Number(raw);
  return Number.isFinite(n)
    ? Math.max(AGENTS_BELOW_MIN_HEIGHT, Math.round(n))
    : AGENTS_BELOW_DEFAULT_HEIGHT;
}

/** A coluna da família no painel embaixo: a largura máxima da gaveta do
 *  rodapé (`DRAWER_MAX`), para a régua de tempo caber igual. */
export const AGENTS_BELOW_FAMILY_WIDTH = 430;

/**
 * O painel embaixo dos panes traz a cascata da rodada numa coluna ao lado do
 * detalhe (quadro DetalheHorizontal22). Na lateral e ampliado, nunca; com um
 * subagente só não há família para mostrar. Painel mais estreito que 720px
 * esconde a coluna por CSS (`@min-[720px]`), sem passar por aqui.
 */
export function showsFamilyColumn(input: {
  below: boolean;
  expanded: boolean;
  /** Subagentes da rodada do que está em foco. */
  roundSize: number;
}): boolean {
  return input.below && !input.expanded && input.roundSize >= 2;
}

/** Passos da régua de tempo, do mais fino ao mais largo. */
const TICK_STEPS_MS = [
  5_000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000,
  3_600_000, 7_200_000, 14_400_000, 28_800_000, 86_400_000,
];

/** As marcas da régua de uma rodada de `spanMs`: o passo mais fino que dá no
 *  máximo quatro marcas, sem contar o zero. */
export function timeTicks(spanMs: number): number[] {
  const step =
    TICK_STEPS_MS.find((s) => spanMs / s <= 4) ?? TICK_STEPS_MS[TICK_STEPS_MS.length - 1];
  const out: number[] = [];
  for (let t = step; t < spanMs; t += step) out.push(t);
  return out;
}

/** Rótulo curto de uma marca: `30s`, `1m`, `1m30`, `2h`. */
export function tickLabel(ms: number): string {
  const total = Math.round(ms / 1000);
  if (total < 60) return `${total}s`;
  const minutes = Math.floor(total / 60);
  if (minutes < 60) {
    const seconds = total % 60;
    return seconds === 0 ? `${minutes}m` : `${minutes}m${seconds.toString().padStart(2, "0")}`;
  }
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? `${hours}h` : `${hours}h${rest.toString().padStart(2, "0")}`;
}

/** A janela de tempo da rodada: do primeiro que começou até agora, ou até o
 *  último que terminou quando ninguém mais roda. */
export function roundWindow(runs: SubagentRun[], now: number): { start: number; span: number } {
  const start = Math.min(...runs.map((r) => r.started_at_ms));
  const live = runs.some((r) => r.status !== "done");
  const end = live ? now : Math.max(...runs.map((r) => r.ended_at_ms ?? now));
  return { start, span: Math.max(1000, end - start) };
}

/** Onde a barra de um subagente fica na régua, em porcentagem. A barra nunca
 *  some: quem rodou um instante ainda ganha a largura mínima. */
export function barOf(
  run: SubagentRun,
  win: { start: number; span: number },
  now: number,
): { left: number; width: number } {
  const MIN = 1.5;
  const from = Math.max(0, Math.min(100, ((run.started_at_ms - win.start) / win.span) * 100));
  const to = Math.max(0, Math.min(100, (((run.ended_at_ms ?? now) - win.start) / win.span) * 100));
  const left = Math.min(from, 100 - MIN);
  return { left, width: Math.max(MIN, to - left) };
}

export interface NestedRow<R> {
  row: R;
  depth: 0 | 1 | 2;
}

/**
 * Cada subagente logo abaixo de quem o abriu, na ordem recebida. Quem perdeu
 * o pai (não está na lista) vira raiz; mais fundo que dois níveis achata.
 */
export function nestRows<R extends { run: SubagentRun }>(rows: R[]): NestedRow<R>[] {
  const ids = new Set(rows.map((r) => r.run.agent_id).filter((id) => id != null));
  const parentOf = (r: R) => {
    const p = r.run.parent_agent_id;
    return p != null && p !== r.run.agent_id && ids.has(p) ? p : null;
  };
  const children = new Map<string, R[]>();
  for (const r of rows) {
    const p = parentOf(r);
    if (p !== null) children.set(p, [...(children.get(p) ?? []), r]);
  }
  const out: NestedRow<R>[] = [];
  const seen = new Set<R>();
  const visit = (r: R, depth: number) => {
    if (seen.has(r)) return;
    seen.add(r);
    out.push({ row: r, depth: Math.min(depth, 2) as 0 | 1 | 2 });
    if (r.run.agent_id == null) return;
    for (const c of children.get(r.run.agent_id) ?? []) visit(c, depth + 1);
  };
  for (const r of rows) if (parentOf(r) === null) visit(r, 0);
  // Só sobra quem está num ciclo de pais: nenhum deles é raiz.
  for (const r of rows) visit(r, 0);
  return out;
}
