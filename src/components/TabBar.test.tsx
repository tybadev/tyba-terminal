import { describe, expect, mock, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { Session, Tab } from "../lib/ipc";

// O i18n de verdade lê `localStorage` e, carregado, traduz os testes dos
// outros arquivos; aqui basta um `t` que devolve a chave.
mock.module("../i18n", () => ({ default: { t: (key: string) => key } }));
const { tabIcon, tabLabel } = await import("./TabBar");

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

  test("o glifo do pane em foco vem na frente, e troca com o foco", () => {
    const split = (active: string): Tab => ({
      ...tab(1),
      active_pane: active,
      root: {
        type: "split",
        id: "p0",
        split: "v",
        ratio: 0.5,
        first: { type: "leaf", id: "p1", session_id: "s1" },
        second: { type: "leaf", id: "p2", session_id: "s2" },
      },
    });
    const agentOf = (sid: string) => (sid === "s2" ? "claude" : null);
    const claudeFirst = (h: string) => h.indexOf("#d97757") < h.indexOf('r="114"');
    expect(claudeFirst(html(split("p2"), agentOf))).toBe(true);
    expect(claudeFirst(html(split("p1"), agentOf))).toBe(false);
  });

  test("vista sem sessão segue só texto", () => {
    expect(html({ ...tab(1), root: null, view: "connections" })).toBe("");
  });
});

describe("ícone nas abas do tailnet (T4)", () => {
  const remote = (host: string, connection: string): Session =>
    ({ ...session("s1"), kind: { type: "remote", host_id: host }, connection }) as unknown as Session;
  const icon = (s: Session, visited?: ReadonlySet<string>) =>
    renderToStaticMarkup(<>{tabIcon(tab(1), new Map([["s1", s]]), { "host-1": "green" }, undefined, visited)}</>);

  test("aparelho do tailnet: o computador azul, apagado sem conexão; SSH segue com o servidor", () => {
    expect(icon(remote("tailnet:ab", "live"))).toContain("text-tyba-blue");
    expect(icon(remote("tailnet:ab", "dropped"))).toContain("text-tyba-text-faint");
    expect(icon(remote("host-1", "live"))).toContain("var(--tyba-green)");
  });

  test("um aparelho nesta sessão vira o laptop azul; fora dela, nada muda", () => {
    const laptop = icon(session("s1"), new Set(["s1"]));
    expect(laptop).toContain("text-tyba-blue");
    expect(isShell(laptop)).toBe(false);
    expect(isShell(icon(session("s1"), new Set(["s9"])))).toBe(true);
  });
});

describe("rótulo da aba", () => {
  test("o título dado à aba vence a pasta; sem ele, a pasta", () => {
    const cwds = { s1: { cwd: "/home/dev/tyba-service" } } as never;
    expect(tabLabel(tab(1), sessions, cwds)).toBe("aba 1");
    expect(tabLabel({ ...tab(1), title: null }, sessions, cwds)).toBe("tyba-service");
  });
});
