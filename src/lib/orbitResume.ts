// Retomar agentes do Orbit ao reabrir o app (bloco A6). Quem monta a lista e
// sobe o agente é o core (`src-tauri/src/orbit/resume.rs`); aqui é só o
// espelho dos commands e o agrupamento para a tela. Nada retoma sem o clique.

import { invoke } from "@tauri-apps/api/core";

import type { Run, Runner } from "./orbit";

/** Um agente que rodava quando o app fechou (espelha `resume::Interrupted`). */
export interface Interrupted {
  runId: string;
  graphId: string;
  graphName: string;
  nodeId: string;
  title: string;
  runner: Runner;
  dir: string;
  at: number;
}

export const interruptedList = () => invoke<Interrupted[]>("orbit_interrupted");

/** O "Retomar" de um agente: volta com o run em que ele subiu. */
export const resumeInterrupted = (item: Pick<Interrupted, "runId" | "nodeId">) =>
  invoke<Run>("orbit_interrupted_resume", { runId: item.runId, nodeId: item.nodeId });

/** Resultado do "Retomar todos" por agente (espelha `resume::ResumeOutcome`). */
export interface ResumeOutcome {
  runId: string;
  nodeId: string;
  graphId: string;
  title: string;
  /** O run em que ele subiu; `null` quando falhou. */
  resumedRun: string | null;
  error: string | null;
}

/** "Retomar todos": o core retoma cada um e devolve o resultado de cada. */
export const resumeAllInterrupted = () =>
  invoke<ResumeOutcome[]>("orbit_interrupted_resume_all");

export const dismissInterrupted = () => invoke<void>("orbit_interrupted_dismiss");

/** As falhas do "Retomar todos", uma linha por agente. */
export const outcomeErrors = (outcomes: readonly ResumeOutcome[]): string[] =>
  outcomes.flatMap((o) => (o.error ? [`${o.title}: ${o.error}`] : []));

/** O último agente que subiu, para a tela ir até ele. */
export function lastResumed(
  outcomes: readonly ResumeOutcome[],
): { graphId: string; runId: string; nodeId: string } | null {
  const ok = outcomes.filter((o) => o.resumedRun);
  const last = ok[ok.length - 1];
  return last ? { graphId: last.graphId, runId: last.resumedRun!, nodeId: last.nodeId } : null;
}

/** Chave estável de um item na lista. */
export const interruptedKey = (item: Pick<Interrupted, "runId" | "nodeId">) =>
  `${item.runId}/${item.nodeId}`;

/** Os agentes por grafo, na ordem em que o grafo aparece primeiro. */
export function groupByGraph(
  items: readonly Interrupted[],
): { graphId: string; graphName: string; items: Interrupted[] }[] {
  const groups: { graphId: string; graphName: string; items: Interrupted[] }[] = [];
  for (const item of items) {
    const group = groups.find((g) => g.graphId === item.graphId);
    if (group) group.items.push(item);
    else groups.push({ graphId: item.graphId, graphName: item.graphName, items: [item] });
  }
  return groups;
}
