import type { SubagentRun } from "./ipc";

/** Linhas de subagente por cartão; o resto vira o "+N" (quadro AgentesLateral22). */
export const SUBAGENT_TREE_MAX_ROWS = 4;

/** Recuo máximo: mais fundo que isto entra achatado no segundo nível. */
const MAX_DEPTH = 2;

/**
 * Ponto da linha: `running` roda (verde); `waiting` ainda não roda ou espera
 * o subagente que abriu (apagado); `blocked` parou e não segue sozinho (âmbar).
 */
export type SubagentTreeLight = "running" | "waiting" | "blocked";

export interface SubagentTreeRow {
  key: string;
  run: SubagentRun;
  depth: 0 | 1 | 2;
  light: SubagentTreeLight;
}

export interface SubagentTree {
  rows: SubagentTreeRow[];
  /** Quantos ficaram de fora do cartão. */
  more: number;
}

/**
 * A árvore de subagentes do cartão da lateral: quem está em curso, na ordem
 * em que o core mandou, com cada subagente logo abaixo de quem o abriu.
 *
 * Concluído sai da lista. Parado (`blocked`) fica, só o da rodada mais nova:
 * o core guarda as rodadas anteriores, e um parado antigo ficaria no cartão
 * para sempre. Quem perdeu o pai (concluiu, ou não está na lista) sobe para
 * a raiz.
 */
export function buildSubagentTree(
  subagents: SubagentRun[],
  maxRows = SUBAGENT_TREE_MAX_ROWS,
): SubagentTree {
  const round = subagents.reduce((max, run) => Math.max(max, run.round), 0);
  const shown = subagents
    .filter((run) => run.status !== "done" || (run.blocked === true && run.round === round))
    .map((run, index) => ({ run, key: run.agent_id ?? `pending-${index}` }));

  const ids = new Set(shown.map(({ run }) => run.agent_id).filter((id) => id != null));
  const parentOf = (run: SubagentRun) =>
    run.parent_agent_id != null &&
    run.parent_agent_id !== run.agent_id &&
    ids.has(run.parent_agent_id)
      ? run.parent_agent_id
      : null;

  const children = new Map<string, typeof shown>();
  for (const item of shown) {
    const parent = parentOf(item.run);
    if (parent === null) continue;
    children.set(parent, [...(children.get(parent) ?? []), item]);
  }
  // Pai apagado só enquanto um filho roda de fato, como o core decide em
  // `waiting_on_children`.
  const waiting = new Set(
    shown
      .filter(({ run }) => run.status === "running")
      .map(({ run }) => parentOf(run))
      .filter((id) => id !== null),
  );

  const rows: SubagentTreeRow[] = [];
  const seen = new Set<string>();
  const visit = (item: (typeof shown)[number], depth: number) => {
    if (seen.has(item.key)) return;
    seen.add(item.key);
    const { run } = item;
    rows.push({
      key: item.key,
      run,
      depth: Math.min(depth, MAX_DEPTH) as 0 | 1 | 2,
      light:
        run.status === "done"
          ? "blocked"
          : run.status === "running" && !(run.agent_id != null && waiting.has(run.agent_id))
            ? "running"
            : "waiting",
    });
    if (run.agent_id == null) return;
    for (const child of children.get(run.agent_id) ?? []) visit(child, depth + 1);
  };
  for (const item of shown) if (parentOf(item.run) === null) visit(item, 0);
  // Só sobra quem está num ciclo de pais (a → b → a): nenhum deles é raiz.
  // Não deveria existir; se existir, a linha aparece em vez de sumir.
  for (const item of shown) visit(item, 0);

  return { rows: rows.slice(0, maxRows), more: Math.max(0, rows.length - maxRows) };
}
