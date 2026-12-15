import { describe, expect, test } from "bun:test";
import {
  SIDEBAR_DEFAULT_WIDTH,
  SIDEBAR_MAX_WIDTH,
  SIDEBAR_MIN_WIDTH,
  parseSidebarWidth,
  sidebarDragWidth,
} from "./sidebarWidth";

describe("sidebarDragWidth", () => {
  test("dentro da faixa passa (arredondado)", () => {
    expect(sidebarDragWidth(300)).toBe(300);
    expect(sidebarDragWidth(300.6)).toBe(301);
  });
  test("acima do máximo para no máximo", () => {
    expect(sidebarDragWidth(900)).toBe(SIDEBAR_MAX_WIDTH);
  });
  test("entre o ocultar e o mínimo segura no mínimo", () => {
    expect(sidebarDragWidth(200)).toBe(SIDEBAR_MIN_WIDTH);
    expect(sidebarDragWidth(160)).toBe(SIDEBAR_MIN_WIDTH);
  });
  test("abaixo de 160 oculta", () => {
    expect(sidebarDragWidth(159)).toBeNull();
    expect(sidebarDragWidth(0)).toBeNull();
    expect(sidebarDragWidth(-40)).toBeNull();
    expect(sidebarDragWidth(NaN)).toBeNull();
  });
});

describe("parseSidebarWidth", () => {
  test("sem pref é o padrão", () => {
    expect(parseSidebarWidth(null)).toBe(SIDEBAR_DEFAULT_WIDTH);
    expect(parseSidebarWidth("")).toBe(SIDEBAR_DEFAULT_WIDTH);
    expect(parseSidebarWidth("abc")).toBe(SIDEBAR_DEFAULT_WIDTH);
  });
  test("valor gravado é respeitado e limitado", () => {
    expect(parseSidebarWidth("320")).toBe(320);
    expect(parseSidebarWidth("5000")).toBe(SIDEBAR_MAX_WIDTH);
    expect(parseSidebarWidth("10")).toBe(SIDEBAR_MIN_WIDTH);
  });
});
