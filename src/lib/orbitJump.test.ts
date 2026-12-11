import { describe, expect, test } from "bun:test";

import { canvasOrder, followWire, jumpKey, nextWaiting } from "./orbitJump";

const key = (
  k: string,
  mods: Partial<Record<"metaKey" | "ctrlKey" | "shiftKey" | "altKey", boolean>> = {},
  code?: string,
) => ({
  key: k,
  code: code ?? "",
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...mods,
});

describe("jumpKey (B1)", () => {
  test("mac: ⌘1–⌘9 pulam para o 1º–9º nó", () => {
    expect(jumpKey(key("1", { metaKey: true }, "Digit1"), true)).toEqual({ kind: "node", index: 0 });
    expect(jumpKey(key("9", { metaKey: true }, "Digit9"), true)).toEqual({ kind: "node", index: 8 });
    expect(jumpKey(key("0", { metaKey: true }, "Digit0"), true)).toBeNull();
  });

  test("fora do mac é Ctrl; ⌘ não conta", () => {
    expect(jumpKey(key("3", { ctrlKey: true }), false)).toEqual({ kind: "node", index: 2 });
    expect(jumpKey(key("3", { metaKey: true }), false)).toBeNull();
    expect(jumpKey(key("3", { ctrlKey: true }), true)).toBeNull();
  });

  test("dígito com ⇧ ou ⌥ não é pulo (⌘⇧1 é o Ajustar)", () => {
    expect(jumpKey(key("!", { metaKey: true, shiftKey: true }, "Digit1"), true)).toBeNull();
    expect(jumpKey(key("1", { metaKey: true, altKey: true }, "Digit1"), true)).toBeNull();
  });

  test("teclado sem dígito na tecla de cima (AZERTY) vale pelo código físico", () => {
    expect(jumpKey(key("&", { metaKey: true }, "Digit1"), true)).toEqual({ kind: "node", index: 0 });
  });

  test("⌃⇧A vai ao próximo que precisa de você, em qualquer SO", () => {
    expect(jumpKey(key("A", { ctrlKey: true, shiftKey: true }), true)).toEqual({ kind: "nextWaiting" });
    expect(jumpKey(key("A", { ctrlKey: true, shiftKey: true }), false)).toEqual({ kind: "nextWaiting" });
    expect(jumpKey(key("a", { ctrlKey: true }), true)).toBeNull();
    expect(jumpKey(key("A", { metaKey: true, shiftKey: true }), true)).toBeNull();
  });

  test("⌃⇧L segue o fio", () => {
    expect(jumpKey(key("L", { ctrlKey: true, shiftKey: true }), true)).toEqual({ kind: "followWire" });
    expect(jumpKey(key("L", { ctrlKey: true, shiftKey: true, altKey: true }), true)).toBeNull();
    expect(jumpKey(key("l"), true)).toBeNull();
  });
});

describe("canvasOrder: leitura, de cima para baixo e da esquerda para a direita", () => {
  const at = (id: string, x: number, y: number) => ({ id, position: { x, y } });

  test("linhas de cima primeiro, e na linha da esquerda para a direita", () => {
    expect(canvasOrder([at("c", 0, 400), at("b", 500, 0), at("a", 0, 0)])).toEqual(["a", "b", "c"]);
  });

  test("nós quase na mesma altura contam como a mesma linha", () => {
    expect(canvasOrder([at("b", 400, 0), at("a", 0, 30)])).toEqual(["a", "b"]);
  });

  test("empate exato desempata pelo id: a ordem não depende da lista de entrada", () => {
    expect(canvasOrder([at("y", 0, 0), at("x", 0, 0)])).toEqual(["x", "y"]);
    expect(canvasOrder([at("x", 0, 0), at("y", 0, 0)])).toEqual(["x", "y"]);
  });
});

describe("nextWaiting: circula entre os que precisam de você", () => {
  const order = ["a", "b", "c", "d"];
  const waits = (...ids: string[]) => (id: string) => ids.includes(id);

  test("sem nenhum esperando, nada", () => {
    expect(nextWaiting(order, waits(), "a")).toBeNull();
  });

  test("sem nó selecionado, o primeiro esperando na ordem do canvas", () => {
    expect(nextWaiting(order, waits("c", "b"), null)).toBe("b");
  });

  test("o próximo depois do atual, dando a volta", () => {
    expect(nextWaiting(order, waits("b", "d"), "b")).toBe("d");
    expect(nextWaiting(order, waits("b", "d"), "d")).toBe("b");
    expect(nextWaiting(order, waits("b", "d"), "c")).toBe("d");
  });

  test("um só esperando e já nele: fica nele", () => {
    expect(nextWaiting(order, waits("c"), "c")).toBe("c");
  });
});

describe("followWire: o nó na outra ponta da ligação", () => {
  const order = ["a", "b", "c", "d"];
  const e = (source: string, target: string) => ({ source, target });

  test("sem ligação, nada", () => {
    expect(followWire([e("b", "c")], order, "a", null)).toBeNull();
  });

  test("segue o fio para a frente (a saída) antes de voltar (a entrada)", () => {
    expect(followWire([e("a", "b"), e("b", "c")], order, "b", null)).toBe("c");
    expect(followWire([e("a", "b")], order, "b", null)).toBe("a");
  });

  test("várias saídas: a primeira na ordem do canvas", () => {
    expect(followWire([e("a", "d"), e("a", "c")], order, "a", null)).toBe("c");
  });

  test("não volta para de onde veio quando há outro caminho", () => {
    // a → b → c: chegou em b vindo de a; segue para c.
    expect(followWire([e("a", "b"), e("b", "c")], order, "b", "a")).toBe("c");
    // c ← b ← a, andando para trás: chegou em b vindo de c; vai para a.
    expect(followWire([e("a", "b"), e("b", "c")], order, "b", "c")).toBe("a");
    // Ponta da linha: o único caminho é voltar.
    expect(followWire([e("a", "b")], order, "b", "a")).toBe("a");
  });

  test("ligação repetida ou para si mesmo não conta", () => {
    expect(followWire([e("a", "a"), e("a", "b"), e("a", "b")], order, "a", null)).toBe("b");
  });
});
