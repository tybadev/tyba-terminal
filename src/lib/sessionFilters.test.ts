import { describe, expect, test } from "bun:test";
import {
  activeSessionFilterCount,
  folderFilterLabels,
  isRemoveFilterKey,
  matchesSessionFilters,
  searchSidebarGroups,
  sessionFilterState,
  sessionFilterValues,
  showsInFilteredList,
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

describe("showsInFilteredList", () => {
  test("a sessão em foco aparece mesmo fora do filtro", () => {
    expect(showsInFilteredList(site, { agent: "codex" }, false)).toBe(false);
    expect(showsInFilteredList(site, { agent: "codex" }, true)).toBe(true);
    expect(showsInFilteredList(api, { agent: "codex" }, false)).toBe(true);
  });
});

describe("folderFilterLabels", () => {
  test("nome único fica só o nome", () => {
    const labels = folderFilterLabels(["/projetos/api", "/projetos/site"]);
    expect(labels.get("/projetos/api")).toBe("api");
    expect(labels.get("/projetos/site")).toBe("site");
  });

  test("nome repetido ganha o pai", () => {
    const labels = folderFilterLabels(["/u/projetos/api", "/u/trabalho/api", "/u/site"]);
    expect(labels.get("/u/projetos/api")).toBe("api — projetos/");
    expect(labels.get("/u/trabalho/api")).toBe("api — trabalho/");
    expect(labels.get("/u/site")).toBe("site");
  });

  test("pai também repetido sobe mais um nível", () => {
    const labels = folderFilterLabels(["/a/x/api", "/b/x/api", "C:\\c\\x\\api"]);
    expect(labels.get("/a/x/api")).toBe("api — a/x/");
    expect(labels.get("/b/x/api")).toBe("api — b/x/");
    expect(labels.get("C:\\c\\x\\api")).toBe("api — c/x/");
  });
});

describe("searchSidebarGroups", () => {
  const g = (key: string, names: string[]) => ({
    key,
    list: names.map((name) => ({ name, repo_root: `/r/${name}` })),
  });
  test("filtra por nome ou repositório e tira o grupo vazio", () => {
    const groups = [g("a", ["api", "web"]), g("b", ["docs"])];
    expect(searchSidebarGroups(groups, " API ").map((x) => x.list.map((w) => w.name))).toEqual([
      ["api"],
    ]);
    expect(searchSidebarGroups(groups, "/r/docs")[0].key).toBe("b");
  });
  test("busca vazia devolve tudo (o trilho nunca filtra)", () => {
    const groups = [g("a", ["api"])];
    expect(searchSidebarGroups(groups, "  ")).toEqual(groups);
  });
  test("acha pela pasta viva que o card mostra, não só pelo nome de quando abriu", () => {
    // Abriu em ~ (nome "~", sem repo) e fez `cd` para o projeto: o card
    // mostra "shop", então a busca por "shop" tem de achar.
    const w = { name: "~", repo_root: null, id: "w1" };
    const groups = [{ key: "a", list: [w] }];
    const cwdOf = (x: { id: string }) => (x.id === "w1" ? "/home/dev/tyba-service/shop" : null);
    expect(searchSidebarGroups(groups, "shop", cwdOf).map((x) => x.key)).toEqual(["a"]);
    expect(searchSidebarGroups(groups, "shop")).toEqual([]);
  });
});
