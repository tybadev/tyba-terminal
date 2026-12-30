import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import { buildAgentTree } from "../lib/agentTree";
import type { ApprovalRequest, SubagentRun } from "../lib/ipc";
import { RoundWaterfall } from "./RoundWaterfall";

// Rodada sintética, escrita à mão: um pai com três filhos (dois concluídos)
// e uma folha. Nada aqui depende do texto traduzido: outro arquivo da suíte
// pode ter carregado o i18n.
const NOW = 1_000_000;
const SESSION = "s1";
const run = (id: string, secs: number, parent?: string, done = false): SubagentRun => ({
  agent_id: id,
  agent_type: "Explore",
  description: `task ${id}`,
  status: done ? "done" : "running",
  started_at_ms: NOW - secs * 1000,
  ended_at_ms: done ? NOW - 1000 : null,
  summary: null,
  interrupted: false,
  round: 1,
  parent_agent_id: parent ?? null,
});
const ROUND: SubagentRun[] = [
  run("root", 100),
  run("kid-a", 90, "root", true),
  run("kid-b", 80, "root", true),
  run("kid-c", 70, "root"),
  run("leaf", 60),
];
const ask = (agent_id: string): ApprovalRequest => ({
  id: 1,
  session_id: SESSION,
  command: "bun run db:migrate",
  cwd: null,
  risk: "yellow",
  risk_reason: null,
  context: null,
  requested_at_ms: NOW - 5000,
  agent_id,
});

const html = (opts: { column?: boolean; selectedId?: string | null; approvals?: ApprovalRequest[] }) =>
  renderToStaticMarkup(
    <RoundWaterfall
      column={opts.column}
      rows={buildAgentTree(SESSION, ROUND, opts.approvals ?? [], NOW).rows}
      now={NOW}
      inline={new Map()}
      selectedId={opts.selectedId ?? null}
      onSelect={() => {}}
      renderApproval={() => <span>approval-card</span>}
    />,
  );
/** A linha que dobra os concluídos, e o ponto do "N pede aprovação" do topo. */
const FOLD = 'aria-expanded="false"';
const ASKING_DOT = "size-[6px] rounded-full bg-tyba-amber-fill";
const pressed = (h: string) => h.match(/aria-pressed="true"/g)?.length ?? 0;

describe("cascata da rodada", () => {
  test("os concluídos de um grupo vivo dobram numa linha", () => {
    const h = html({});
    expect(h).toContain(FOLD);
    expect(h).not.toContain("task kid-a");
    expect(h).toContain("task kid-c");
  });

  test("na gaveta o grupo dobra mesmo com um concluído selecionado", () => {
    const h = html({ selectedId: "kid-a" });
    expect(h).not.toContain("task kid-a");
    expect(pressed(h)).toBe(0);
  });

  test("na coluna o grupo do selecionado não dobra, e ele fica marcado", () => {
    const h = html({ column: true, selectedId: "kid-a" });
    expect(h).toContain("task kid-a");
    expect(h).toContain("task kid-b");
    expect(h).not.toContain(FOLD);
    expect(pressed(h)).toBe(1);
  });

  test("na coluna, com outro selecionado, os concluídos seguem dobrados", () => {
    const h = html({ column: true, selectedId: "kid-c" });
    expect(h).not.toContain("task kid-a");
    expect(pressed(h)).toBe(1);
  });

  test("a coluna ocupa a altura que tem; a gaveta mantém o teto", () => {
    expect(html({ column: true })).not.toContain("max-h-[40vh]");
    expect(html({})).toContain("max-h-[40vh]");
  });

  test("quem pede aprovação marca o grupo e o topo, sem cartão fora do `inline`", () => {
    const h = html({ column: true, approvals: [ask("kid-c")] });
    expect(h).toContain(ASKING_DOT);
    expect(h).toContain("border-tyba-amber/60");
    expect(h).not.toContain("approval-card");
    const calm = html({ column: true });
    expect(calm).not.toContain(ASKING_DOT);
    expect(calm).not.toContain("border-tyba-amber/60");
  });
});
