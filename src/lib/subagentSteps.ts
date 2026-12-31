import type { EntryReport, TestReport, TranscriptEntry } from "./ipc";

/**
 * O transcript de um subagente em passos, no desenho do Claude: a chamada
 * (`⏺ Ferramenta(argumento)`) junto do seu resultado (`⎿`). O core manda as
 * duas metades separadas; aqui só se casam para desenhar.
 */
export type SubagentStep =
  | { kind: "prompt"; key: string; text: string }
  /** Relatório devolvido por um subagente que este abriu. `end` é o aviso de
   * fim do mesmo filho, que vira selo no cartão em vez de passo próprio. */
  | { kind: "report"; key: string; text: string; from: string | null; end?: ChildEnd }
  /** Aviso de fim de um filho que não entregou relatório: uma linha. */
  | { kind: "child_end"; key: string; from: string | null; end: ChildEnd }
  | { kind: "say"; key: string; text: string }
  | {
      kind: "tool";
      key: string;
      use: TranscriptEntry | null;
      result: TranscriptEntry | null;
    };

/** Como um filho terminou e quanto rodou. */
export type ChildEnd = {
  state: "done" | "failed" | "stopped" | "blocked";
  durationMs: number | null;
};

function childEnd(notice: EntryReport): ChildEnd {
  // O core só marca `kind` com um dos quatro `<status>` que
  // conhece; `killed` (e o que escapar disso) conta como interrompido.
  const state =
    notice.status === "completed"
      ? "done"
      : notice.status === "failed"
        ? "failed"
        : notice.status === "blocked"
          ? "blocked"
          : "stopped";
  return { state, durationMs: notice.duration_ms ?? null };
}

export type StepFilter = "all" | "commands" | "edits";

/** Quantas linhas de saída e de diff ficam à vista antes do "+ N linhas". */
export const VISIBLE_LINES = 6;

const COMMAND_TOOLS = new Set(["Bash", "PowerShell"]);
export const EDIT_TOOLS = new Set(["Edit", "MultiEdit", "Write", "NotebookEdit"]);

export function groupSteps(entries: TranscriptEntry[]): SubagentStep[] {
  const steps: SubagentStep[] = [];
  const open = new Map<string, Extract<SubagentStep, { kind: "tool" }>>();
  const handbacks = new Set<string>();
  type Report = Extract<SubagentStep, { kind: "report" }>;
  type Line = Extract<SubagentStep, { kind: "child_end" }>;
  // Por filho (`agent_id`): o último cartão de relatório, se ele veio do
  // próprio aviso de fim (filho sem handback), e a linha de fim à espera.
  const reports = new Map<string, Report>();
  const fromNotice = new Set<Report>();
  const lines = new Map<string, Line>();
  let lastOpen: Extract<SubagentStep, { kind: "tool" }> | null = null;
  for (const e of entries) {
    const key = String(e.seq);
    if (e.kind === "user_text" || e.kind === "assistant_text") {
      const text = stripSystemReminders(e.text);
      if (!text) continue;
      if (e.kind === "user_text" && e.report) {
        const { agent_id: id, kind, name } = e.report;
        const end = kind ? childEnd(e.report) : undefined;
        const report = id ? reports.get(id) : undefined;
        const line = id ? lines.get(id) : undefined;
        if (kind === "finished") {
          // Aviso repetido do mesmo filho: um selo, uma linha; o último vence.
          if (report) report.end = end;
          else if (line) line.end = end!;
          else {
            const step: Line = { kind: "child_end", key, from: name, end: end! };
            steps.push(step);
            if (id) lines.set(id, step);
          }
        } else if (kind && report && fromNotice.has(report)) {
          // Outro aviso com relatório do mesmo filho: o cartão é um só.
          report.text = text;
          report.end = end;
        } else {
          const step: Report = { kind: "report", key, text, from: name };
          if (end) {
            step.end = end;
            fromNotice.add(step);
          }
          // O aviso de fim chegou antes do relatório: a linha vira o selo.
          if (id && line) {
            step.end ??= line.end;
            steps.splice(steps.indexOf(line), 1);
            lines.delete(id);
          }
          steps.push(step);
          if (id) reports.set(id, step);
        }
      }
      else steps.push({ kind: e.kind === "user_text" ? "prompt" : "say", key, text });
    } else if (e.kind === "tool_use") {
      // O relatório do SubagentHandback é a fala final, não uma ferramenta.
      if (e.tool_name === "SubagentHandback" && e.detail) {
        const text = stripSystemReminders(e.detail);
        if (text) steps.push({ kind: "say", key, text });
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

/**
 * Tira os blocos `<system-reminder>` que o Claude Code injeta no texto do
 * subagente: não são do dono nem do claude principal.
 */
export function stripSystemReminders(text: string): string {
  return text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "").trim();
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

/** Teto de linhas à vista quando a saída é de teste. */
export const TEST_VISIBLE_LINES = 20;
/** Quantas linhas de resumo (depois do último resultado) entram no teto. */
const TEST_SUMMARY_LINES = 8;

const TEST_PASS = [
  /^(✔|✓|√)\s/, // node, jest, vitest, bun antigo
  /^ok \d+\b/, // TAP
  /^\(pass\)\s/, // bun
  /^PASS\s/, // jest
  /^test \S.* \.\.\. ok$/, // cargo
  /::\S+ PASSED\b/, // pytest -v
];
const TEST_FAIL = [
  /^(✖|✗|✕|×)\s/,
  /^not ok \d+\b/,
  /^\(fail\)\s/,
  /^FAIL\s/,
  /^test \S.* \.\.\. FAILED$/,
  /::\S+ FAILED\b/,
  /^FAILED \S+::/, // resumo curto do pytest
];

/** Se a linha é resultado de um teste: passou, falhou ou nenhum dos dois. */
export function testTone(line: string): "pass" | "fail" | null {
  const t = line.trim();
  if (TEST_FAIL.some((r) => r.test(t))) return "fail";
  if (TEST_PASS.some((r) => r.test(t))) return "pass";
  return null;
}

/**
 * O que fica à vista da saída de um comando. Saída de teste mostra os
 * resultados (falhas primeiro quando não cabem todos) e o resumo que vem
 * depois deles, até `TEST_VISIBLE_LINES`; qualquer outra, a cauda de sempre.
 */
export function visibleOutput(
  lines: string[],
  total: number,
): { shown: string[]; hidden: number; test: boolean } {
  const tones = lines.map(testTone);
  let last = tones.length - 1;
  while (last >= 0 && tones[last] === null) last--;
  if (last < 0) return { ...visibleLines(lines, total, "tail"), test: false };
  const summary = lines
    .slice(last + 1)
    .filter((l) => l.trim())
    .slice(-TEST_SUMMARY_LINES);
  const budget = TEST_VISIBLE_LINES - summary.length;
  let results = lines.filter((_, i) => tones[i] !== null);
  if (results.length > budget) {
    const fails = results.filter((l) => testTone(l) === "fail");
    const passes = results.filter((l) => testTone(l) === "pass");
    results = [...fails, ...passes].slice(0, budget);
  }
  const shown = [...results, ...summary];
  return { shown, hidden: Math.max(total, lines.length) - shown.length, test: true };
}

/** Quais grupos da lista de testes aparecem (quadro `TestesNoSubagente`):
 * todos os com falha, e dos verdes 3 quando tudo passou ou 1 quando há
 * falha; aberto, todos. */
export function testRows(report: TestReport, open: boolean) {
  const failing = report.groups.filter((g) => g.failed > 0);
  const green = report.groups.filter((g) => g.failed === 0);
  const greenShown = open ? green : green.slice(0, failing.length ? 1 : 3);
  return { failing, greenShown, greenHidden: green.length - greenShown.length };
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
