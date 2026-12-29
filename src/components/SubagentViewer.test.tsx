import { describe, expect, mock, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { SubagentRun, SubagentSnapshot } from "../lib/ipc";

// O gancho lê `document.hasFocus()`, que não existe no render estático.
mock.module("../lib/useWindowActive", () => ({ useWindowActive: () => true }));
const { SubagentDetail } = await import("./SubagentViewer");

// Rodada sintética, escrita à mão.
const run = (id: string, parent?: string): SubagentRun => ({
  agent_id: id,
  agent_type: "Explore",
  description: `task ${id}`,
  status: "running",
  started_at_ms: 1000,
  ended_at_ms: null,
  summary: null,
  interrupted: false,
  round: 1,
  parent_agent_id: parent ?? null,
});
const snapshot = (subagents: SubagentRun[], focused: string): SubagentSnapshot => ({
  focused,
  following: false,
  subagents,
});
const FAMILY = [run("root"), run("kid", "root")];

const html = (opts: { below?: boolean; expanded?: boolean; subagents?: SubagentRun[] }) =>
  renderToStaticMarkup(
    <SubagentDetail
      sessionId="s1"
      snapshot={snapshot(opts.subagents ?? FAMILY, "kid")}
      expanded={opts.expanded ?? false}
      below={opts.below}
      onToggleExpand={() => {}}
      onClose={() => {}}
      onStep={() => {}}
    />,
  );

describe("coluna da família no detalhe do subagente", () => {
  test("embaixo dos panes, a cascata entra numa coluna com o selecionado marcado", () => {
    const h = html({ below: true });
    expect(h).toContain("<aside");
    expect(h).toContain("task root");
    expect(h.match(/aria-pressed="true"/g)?.length).toBe(1);
  });

  test("a coluna some por CSS quando o painel tem menos de 720px", () => {
    const h = html({ below: true });
    expect(h).toContain("@container");
    expect(h).toMatch(/<aside[^>]*class="hidden [^"]*@min-\[720px\]:flex/);
  });

  test("na lateral e ampliado não há coluna", () => {
    expect(html({})).not.toContain("<aside");
    expect(html({ below: true, expanded: true })).not.toContain("<aside");
  });

  test("rodada com um subagente só não ganha coluna", () => {
    expect(html({ below: true, subagents: [run("kid")] })).not.toContain("<aside");
  });
});
