import { describe, expect, test } from "bun:test";

import type { TranscriptEntry } from "./ipc";
import {
  finalText,
  testRows,
  groupSteps,
  stepMatches,
  stripSystemReminders,
  TEST_VISIBLE_LINES,
  testTone,
  toolCount,
  toolLabel,
  visibleLines,
  visibleOutput,
} from "./subagentSteps";

let seq = 0;
const e = (kind: TranscriptEntry["kind"], extra: Partial<TranscriptEntry> = {}): TranscriptEntry => ({
  seq: seq++,
  kind,
  text: extra.text ?? "",
  ...extra,
});

describe("groupSteps", () => {
  test("casa cada resultado com a sua chamada, mesmo em paralelo", () => {
    const steps = groupSteps([
      e("user_text", { text: "revise o parser" }),
      e("assistant_text", { text: "Vou ler." }),
      e("tool_use", { tool_name: "Read", tool_use_id: "a", detail: "src/a.rs" }),
      e("tool_use", { tool_name: "Grep", tool_use_id: "b", detail: '"x"' }),
      e("tool_result", { tool_use_id: "b", text: "2 ocorrências" }),
      e("tool_result", { tool_use_id: "a", text: "conteúdo" }),
    ]);
    expect(steps.map((s) => s.kind)).toEqual(["prompt", "say", "tool", "tool"]);
    const [, , read, grep] = steps;
    expect(read.kind === "tool" && read.result?.text).toBe("conteúdo");
    expect(grep.kind === "tool" && grep.result?.text).toBe("2 ocorrências");
  });

  test("sem id, o resultado fecha a última chamada aberta", () => {
    const steps = groupSteps([
      e("tool_use", { tool_name: "Bash" }),
      e("tool_result", { text: "ok" }),
    ]);
    expect(steps).toHaveLength(1);
    expect(steps[0].kind === "tool" && steps[0].result?.text).toBe("ok");
  });

  test("resultado sem a chamada carregada vira passo próprio", () => {
    const steps = groupSteps([e("tool_result", { tool_use_id: "fora", text: "x" })]);
    expect(steps).toHaveLength(1);
    expect(steps[0].kind === "tool" && steps[0].use).toBeNull();
  });

  test("o SubagentHandback vira a fala final e o seu resultado some", () => {
    const steps = groupSteps([
      e("tool_use", { tool_name: "SubagentHandback", tool_use_id: "h", detail: "Pronto." }),
      e("tool_result", { tool_use_id: "h", text: "entregue" }),
    ]);
    expect(steps).toEqual([{ kind: "say", key: expect.any(String), text: "Pronto." }]);
    expect(finalText(steps)).toBe("Pronto.");
  });
});

describe("filtro", () => {
  const steps = groupSteps([
    e("assistant_text", { text: "oi" }),
    e("tool_use", { tool_name: "Bash", tool_use_id: "1" }),
    e("tool_use", { tool_name: "Edit", tool_use_id: "2" }),
    e("tool_use", { tool_name: "Read", tool_use_id: "3" }),
  ]);
  test("Tudo, Só comandos, Só edições", () => {
    expect(steps.filter((s) => stepMatches(s, "all"))).toHaveLength(4);
    expect(steps.filter((s) => stepMatches(s, "commands")).map((s) => s.kind === "tool" && s.use?.tool_name)).toEqual(["Bash"]);
    expect(steps.filter((s) => stepMatches(s, "edits")).map((s) => s.kind === "tool" && s.use?.tool_name)).toEqual(["Edit"]);
    expect(toolCount(steps)).toBe(3);
  });
});

describe("visibleLines", () => {
  const lines = Array.from({ length: 10 }, (_, i) => `l${i + 1}`);
  test("saída: últimas 6 e o resto contado", () => {
    expect(visibleLines(lines, 10, "tail")).toEqual({
      shown: ["l5", "l6", "l7", "l8", "l9", "l10"],
      hidden: 4,
    });
  });
  test("diff: primeiras 6", () => {
    expect(visibleLines(lines, 10, "head").shown[0]).toBe("l1");
  });
  test("conta também o que o core não guardou", () => {
    expect(visibleLines(lines, 450, "tail").hidden).toBe(444);
  });
  test("até 6 linhas, nada escondido", () => {
    expect(visibleLines(lines.slice(0, 6), 6, "tail")).toEqual({ shown: lines.slice(0, 6), hidden: 0 });
  });
});

test("toolLabel segue o Claude: Edit aparece como Update", () => {
  expect(toolLabel("Edit")).toBe("Update");
  expect(toolLabel("Bash")).toBe("Bash");
});

describe("relatório de subagente", () => {
  test("vira passo próprio, com o nome de quem devolveu, e não prompt", () => {
    const steps = groupSteps([
      e("user_text", { text: "build the report" }),
      e("user_text", {
        text: "numbers match",
        report: { agent_id: "a2222222222222222", name: "check the numbers" },
      }),
      e("user_text", { text: "done", report: { agent_id: null, name: null } }),
    ]);
    expect(steps).toEqual([
      { kind: "prompt", key: expect.any(String), text: "build the report" },
      { kind: "report", key: expect.any(String), text: "numbers match", from: "check the numbers" },
      { kind: "report", key: expect.any(String), text: "done", from: null },
    ]);
    expect(stepMatches(steps[1], "commands")).toBe(false);
  });

  // O aviso de fim como o core manda: sem duração, o campo não vem.
  const end = (agent_id: string | null, name: string, status: string, duration_ms?: number) =>
    e("user_text", {
      text: `Agent "${name}" finished · ${status}`,
      report: { agent_id, name, kind: "finished", status, ...(duration_ms != null && { duration_ms }) },
    });

  test("aviso de fim de quem entregou relatório vira selo no cartão, nas duas ordens", () => {
    const steps = groupSteps([
      e("user_text", { text: "two endpoints", report: { agent_id: "a1", name: "document webhooks" } }),
      end("a1", "document webhooks", "completed", 92_000),
      end("a2", "map retry policy", "completed", 48_000),
      e("user_text", { text: "three retries", report: { agent_id: "a2", name: "map retry policy" } }),
    ]);
    expect(steps).toEqual([
      { kind: "report", key: expect.any(String), text: "two endpoints", from: "document webhooks", end: { state: "done", durationMs: 92_000 } },
      { kind: "report", key: expect.any(String), text: "three retries", from: "map retry policy", end: { state: "done", durationMs: 48_000 } },
    ]);
  });

  test("aviso de fim sem relatório vira uma linha, com o estado", () => {
    const steps = groupSteps([
      end("a3", "list signing keys", "completed", 31_000),
      end("a4", "audit rate limits", "killed"),
      end(null, "check headers", "failed"),
      end("a5", "wait for approval", "blocked"),
    ]);
    expect(steps).toEqual([
      { kind: "child_end", key: expect.any(String), from: "list signing keys", end: { state: "done", durationMs: 31_000 } },
      { kind: "child_end", key: expect.any(String), from: "audit rate limits", end: { state: "stopped", durationMs: null } },
      { kind: "child_end", key: expect.any(String), from: "check headers", end: { state: "failed", durationMs: null } },
      { kind: "child_end", key: expect.any(String), from: "wait for approval", end: { state: "blocked", durationMs: null } },
    ]);
    expect(stepMatches(steps[0], "edits")).toBe(false);
  });

  // O aviso de fim de quem não entregou por handback: o texto é o relatório.
  const endReport = (agent_id: string | null, name: string, status: string, text: string, duration_ms?: number) =>
    e("user_text", {
      text,
      report: { agent_id, name, kind: "finished_report", status, ...(duration_ms != null && { duration_ms }) },
    });

  test("filho sem handback: o aviso com o relatório vira um cartão com selo", () => {
    const steps = groupSteps([
      endReport("b1", "check totals", "failed", "totals do not match", 17_000),
      endReport(null, "count rows", "completed", "42 rows"),
    ]);
    expect(steps).toEqual([
      { kind: "report", key: expect.any(String), text: "totals do not match", from: "check totals", end: { state: "failed", durationMs: 17_000 } },
      { kind: "report", key: expect.any(String), text: "42 rows", from: "count rows", end: { state: "done", durationMs: null } },
    ]);
  });

  test("avisos repetidos do mesmo filho: uma linha só, o último vence", () => {
    const steps = groupSteps([
      end("c1", "warm the cache", "completed", 31_000),
      end("c2", "audit rate limits", "completed", 12_000),
      end("c1", "warm the cache", "killed", 44_000),
    ]);
    expect(steps).toEqual([
      { kind: "child_end", key: expect.any(String), from: "warm the cache", end: { state: "stopped", durationMs: 44_000 } },
      { kind: "child_end", key: expect.any(String), from: "audit rate limits", end: { state: "done", durationMs: 12_000 } },
    ]);
  });

  test("avisos repetidos do mesmo filho, com relatório: um cartão só", () => {
    const steps = groupSteps([
      // Dois avisos com relatório: fica o último.
      endReport("d1", "check totals", "completed", "first pass", 10_000),
      endReport("d1", "check totals", "completed", "second pass", 25_000),
      // Aviso seco antes e depois do aviso com relatório.
      end("d2", "count rows", "completed", 5_000),
      endReport("d2", "count rows", "completed", "42 rows", 8_000),
      end("d2", "count rows", "failed", 9_000),
      // Handback e dois avisos secos.
      e("user_text", { text: "two endpoints", report: { agent_id: "d3", name: "list endpoints" } }),
      end("d3", "list endpoints", "completed", 60_000),
      end("d3", "list endpoints", "completed", 61_000),
      // Filho diferente, mesmo nome: não se funde.
      end("d4", "count rows", "completed", 3_000),
    ]);
    expect(steps).toEqual([
      { kind: "report", key: expect.any(String), text: "second pass", from: "check totals", end: { state: "done", durationMs: 25_000 } },
      { kind: "report", key: expect.any(String), text: "42 rows", from: "count rows", end: { state: "failed", durationMs: 9_000 } },
      { kind: "report", key: expect.any(String), text: "two endpoints", from: "list endpoints", end: { state: "done", durationMs: 61_000 } },
      { kind: "child_end", key: expect.any(String), from: "count rows", end: { state: "done", durationMs: 3_000 } },
    ]);
  });

  test("relatório por handback não é trocado por aviso posterior com outro relatório", () => {
    const steps = groupSteps([
      e("user_text", { text: "two endpoints", report: { agent_id: "f1", name: "list endpoints" } }),
      endReport("f1", "list endpoints", "completed", "also a third one", 70_000),
    ]);
    expect(steps.map((s) => s.kind === "report" && [s.text, s.end?.state])).toEqual([
      ["two endpoints", undefined],
      ["also a third one", "done"],
    ]);
  });

  test("aviso sem `kind` (status que o core não conhece) segue como relatório, com o texto inteiro", () => {
    const steps = groupSteps([
      e("user_text", {
        text: 'Agent "sync fixtures" finished · paused',
        report: { agent_id: "a6", name: "sync fixtures", status: "paused", duration_ms: 9_000 },
      }),
      e("user_text", {
        text: 'Agent "check totals" finished · paused\n\ntotals do not match',
        report: { agent_id: "a7", name: "check totals", status: "paused" },
      }),
    ]);
    expect(steps).toEqual([
      { kind: "report", key: expect.any(String), text: 'Agent "sync fixtures" finished · paused', from: "sync fixtures" },
      { kind: "report", key: expect.any(String), text: 'Agent "check totals" finished · paused\n\ntotals do not match', from: "check totals" },
    ]);
  });
});

describe("system-reminder", () => {
  test("sai do texto do prompt e da fala", () => {
    expect(
      stripSystemReminders("<system-reminder>\nuse a ferramenta X\n</system-reminder>\nrevise o parser"),
    ).toBe("revise o parser");
  });
  test("passo que fica vazio não aparece", () => {
    const steps = groupSteps([
      e("user_text", { text: "faça Y<system-reminder>a</system-reminder>" }),
      e("user_text", { text: "<system-reminder>só isso</system-reminder>" }),
      e("assistant_text", { text: " <system-reminder>b</system-reminder> " }),
    ]);
    expect(steps).toEqual([{ kind: "prompt", key: expect.any(String), text: "faça Y" }]);
  });
});

describe("saída de teste", () => {
  test("marcas de cada runner", () => {
    const pass = [
      "✔ soma dois números (1.2ms)",
      "  ✓ renders (3 ms)",
      "ok 1 - soma",
      "(pass) parser > lê vazio [0.10ms]",
      "PASS src/a.test.ts",
      "test parser::reads_empty ... ok",
      "tests/test_a.py::test_soma PASSED   [ 50%]",
    ];
    const fail = [
      "✖ divide por zero (0.8ms)",
      "  ✕ renders",
      "× falha no vitest",
      "not ok 2 - divide",
      "(fail) parser > lê lixo",
      "FAIL src/b.test.ts",
      "test parser::reads_junk ... FAILED",
      "tests/test_a.py::test_div FAILED   [100%]",
      "FAILED tests/test_a.py::test_div - ZeroDivisionError",
    ];
    for (const l of pass) expect([l, testTone(l)]).toEqual([l, "pass"]);
    for (const l of fail) expect([l, testTone(l)]).toEqual([l, "fail"]);
    for (const l of ["ℹ pass 11", "test result: ok. 3 passed", "all ok", "...F.."])
      expect(testTone(l)).toBeNull();
  });

  test("node --test: os testes e o resumo, não só o resumo", () => {
    const tests = Array.from({ length: 11 }, (_, i) => `✔ produto ${i + 1} (1.${i}ms)`);
    const summary = [
      "ℹ tests 11",
      "ℹ suites 0",
      "ℹ pass 11",
      "ℹ fail 0",
      "ℹ cancelled 0",
      "ℹ skipped 0",
      "ℹ todo 0",
      "ℹ duration_ms 97.59",
    ];
    const all = [...tests, ...summary];
    const v = visibleOutput(all, all.length);
    expect(v.test).toBe(true);
    expect(v.shown).toEqual(all);
    expect(v.hidden).toBe(0);
  });

  test("muitos testes: falhas primeiro, até o teto, resto contado", () => {
    const tests = Array.from({ length: 30 }, (_, i) => `ok ${i + 1} - caso ${i + 1}`);
    tests[24] = "not ok 25 - caso 25";
    const all = ["TAP version 13", ...tests, "# pass 29", "# fail 1"];
    const v = visibleOutput(all, all.length);
    expect(v.shown).toHaveLength(TEST_VISIBLE_LINES);
    expect(v.shown[0]).toBe("not ok 25 - caso 25");
    expect(v.shown.slice(-2)).toEqual(["# pass 29", "# fail 1"]);
    expect(v.hidden).toBe(all.length - TEST_VISIBLE_LINES);
  });

  test("saída que não é de teste continua a cauda de 6", () => {
    const lines = Array.from({ length: 10 }, (_, i) => `l${i + 1}`);
    expect(visibleOutput(lines, 10)).toEqual({ ...visibleLines(lines, 10, "tail"), test: false });
  });
});

describe("testRows", () => {
  const g = (name: string, failed: number) => ({
    name,
    failed,
    passed: 3 - failed,
    total: 3,
    failures: [],
  });
  const report = (groups: ReturnType<typeof g>[]) => ({
    runner: "vitest",
    total: groups.length * 3,
    passed: 0,
    failed: 0,
    groups_total: groups.length,
    groups,
  });

  test("tudo verde mostra 3 e recolhe o resto", () => {
    const r = testRows(report(["a", "b", "c", "d", "e"].map((n) => g(n, 0))), false);
    expect(r.failing).toEqual([]);
    expect(r.greenShown.map((x) => x.name)).toEqual(["a", "b", "c"]);
    expect(r.greenHidden).toBe(2);
  });

  test("com falha mostra as falhas e 1 verde", () => {
    const r = testRows(report([g("x", 2), g("a", 0), g("b", 0), g("c", 0)]), false);
    expect(r.failing.map((x) => x.name)).toEqual(["x"]);
    expect(r.greenShown.map((x) => x.name)).toEqual(["a"]);
    expect(r.greenHidden).toBe(2);
  });

  test("falha sem arquivo (grupo sem nome) fica entre as falhas", () => {
    const r = testRows(report([g("", 1), g("a", 0)]), false);
    expect(r.failing.map((x) => x.name)).toEqual([""]);
    expect(r.greenShown.map((x) => x.name)).toEqual(["a"]);
  });

  test("aberto mostra todos", () => {
    const r = testRows(report([g("x", 1), g("a", 0), g("b", 0)]), true);
    expect(r.greenShown).toHaveLength(2);
    expect(r.greenHidden).toBe(0);
  });
});
