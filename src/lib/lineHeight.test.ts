import { describe, expect, test } from "bun:test";
import { parseLineHeightPref } from "./lineHeight";

describe("parseLineHeightPref", () => {
  test("lê a porcentagem do config como fator", () => {
    expect(parseLineHeightPref("100")).toBe(1);
    expect(parseLineHeightPref("120")).toBe(1.2);
    expect(parseLineHeightPref("160")).toBe(1.6);
  });

  test("fora da faixa, vazio ou lixo não vale", () => {
    expect(parseLineHeightPref("99")).toBeNull();
    expect(parseLineHeightPref("161")).toBeNull();
    expect(parseLineHeightPref("1.2")).toBeNull();
    expect(parseLineHeightPref(null)).toBeNull();
    expect(parseLineHeightPref("abc")).toBeNull();
  });
});
