import { describe, expect, test } from "bun:test";

import { saveTimer } from "./saveTimer";

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

describe("timer do salvar", () => {
  test("roda uma vez, com o último marcado", async () => {
    const t = saveTimer();
    const ran: string[] = [];
    t.schedule(() => ran.push("velho"), 5);
    t.schedule(() => ran.push("novo"), 5);
    expect(t.pending).toBe(true);
    await wait(20);
    expect(ran).toEqual(["novo"]);
    expect(t.pending).toBe(false);
  });

  test("o flush cancela: nenhum salvar chega depois da escolha", async () => {
    const t = saveTimer();
    const order: string[] = [];
    t.schedule(() => order.push("salvar atrasado"), 5);
    // flush: cancela o marcado, grava já e só então escolhe.
    t.cancel();
    order.push("flush", "resolve");
    await wait(20);
    expect(order).toEqual(["flush", "resolve"]);
    expect(t.pending).toBe(false);
  });
});
