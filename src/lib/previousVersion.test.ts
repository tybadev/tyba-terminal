import { describe, expect, it } from "bun:test";

import { exitedBar } from "./previousVersion";

describe("exitedBar", () => {
  it("a aba que segue numa versão anterior mostra a faixa dela, não o Retomar", () => {
    expect(exitedBar(true, { resume: true })).toEqual({ kind: "previous" });
    expect(exitedBar(true, null, true)).toEqual({ kind: "previous" });
  });

  it("sem versão anterior, a faixa de sempre (ou nenhuma)", () => {
    expect(exitedBar(false, { resume: true }, true)).toEqual({
      kind: "exited",
      notice: { resume: true },
    });
    expect(exitedBar(false, null)).toBeNull();
  });

  it("a aba aberta em outro TYBA mostra a faixa dela, sem Retomar nem Abrir shell", () => {
    expect(exitedBar(false, { resume: true }, true, true)).toEqual({
      kind: "elsewhere",
    });
    expect(exitedBar(true, null, false, true)).toEqual({ kind: "elsewhere" });
  });

  it("o shell que acabou sem fechar a aba oferece abrir um shell novo", () => {
    expect(exitedBar(false, null, true)).toEqual({ kind: "reopen" });
  });
});
