import { describe, expect, it } from "bun:test";
import type { SubagentRun } from "./ipc";
import {
  AGENTS_SIDE_DEFAULT_WIDTH,
  AGENTS_SIDE_MIN_WIDTH,
  agentsSideWidth,
  barOf,
  nestRows,
  roundWindow,
  tickLabel,
  timeTicks,
  parseAgentsSideWidth,
  showsFamilyColumn,
} from "./subagentList";

const run = (id: string, parent: string | null = null): { run: SubagentRun } => ({
  run: {
    agent_id: id,
    agent_type: "general-purpose",
    description: id,
    status: "running",
    started_at_ms: 0,
    ended_at_ms: null,
    summary: null,
    interrupted: false,
    round: 1,
    parent_agent_id: parent,
  },
});

const shape = (rows: { run: SubagentRun }[]) =>
  nestRows(rows).map(({ row, depth }) => `${row.run.agent_id}:${depth}`);

describe("nestRows", () => {
  it("põe o filho logo abaixo de quem o abriu", () => {
    expect(shape([run("a"), run("b"), run("a1", "a"), run("a2", "a1")])).toEqual([
      "a:0",
      "a1:1",
      "a2:2",
      "b:0",
    ]);
  });

  it("quem perdeu o pai vira raiz e o quarto nível achata", () => {
    expect(shape([run("x", "sumiu")])).toEqual(["x:0"]);
    expect(shape([run("a"), run("b", "a"), run("c", "b"), run("d", "c")])).toEqual([
      "a:0",
      "b:1",
      "c:2",
      "d:2",
    ]);
  });

  it("ciclo de pais não perde ninguém", () => {
    expect(shape([run("a", "b"), run("b", "a")]).sort()).toEqual(["a:0", "b:1"]);
  });
});

describe("largura do painel", () => {
  it("fica entre o mínimo e o que sobra do terminal", () => {
    expect(agentsSideWidth(100, 1500, 320)).toBe(AGENTS_SIDE_MIN_WIDTH);
    expect(agentsSideWidth(5000, 1500, 320)).toBe(1180);
    expect(agentsSideWidth(700.4, 1500, 320)).toBe(700);
  });

  it("pref ausente ou lixo volta ao padrão", () => {
    expect(parseAgentsSideWidth(null)).toBe(AGENTS_SIDE_DEFAULT_WIDTH);
    expect(parseAgentsSideWidth("abc")).toBe(AGENTS_SIDE_DEFAULT_WIDTH);
    expect(parseAgentsSideWidth("900")).toBe(900);
  });
});

describe("linha do tempo da rodada", () => {
  const at = (id: string, start: number, end: number | null): SubagentRun => ({
    ...run(id).run,
    started_at_ms: start,
    ended_at_ms: end,
    status: end === null ? "running" : "done",
  });

  it("a régua tem no máximo quatro marcas, sem o zero nem o fim", () => {
    expect(timeTicks(110_000)).toEqual([30_000, 60_000, 90_000]);
    expect(timeTicks(8_000)).toEqual([5_000]);
    expect(timeTicks(3_000)).toEqual([]);
    expect(timeTicks(51 * 60_000).length).toBeLessThanOrEqual(4);
  });

  it("rótulo curto da marca", () => {
    expect(tickLabel(30_000)).toBe("30s");
    expect(tickLabel(60_000)).toBe("1m");
    expect(tickLabel(90_000)).toBe("1m30");
    expect(tickLabel(7_200_000)).toBe("2h");
  });

  it("rodando, a janela vai até agora; assentada, até o último fim", () => {
    const live = [at("a", 1000, 4000), at("b", 2000, null)];
    expect(roundWindow(live, 11_000)).toEqual({ start: 1000, span: 10_000 });
    const settled = [at("a", 1000, 4000), at("b", 2000, 6000)];
    expect(roundWindow(settled, 99_000)).toEqual({ start: 1000, span: 5000 });
  });

  it("a barra fica na régua e nunca some", () => {
    const win = { start: 0, span: 100_000 };
    expect(barOf(at("a", 25_000, 75_000), win, 100_000)).toEqual({ left: 25, width: 50 });
    expect(barOf(at("b", 50_000, null), win, 100_000)).toEqual({ left: 50, width: 50 });
    // Rodou um instante no fim: ainda aparece, sem sair da régua.
    const blip = barOf(at("c", 99_900, 100_000), win, 100_000);
    expect(blip.width).toBe(1.5);
    expect(blip.left + blip.width).toBeLessThanOrEqual(100);
  });
});

describe("coluna da família no painel embaixo", () => {
  const at = (over: Partial<Parameters<typeof showsFamilyColumn>[0]>) =>
    showsFamilyColumn({ below: true, expanded: false, roundSize: 5, ...over });

  it("aparece embaixo, com dois ou mais na rodada", () => {
    expect(at({})).toBe(true);
    expect(at({ roundSize: 2 })).toBe(true);
  });

  it("não aparece na lateral nem ampliado", () => {
    expect(at({ below: false })).toBe(false);
    expect(at({ expanded: true })).toBe(false);
  });

  it("não aparece com um subagente só, nem sem rodada", () => {
    expect(at({ roundSize: 1 })).toBe(false);
    expect(at({ roundSize: 0 })).toBe(false);
  });
});
