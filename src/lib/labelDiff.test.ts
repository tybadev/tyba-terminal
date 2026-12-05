import { describe, expect, test } from "bun:test";
import { changedLabels } from "./labelDiff";

describe("changedLabels", () => {
  test("manda só o que mudou e esquece a sessão que saiu", () => {
    const sent = new Map<string, string>();
    expect(changedLabels(new Map([["a", "zsh"], ["b", "api"]]), sent)).toEqual([
      ["a", "zsh"],
      ["b", "api"],
    ]);
    expect(changedLabels(new Map([["a", "zsh"], ["b", "api"]]), sent)).toEqual([]);
    expect(changedLabels(new Map([["a", "tyba-terminal"]]), sent)).toEqual([
      ["a", "tyba-terminal"],
    ]);
    expect([...sent.keys()]).toEqual(["a"]);
    // A que saiu e voltou (reaberta no mesmo id) manda de novo.
    expect(changedLabels(new Map([["a", "tyba-terminal"], ["b", "api"]]), sent)).toEqual([
      ["b", "api"],
    ]);
  });
});
