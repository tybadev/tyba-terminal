// Retomar agentes do Orbit ao reabrir o app (bloco A6). Quem monta a lista e
// sobe o agente é o core (`src-tauri/src/orbit/resume.rs`); aqui é só o
// espelho dos commands e as linhas do card da Inbox. Nada retoma sem o clique.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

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

/** O core mudou a lista (retomou, dispensou, o nó subiu de novo, grafo apagado). */
export const onInterruptedChanged = (handler: (list: Interrupted[]) => void): Promise<UnlistenFn> =>
  listen<Interrupted[]>("orbit://interrupted", (e) => handler(e.payload));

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

/** Chave estável de um item na lista. */
export const interruptedKey = (item: Pick<Interrupted, "runId" | "nodeId">) =>
  `${item.runId}/${item.nodeId}`;

/** O último agente que subiu, para a tela ir até ele. */
export function lastResumed(
  outcomes: readonly ResumeOutcome[],
): { graphId: string; runId: string; nodeId: string } | null {
  const ok = outcomes.filter((o) => o.resumedRun);
  const last = ok[ok.length - 1];
  return last ? { graphId: last.graphId, runId: last.resumedRun!, nodeId: last.nodeId } : null;
}

/** Um agente do card, com a falha do último clique nele (se houve). */
export interface ResumeRow {
  item: Interrupted;
  error: string | null;
  /** Ainda na lista do core: tem "Retomar". Falha de vez: só o motivo. */
  listed: boolean;
}

/** Falhas do último clique, por {@link interruptedKey}. */
export type ResumeFailures = ReadonlyMap<string, { item: Interrupted; error: string }>;

/** As falhas de um "Retomar todos", com o item de antes do clique. */
export function failuresFrom(
  outcomes: readonly ResumeOutcome[],
  before: readonly Interrupted[],
): Map<string, { item: Interrupted; error: string }> {
  const out = new Map<string, { item: Interrupted; error: string }>();
  for (const o of outcomes) {
    if (!o.error) continue;
    const item = before.find((i) => interruptedKey(i) === interruptedKey(o));
    if (item) out.set(interruptedKey(item), { item, error: o.error });
  }
  return out;
}

/**
 * As linhas do card: a lista do core, cada uma com a falha dela, e depois as
 * que falharam de vez (o core já as tirou da lista) — a linha fica com o
 * motivo até o próximo clique ou o "Dispensar".
 */
export function resumeRows(items: readonly Interrupted[], failures: ResumeFailures): ResumeRow[] {
  const listed = new Set(items.map(interruptedKey));
  return [
    ...items.map((item) => ({
      item,
      error: failures.get(interruptedKey(item))?.error ?? null,
      listed: true,
    })),
    ...[...failures.entries()]
      .filter(([key]) => !listed.has(key))
      .map(([, f]) => ({ item: f.item, error: f.error, listed: false })),
  ];
}
