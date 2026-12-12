import { describe, expect, test } from "bun:test";

import type { TranscriptEntry } from "./ipc";
import {
  finalText,
  groupSteps,
  stepMatches,
  toolCount,
  toolLabel,
  visibleLines,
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
