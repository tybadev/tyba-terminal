import { describe, expect, test } from "bun:test";
import {
  broadcastLineOnToggle,
  classifyBroadcastInput,
} from "./broadcastInput";

test("ligar a rajada deixa a linha desconhecida (prompt pode ter texto)", () => {
  expect(broadcastLineOnToggle(true)).toEqual({ line: "", known: false });
  expect(broadcastLineOnToggle(false)).toEqual({ line: "", known: true });
});

describe("classifyBroadcastInput", () => {
  test("Enter sozinho é submit da linha", () => {
    expect(classifyBroadcastInput("\r")).toEqual({ kind: "enter" });
    expect(classifyBroadcastInput("\n")).toEqual({ kind: "enter" });
  });

  test("Ctrl-O executa a linha: submit de linha desconhecida", () => {
    expect(classifyBroadcastInput("\x0f")).toEqual({ kind: "run_unknown" });
    expect(classifyBroadcastInput("ls\x0f")).toEqual({ kind: "run_unknown" });
  });

  test("colar com quebra não vai pelo write: vira linhas a confirmar", () => {
    expect(classifyBroadcastInput("rm -rf /tmp/x\r")).toEqual({
      kind: "paste_lines",
      run: ["rm -rf /tmp/x"],
      rest: "",
    });
    expect(classifyBroadcastInput("a\nb\r\nc")).toEqual({
      kind: "paste_lines",
      run: ["a", "b"],
      rest: "c",
    });
  });

  test("bracketed paste com quebra dentro também", () => {
    expect(classifyBroadcastInput("\x1b[200~a\nb\x1b[201~")).toEqual({
      kind: "paste_lines",
      run: ["a"],
      rest: "b",
    });
  });

  test("tecla que a reconstrução não acompanha deixa a linha opaca", () => {
    expect(classifyBroadcastInput("\x1b[A").kind).toBe("opaque");
    expect(classifyBroadcastInput("\t").kind).toBe("opaque");
    expect(classifyBroadcastInput("\x12").kind).toBe("opaque");
    expect(classifyBroadcastInput("\x1b[200~ls\x1b[201~").kind).toBe("opaque");
  });

  test("texto, backspace e Ctrl-C", () => {
    expect(classifyBroadcastInput("ls -la").kind).toBe("text");
    expect(classifyBroadcastInput("\x7f").kind).toBe("backspace");
    expect(classifyBroadcastInput("\x03").kind).toBe("cancel");
  });
});
