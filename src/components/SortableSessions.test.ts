import { describe, expect, test } from "bun:test";

import { sessionMoveOf } from "./SortableSessions";

describe("sessionMoveOf", () => {
  const ids = ["a", "b", "c"];

  test("descendo, cai depois do alvo", () => {
    expect(sessionMoveOf(ids, "a", "c")).toEqual({ id: "a", anchor: "c", after: true });
  });

  test("subindo, cai antes do alvo", () => {
    expect(sessionMoveOf(ids, "c", "a")).toEqual({ id: "c", anchor: "a", after: false });
  });

  test("sobre ela mesma ou fora da lista, nada muda", () => {
    expect(sessionMoveOf(ids, "b", "b")).toBeNull();
    expect(sessionMoveOf(ids, "x", "a")).toBeNull();
  });
});
