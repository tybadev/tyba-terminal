import { describe, expect, test } from "bun:test";

import { ColorQueryTerminators, colorQueryReply } from "./colorQueryReply";

const LIGHT = { foreground: "#121218", background: "#ffffff" };
const DARK = { foreground: "#f5f5f6", background: "#1e1f29" };

const reply = (
  ident: number,
  colors: { foreground?: string; background?: string },
  terminator: "bel" | "st" = "st",
  data = "?",
) => colorQueryReply({ ident, data, colors, terminator });

describe("colorQueryReply", () => {
  test("tema claro: fundo branco, frente escura", () => {
    expect(reply(11, LIGHT)).toBe("\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
    expect(reply(10, LIGHT)).toBe("\x1b]10;rgb:1212/1212/1818\x1b\\");
  });

  test("tema escuro: fundo escuro, frente clara", () => {
    expect(reply(11, DARK)).toBe("\x1b]11;rgb:1e1e/1f1f/2929\x1b\\");
    expect(reply(10, DARK)).toBe("\x1b]10;rgb:f5f5/f5f5/f6f6\x1b\\");
  });

  test("#rgb e #rrggbb dão a mesma cor", () => {
    expect(reply(11, { background: "#fff" })).toBe(reply(11, { background: "#ffffff" }));
    expect(reply(11, { background: "#0a0" })).toBe("\x1b]11;rgb:0000/aaaa/0000\x1b\\");
  });

  test("fecha com o terminador da consulta: BEL ou ST", () => {
    expect(reply(11, LIGHT, "bel")).toBe("\x1b]11;rgb:ffff/ffff/ffff\x07");
    expect(reply(11, LIGHT, "st")).toBe("\x1b]11;rgb:ffff/ffff/ffff\x1b\\");
  });

  test("o resto fica com o xterm", () => {
    expect(reply(12, LIGHT)).toBeNull();
    expect(reply(4, LIGHT, "st", "1;?")).toBeNull();
    expect(reply(10, LIGHT, "st", "?;?")).toBeNull();
    expect(reply(11, LIGHT, "st", "#000000")).toBeNull();
    expect(reply(11, { background: "oklch(0.5 0 0)" })).toBeNull();
    expect(reply(11, {})).toBeNull();
  });
});

describe("ColorQueryTerminators", () => {
  const bytes = (s: string) => new TextEncoder().encode(s);

  test("anota BEL e ST na ordem da saída", () => {
    const t = new ColorQueryTerminators();
    t.feed(bytes("a\x1b]11;?\x07b\x1b]10;?\x1b\\c"));
    expect(t.next()).toBe("bel");
    expect(t.next()).toBe("st");
  });

  test("consulta partida entre chunks", () => {
    const t = new ColorQueryTerminators();
    t.feed(bytes("x\x1b]1"));
    t.feed(bytes("1;"));
    t.feed(bytes("?"));
    t.feed(bytes("\x07"));
    expect(t.next()).toBe("bel");
  });

  test("ignora o que não é consulta de 10/11", () => {
    const t = new ColorQueryTerminators();
    t.feed(bytes("\x1b]12;?\x07\x1b]11;#fff\x07\x1b]11;?;?\x07\x1b]4;1;?\x07"));
    expect(t.next()).toBe("st"); // fila vazia: o padrão do xterm
  });

  test("ESC no meio recomeça a busca", () => {
    const t = new ColorQueryTerminators();
    t.feed(bytes("\x1b]1\x1b]11;?\x07"));
    expect(t.next()).toBe("bel");
  });
});
