import { describe, expect, test } from "bun:test";

import type { WindowsView } from "./ipc";
import {
  headerWindowName,
  isSeparate,
  moveTargets,
  otherWindowName,
  sessionCountForPrompt,
  windowName,
  windowWorkspaces,
} from "./windowsView";

const view = (over: Partial<WindowsView> = {}): WindowsView => ({
  id: "main",
  name: "Janela 1",
  show_name: true,
  number: 1,
  renamed: false,
  sessions: ["a", "b"],
  windows: [
    { id: "main", name: "Janela 1", sessions: 2 },
    { id: "tyba-2", name: "Janela 2", sessions: 1 },
    { id: "tyba-3", name: "Janela 3", sessions: 0 },
  ],
  owners: { a: "main", b: "main", c: "tyba-2" },
  separate: true,
  ...over,
});

const ws = [{ id: "a" }, { id: "b" }, { id: "c" }];

describe("isSeparate", () => {
  test("só com a flag do core e a janela na conta", () => {
    expect(isSeparate(null)).toBe(false);
    expect(isSeparate(view({ separate: false }))).toBe(false);
    expect(isSeparate(view({ name: null }))).toBe(false);
    expect(isSeparate(view())).toBe(true);
  });
});

describe("windowWorkspaces", () => {
  test("separada: só as desta janela", () => {
    expect(windowWorkspaces(ws, view()).map((w) => w.id)).toEqual(["a", "b"]);
  });

  test("desligada, sem vista ou fora da conta: todas, como antes", () => {
    expect(windowWorkspaces(ws, null)).toBe(ws);
    expect(windowWorkspaces(ws, view({ separate: false }))).toBe(ws);
    expect(windowWorkspaces(ws, view({ name: null }))).toBe(ws);
  });

  test("a janela vazia não lista nada", () => {
    expect(windowWorkspaces(ws, view({ sessions: [] }))).toEqual([]);
  });
});

describe("headerWindowName", () => {
  test("com 2+ janelas mostra o nome", () => {
    expect(headerWindowName(view())).toBe("Janela 1");
  });

  test("uma janela só ou desligada: nada muda", () => {
    expect(headerWindowName(view({ show_name: false }))).toBeNull();
    expect(headerWindowName(view({ separate: false }))).toBeNull();
    expect(headerWindowName(null)).toBeNull();
  });
});

describe("otherWindowName", () => {
  test("a sessão de outra janela leva o nome dela", () => {
    expect(otherWindowName(view(), "c")).toBe("Janela 2");
  });

  test("desta janela, sem dono ou desligada: nada", () => {
    expect(otherWindowName(view(), "a")).toBeNull();
    expect(otherWindowName(view(), "zz")).toBeNull();
    expect(otherWindowName(view({ separate: false }), "c")).toBeNull();
  });
});

describe("moveTargets", () => {
  test("as abertas menos a dona, com a contagem", () => {
    expect(moveTargets(view(), "a")).toEqual([
      { id: "tyba-2", name: "Janela 2", sessions: 1 },
      { id: "tyba-3", name: "Janela 3", sessions: 0 },
    ]);
  });

  test("a sessão de outra janela (a busca) tira a dona dela, não esta", () => {
    expect(moveTargets(view(), "c").map((w) => w.id)).toEqual(["main", "tyba-3"]);
  });

  test("desligada: nada a mover", () => {
    expect(moveTargets(view({ separate: false }), "a")).toEqual([]);
  });
});

describe("windowName", () => {
  test("acha pelo id", () => {
    expect(windowName(view(), "tyba-3")).toBe("Janela 3");
    expect(windowName(view(), "nada")).toBeNull();
    expect(windowName(null, "main")).toBeNull();
  });
});

describe("sessionCountForPrompt", () => {
  test("separada: a janela nova vazia pede o seletor mesmo com sessões em outra", () => {
    expect(sessionCountForPrompt(3, view({ sessions: [] }))).toBe(0);
  });

  test("desligada: conta todas", () => {
    expect(sessionCountForPrompt(3, view({ separate: false, sessions: [] }))).toBe(3);
    expect(sessionCountForPrompt(3, null)).toBe(3);
  });
});
