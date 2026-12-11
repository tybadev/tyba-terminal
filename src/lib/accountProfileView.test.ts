import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

import type { AccountProfileView, AccountStatus, ProfileRef } from "./accountProfile";
import {
  accountRow,
  accountsSummary,
  accountWho,
  firstProfile,
  loginAccountKey,
  PROFILE_COLORS,
  profileFill,
  profileInput,
  profileStartDir,
} from "./accountProfileView";

// Dados fictícios, como no quadro: perfil Acme, conta acme-dev.
const IN = { state: "in" as const, who: "acme-dev" };
const OUT = { state: "out" as const, who: null };
const MISSING = { state: "missing" as const, who: null };

describe("accountRow", () => {
  test("conta que entrou: Entrou, verde, com Sair", () => {
    expect(accountRow("claude", IN)).toEqual({
      labelKey: "profileAccountIn",
      tone: "green",
      hollow: false,
      action: "logout",
    });
  });

  test("conta que não entrou: Não entrou, âmbar vazado, com Entrar", () => {
    expect(accountRow("codex", OUT)).toEqual({
      labelKey: "profileAccountOut",
      tone: "amber",
      hollow: true,
      action: "login",
    });
  });

  test("binário ausente: não instalado, sem botão", () => {
    expect(accountRow("gh", MISSING)).toEqual({
      labelKey: "profileAccountMissing",
      tone: "faint",
      hollow: true,
      action: null,
    });
  });

  test("não deu para conferir: âmbar vazado, Conferir de novo, nunca Entrar", () => {
    const unknown = { state: "unknown" as const, who: null };
    for (const kind of ["claude", "codex", "gh", "git"] as const) {
      expect(accountRow(kind, unknown)).toEqual({
        labelKey: "profileAccountUnknown",
        tone: "amber",
        hollow: true,
        action: "recheck",
      });
    }
  });

  test("identidade do git: Definida ou não, sempre com Editar", () => {
    expect(accountRow("git", IN).labelKey).toBe("profileGitSet");
    expect(accountRow("git", IN).action).toBe("edit");
    expect(accountRow("git", OUT).labelKey).toBe("profileGitUnset");
    expect(accountRow("git", OUT).action).toBe("edit");
  });
});

describe("accountsSummary", () => {
  test("3 de 4 contas, verde (quadro P1)", () => {
    const s: AccountStatus = { claude: IN, codex: OUT, gh: IN, git: IN };
    expect(accountsSummary(s)).toEqual({ count: 3, total: 4, tone: "green", hollow: false });
  });

  test("nenhuma conta: âmbar vazado", () => {
    const s: AccountStatus = { claude: OUT, codex: MISSING, gh: OUT, git: OUT };
    expect(accountsSummary(s)).toEqual({ count: 0, total: 4, tone: "amber", hollow: true });
  });
});

describe("accountWho", () => {
  const git = { name: "Dev", email: "dev@acme.example" };
  test("o que o core leu vence", () => {
    expect(accountWho("gh", IN, git)).toBe("acme-dev");
  });
  test("git sem `who`: nome · e-mail do perfil", () => {
    expect(accountWho("git", OUT, git)).toBe("Dev · dev@acme.example");
    expect(accountWho("git", OUT, { name: null, email: "dev@acme.example" })).toBe("dev@acme.example");
  });
  test("nada: travessão", () => {
    expect(accountWho("codex", OUT, git)).toBe("—");
    expect(accountWho("git", OUT, { name: null, email: null })).toBe("—");
  });
});

describe("profileStartDir", () => {
  test("tira o curinga do fim", () => {
    expect(profileStartDir(["~/acme/*"])).toBe("~/acme");
    expect(profileStartDir(["~/clients/acme-*", "~/acme/*"])).toBe("~/clients");
  });
  test("pasta sem curinga fica como está", () => {
    expect(profileStartDir(["~/acme"])).toBe("~/acme");
    expect(profileStartDir(["~/acme/"])).toBe("~/acme");
  });
  test("sem pasta: nenhuma", () => {
    expect(profileStartDir([])).toBeNull();
    expect(profileStartDir(["  "])).toBeNull();
  });
});

describe("firstProfile", () => {
  const acme: ProfileRef = { id: "acme", name: "Acme", color: "blue" };
  const byId = new Map<string, { profile?: ProfileRef | null }>([
    ["a", {}],
    ["b", { profile: acme }],
    ["c", { profile: null }],
  ]);
  test("o da primeira sessão que tem", () => {
    expect(firstProfile(["a", "b"], byId)).toBe(acme);
  });
  test("sem perfil: null", () => {
    expect(firstProfile(["a", "c", "zz"], byId)).toBeNull();
  });
});

describe("profileInput", () => {
  const view: AccountProfileView = {
    id: "acme",
    name: "Acme",
    color: "blue",
    folders: ["~/acme/*"],
    git_access: "https_gh",
    git_name: null,
    git_email: null,
    vars: [
      { name: "FAKE_TOKEN", has_value: true },
      { name: "OTHER", has_value: true },
    ],
    dir: "~/.tyba/profiles/acme",
  };
  test("as variáveis vão sem valor (o core mantém)", () => {
    const input = profileInput(view, { git_access: "ssh" });
    expect(input.id).toBe("acme");
    expect(input.git_access).toBe("ssh");
    expect(input.vars).toEqual([
      { name: "FAKE_TOKEN", value: null },
      { name: "OTHER", value: null },
    ]);
  });
  test("setVar troca ou acrescenta; dropVar tira", () => {
    expect(profileInput(view, {}, { setVar: { name: "OTHER", value: "x" } }).vars).toEqual([
      { name: "FAKE_TOKEN", value: null },
      { name: "OTHER", value: "x" },
    ]);
    expect(profileInput(view, {}, { dropVar: "FAKE_TOKEN" }).vars).toEqual([{ name: "OTHER", value: null }]);
  });
});

test("rótulo da aba de login por conta", () => {
  expect(loginAccountKey("claude")).toBe("profileLoginClaude");
  expect(loginAccountKey("codex")).toBe("profileLoginCodex");
  expect(loginAccountKey("gh")).toBe("profileLoginGh");
});

test("seis cores, com o fill do tema quando existe", () => {
  expect(PROFILE_COLORS).toHaveLength(6);
  expect(profileFill("green")).toBe("var(--tyba-green-fill, var(--tyba-green))");
});

// O módulo de i18n lê `localStorage` ao carregar; sem DOM, a checagem é pelo
// texto do arquivo: cada chave nova existe nas duas línguas.
test("as chaves da tela de Perfis existem em pt-BR e en", () => {
  const source = readFileSync(new URL("../i18n/index.ts", import.meta.url), "utf8");
  const keys = [
    "settingsProfiles",
    "profileAccountIn",
    "profileAccountOut",
    "profileAccountMissing",
    "profileAccountUnknown",
    "profileRecheck",
    "profileGitSet",
    "profileGitUnset",
    "profileAccountsCount",
    "profileLoginNotice",
    "profileBackToSettings",
    "profileNone",
  ];
  for (const key of keys) {
    const hits = source.match(new RegExp(`^\\s+${key}: `, "gm")) ?? [];
    expect({ key, hits: hits.length }).toEqual({ key, hits: 2 });
  }
});
