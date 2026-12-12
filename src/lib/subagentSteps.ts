import type { TranscriptEntry } from "./ipc";

/**
 * O transcript de um subagente em passos, no desenho do Claude: a chamada
 * (`⏺ Ferramenta(argumento)`) junto do seu resultado (`⎿`). O core manda as
 * duas metades separadas; aqui só se casam para desenhar.
 */
export type SubagentStep =
  | { kind: "prompt"; key: string; text: string }
  | { kind: "say"; key: string; text: string }
  | {
      kind: "tool";
      key: string;
      use: TranscriptEntry | null;
      result: TranscriptEntry | null;
    };

export type StepFilter = "all" | "commands" | "edits";

/** Quantas linhas de saída e de diff ficam à vista antes do "+ N linhas". */
export const VISIBLE_LINES = 6;

const COMMAND_TOOLS = new Set(["Bash", "PowerShell"]);
export const EDIT_TOOLS = new Set(["Edit", "MultiEdit", "Write", "NotebookEdit"]);

export function groupSteps(entries: TranscriptEntry[]): SubagentStep[] {
  const steps: SubagentStep[] = [];
  const open = new Map<string, Extract<SubagentStep, { kind: "tool" }>>();
  const handbacks = new Set<string>();
  let lastOpen: Extract<SubagentStep, { kind: "tool" }> | null = null;
  for (const e of entries) {
    const key = String(e.seq);
    if (e.kind === "user_text") steps.push({ kind: "prompt", key, text: e.text });
    else if (e.kind === "assistant_text") steps.push({ kind: "say", key, text: e.text });
    else if (e.kind === "tool_use") {
      // O relatório do SubagentHandback é a fala final, não uma ferramenta.
      if (e.tool_name === "SubagentHandback" && e.detail) {
        steps.push({ kind: "say", key, text: e.detail });
        if (e.tool_use_id) handbacks.add(e.tool_use_id);
        continue;
      }
      const step = { kind: "tool" as const, key, use: e, result: null };
      steps.push(step);
      if (e.tool_use_id) open.set(e.tool_use_id, step);
      lastOpen = step;
    } else {
      const byId = e.tool_use_id ? open.get(e.tool_use_id) : undefined;
      const target = byId ?? (!e.tool_use_id && lastOpen?.result === null ? lastOpen : null);
      if (target && target.result === null) {
        target.result = e;
        if (e.tool_use_id) open.delete(e.tool_use_id);
      } else if (!(e.tool_use_id && handbacks.has(e.tool_use_id))) {
        // Resultado cuja chamada ficou fora da janela carregada.
        steps.push({ kind: "tool", key, use: null, result: e });
      }
    }
  }
  return steps;
}

export function stepMatches(step: SubagentStep, filter: StepFilter): boolean {
  if (filter === "all") return true;
  if (step.kind !== "tool") return false;
  const name = step.use?.tool_name ?? "";
  return filter === "commands" ? COMMAND_TOOLS.has(name) : EDIT_TOOLS.has(name);
}

/** O nome que o Claude mostra: o Edit aparece como "Update". */
export function toolLabel(name: string | null | undefined): string {
  if (name === "Edit" || name === "MultiEdit") return "Update";
  return name || "?";
}

/**
 * O que fica à vista de uma lista de linhas. A saída mostra a cauda (o fim é
 * o que importa num comando); o diff, o começo. `hidden` é quantas linhas o
 * "+ N linhas" esconde, contando as que o core não guardou.
 */
export function visibleLines(
  lines: string[],
  total: number,
  from: "head" | "tail",
): { shown: string[]; hidden: number } {
  if (total <= VISIBLE_LINES && lines.length <= VISIBLE_LINES)
    return { shown: lines, hidden: 0 };
  const shown =
    from === "tail" ? lines.slice(-VISIBLE_LINES) : lines.slice(0, VISIBLE_LINES);
  return { shown, hidden: Math.max(total, lines.length) - shown.length };
}

/** Texto para "Copiar resultado": a última fala do subagente. */
export function finalText(steps: SubagentStep[]): string | null {
  for (let i = steps.length - 1; i >= 0; i--) {
    const s = steps[i];
    if (s.kind === "say") return s.text;
  }
  return null;
}

export function toolCount(steps: SubagentStep[]): number {
  return steps.filter((s) => s.kind === "tool" && s.use).length;
}
