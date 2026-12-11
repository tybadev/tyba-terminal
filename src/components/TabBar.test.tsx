import { describe, expect, mock, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { Session, Tab } from "../lib/ipc";

// O i18n de verdade lê `localStorage` e, carregado, traduz os testes dos
// outros arquivos; aqui basta um `t` que devolve a chave.
mock.module("../i18n", () => ({ default: { t: (key: string) => key } }));
const { tabIcon } = await import("./TabBar");

const session = (id: string): Session =>
  ({
    id,
    kind: { type: "shell" },
    title: "zsh",
    repo_root: null,
    worktree: null,
    status: { state: "running" },
    attention: false,
    created_at: "2026-12-11T00:00:00Z",
  }) as Session;

const tab = (n: number): Tab => ({
  id: `t${n}`,
  title: `aba ${n}`,
  view: null,
  active_pane: `p${n}`,
  root: { type: "leaf", id: `p${n}`, session_id: `s${n}` },
  created_at: "2026-12-11T00:00:00Z",
});

const sessions = new Map([["s1", session("s1")]]);
const html = (t: Tab, agentOf?: (session: string) => string | null) =>
  renderToStaticMarkup(<>{tabIcon(t, sessions, {}, agentOf)}</>);

// O círculo do `ShellGlyph` e a cor do glifo do Claude.
const isShell = (h: string) => h.includes('r="114"');
const isClaude = (h: string) => h.includes("#d97757");

describe("ícone nas abas de terminal", () => {
  test("aba de shell ganha o glifo de shell", () => {
    expect(isShell(html(tab(1)))).toBe(true);
  });

  test("aba com agente ganha o glifo do agente, não o de shell", () => {
    const h = html(tab(1), () => "claude");
    expect(isClaude(h)).toBe(true);
    expect(isShell(h)).toBe(false);
  });

  test("aba dividida mostra um glifo por pane, cada um com o seu", () => {
    const split: Tab = {
      ...tab(1),
      root: {
        type: "split",
        id: "p0",
        split: "v",
        ratio: 0.5,
        first: { type: "leaf", id: "p1", session_id: "s1" },
        second: { type: "leaf", id: "p2", session_id: "s2" },
      },
    };
    const h = html(split, (sid) => (sid === "s2" ? "claude" : null));
    expect(isShell(h)).toBe(true);
    expect(isClaude(h)).toBe(true);
  });

  test("vista sem sessão segue só texto", () => {
    expect(html({ ...tab(1), root: null, view: "connections" })).toBe("");
  });
});
