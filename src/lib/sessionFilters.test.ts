import { describe, expect, test } from "bun:test";
import {
  activeSessionFilterCount,
  isRemoveFilterKey,
  matchesSessionFilters,
  sessionFilterState,
  sessionFilterValues,
  toggleSessionFilter,
  type SessionFacets,
} from "./sessionFilters";

const api: SessionFacets = {
  agent: "codex",
  branch: "main",
  folder: "/projetos/api",
  state: "attention",
};
const core: SessionFacets = {
  agent: "claude",
  branch: "feat/x",
  folder: "/projetos/core",
  state: "running",
};
const site: SessionFacets = {
  agent: null,
  branch: "main",
  folder: "/projetos/site",
  state: "idle",
};

describe("matchesSessionFilters", () => {
  test("sem filtro tudo passa", () => {
    expect([api, core, site].filter((f) => matchesSessionFilters(f, {}))).toEqual([
      api,
      core,
      site,
    ]);
  });

  test("um filtro compara o valor exato", () => {
    expect(
      [api, core, site].filter((f) => matchesSessionFilters(f, { agent: "claude" })),
    ).toEqual([core]);
  });

  test("dois filtros combinam com E", () => {
    expect(
      [api, core, site].filter((f) =>
        matchesSessionFilters(f, { branch: "main", state: "idle" }),
      ),
    ).toEqual([site]);
    expect(matchesSessionFilters(core, { agent: "claude", branch: "main" })).toBe(false);
  });

  test("linha sem o dado não passa no filtro dele", () => {
    expect(matchesSessionFilters(site, { agent: "claude" })).toBe(false);
  });
});

describe("sessionFilterValues", () => {
  test("únicos, sem vazio, em ordem", () => {
    expect(sessionFilterValues([api, core, site], "agent")).toEqual(["claude", "codex"]);
    expect(sessionFilterValues([api, core, site], "branch")).toEqual(["feat/x", "main"]);
  });
});

describe("sessionFilterState", () => {
  test("encerrada vence o ponto", () => {
    expect(sessionFilterState("idle", true)).toBe("ended");
    expect(sessionFilterState("running", false)).toBe("running");
  });
});

test("activeSessionFilterCount conta os chips acesos", () => {
  expect(activeSessionFilterCount({})).toBe(0);
  expect(activeSessionFilterCount({ agent: "claude", state: "idle" })).toBe(2);
});

test("Backspace e Delete tiram o filtro; Enter não", () => {
  expect(isRemoveFilterKey("Backspace")).toBe(true);
  expect(isRemoveFilterKey("Delete")).toBe(true);
  expect(isRemoveFilterKey("Enter")).toBe(false);
});

describe("toggleSessionFilter", () => {
  test("escolher liga o valor, um por chave", () => {
    expect(toggleSessionFilter({}, "state", "running")).toEqual({ state: "running" });
    expect(toggleSessionFilter({ state: "idle", agent: "codex" }, "state", "running")).toEqual({
      state: "running",
      agent: "codex",
    });
  });

  test("escolher o já marcado desliga só aquela chave", () => {
    expect(toggleSessionFilter({ state: "running", agent: "codex" }, "state", "running")).toEqual({
      agent: "codex",
    });
  });
});
