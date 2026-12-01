import { describe, expect, it } from "bun:test";

import { exitedBar } from "./previousVersion";

describe("exitedBar", () => {
  it("a aba que segue numa versão anterior mostra a faixa dela, não o Retomar", () => {
    expect(exitedBar(true, { resume: true })).toEqual({ kind: "previous" });
    expect(exitedBar(true, null)).toEqual({ kind: "previous" });
  });

  it("sem versão anterior, a faixa de sempre (ou nenhuma)", () => {
    expect(exitedBar(false, { resume: true })).toEqual({
      kind: "exited",
      notice: { resume: true },
    });
    expect(exitedBar(false, null)).toBeNull();
  });
});
