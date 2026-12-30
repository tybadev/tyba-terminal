import { describe, expect, test } from "bun:test";

import type { ProfileRef } from "./accountProfile";
import type { Session, Workspace } from "./ipc";
import {
  AUTO_MODE,
  agentAccountNotice,
  agentHintKey,
  checkedChoice,
  choiceMode,
  folderMark,
  hintKey,
  profileHint,
  sameMode,
  sessionProfileView,
  tabProfileMenuSession,
  tabProfileSession,
  withoutStaleAgentDismissals,
  workspaceProfileSession,
} from "./profileMode";

// Dados fictícios, como no quadro: Acme e Personal.
const ACME: ProfileRef = { id: "acme", name: "Acme", color: "blue" };
const PERSONAL: ProfileRef = { id: "personal", name: "Personal", color: "green" };
const ALL = [ACME, PERSONAL];

describe("sessionProfileView", () => {
  test("sem modo é Automático, com o perfil efetivo", () => {
    expect(sessionProfileView({ profile: ACME }, ALL)).toEqual({ kind: "auto", profile: ACME });
    expect(sessionProfileView({ profile: null, profile_mode: AUTO_MODE }, ALL)).toEqual({
      kind: "auto",
      profile: null,
    });
  });

  test("fixado num perfil que existe", () => {
    const s = { profile: PERSONAL, profile_mode: { mode: "manual" as const, id: "personal" } };
    expect(sessionProfileView(s, ALL)).toEqual({ kind: "pinned", profile: PERSONAL });
  });

  test("fixado no Padrão", () => {
    const s = { profile: null, profile_mode: { mode: "manual" as const, id: null } };
    expect(sessionProfileView(s, ALL)).toEqual({ kind: "default" });
  });

  test("fixado num perfil removido: removido, mesmo com o perfil velho na sessão", () => {
    const s = { profile: PERSONAL, profile_mode: { mode: "manual" as const, id: "personal" } };
    expect(sessionProfileView(s, [ACME])).toEqual({ kind: "gone" });
  });

  test("lista ainda não chegou: não acusa removido", () => {
    const s = { profile: PERSONAL, profile_mode: { mode: "manual" as const, id: "personal" } };
    expect(sessionProfileView(s, null)).toEqual({ kind: "pinned", profile: PERSONAL });
  });
});

describe("menu", () => {
  test("o visto segue o estado", () => {
    expect(checkedChoice({ kind: "auto", profile: ACME })).toBe("auto");
    expect(checkedChoice({ kind: "pinned", profile: PERSONAL })).toBe("personal");
    expect(checkedChoice({ kind: "default" })).toBe("none");
    expect(checkedChoice({ kind: "gone" })).toBeNull();
  });

  test("cada item pede o seu modo", () => {
    expect(choiceMode("auto")).toEqual({ mode: "auto" });
    expect(choiceMode("none")).toEqual({ mode: "manual", id: null });
    expect(choiceMode("acme")).toEqual({ mode: "manual", id: "acme" });
  });

  test("sameMode: o mesmo item não pede nada", () => {
    expect(sameMode(undefined, AUTO_MODE)).toBe(true);
    expect(sameMode({ mode: "manual", id: "acme" }, { mode: "manual", id: "acme" })).toBe(true);
    expect(sameMode({ mode: "manual", id: "acme" }, { mode: "manual", id: null })).toBe(false);
    expect(sameMode(AUTO_MODE, { mode: "manual", id: "acme" })).toBe(false);
  });
});

describe("folderMark (⌘T)", () => {
  test("Automático: o perfil da pasta, sem pino", () => {
    expect(folderMark(AUTO_MODE, ACME, ALL)).toEqual({ kind: "profile", profile: ACME, pinned: false });
  });

  test("Automático numa pasta sem perfil: 'sem perfil' só onde pede", () => {
    expect(folderMark(AUTO_MODE, null, ALL, true)).toEqual({ kind: "none" });
    expect(folderMark(AUTO_MODE, null, ALL)).toBeNull();
    expect(folderMark(AUTO_MODE, undefined, ALL, true)).toBeNull();
  });

  test("um perfil fixado aparece em toda pasta, com o pino", () => {
    const pick = { mode: "manual" as const, id: "acme" };
    for (const folder of [ACME, PERSONAL, null]) {
      expect(folderMark(pick, folder, ALL, true)).toEqual({ kind: "profile", profile: ACME, pinned: true });
    }
  });

  test("Padrão fixado: a etiqueta neutra em toda pasta", () => {
    expect(folderMark({ mode: "manual", id: null }, ACME, ALL)).toEqual({ kind: "default" });
  });
});

describe("tabProfileSession", () => {
  const byId = new Map<string, { profile?: ProfileRef | null; profile_mode?: ReturnType<typeof choiceMode> }>([
    ["a", { profile: null }],
    ["b", { profile: ACME }],
    ["c", { profile: null, profile_mode: { mode: "manual", id: null } }],
  ]);

  test("o pane em foco primeiro, quando tem perfil", () => {
    expect(tabProfileSession(["b", "a"], byId)?.id).toBe("b");
  });

  test("foco sem nada: a primeira com perfil ou modo fixo", () => {
    expect(tabProfileSession(["a", "c", "b"], byId)?.id).toBe("c");
  });

  test("ninguém com perfil: a primeira (o menu de contexto ainda precisa dela)", () => {
    expect(tabProfileSession(["a"], byId)?.id).toBe("a");
    expect(tabProfileSession([], byId)).toBeNull();
  });
});

describe("profileHint (faixa do shell sem integração)", () => {
  test("oferece o perfil do hint", () => {
    expect(profileHint({ id: "s1", profile_hint: { id: "acme" } }, "~/work/acme-api", ALL, new Set())).toEqual(ACME);
  });

  test("sem hint, ou perfil que saiu da lista: nada", () => {
    expect(profileHint({ id: "s1" }, "~/x", ALL, new Set())).toBeNull();
    expect(profileHint({ id: "s1", profile_hint: { id: "gone" } }, "~/x", ALL, new Set())).toBeNull();
  });

  test("aba fixada também recebe a faixa (o core só manda dica de outro perfil)", () => {
    const pinned = { id: "s1", profile_mode: { mode: "manual", id: "personal" } as const, profile_hint: { id: "acme" } };
    expect(profileHint(pinned, "~/work/acme-api", ALL, new Set())).toEqual(ACME);
  });

  test("Dispensar vale para aquela pasta naquele pane", () => {
    const dismissed = new Set([hintKey("s1", "~/work/acme-api")]);
    const s = { id: "s1", profile_hint: { id: "acme" } };
    expect(profileHint(s, "~/work/acme-api", ALL, dismissed)).toBeNull();
    expect(profileHint(s, "~/work/acme-web", ALL, dismissed)).toEqual(ACME);
    expect(profileHint({ ...s, id: "s2" }, "~/work/acme-api", ALL, dismissed)).toEqual(ACME);
  });
});

describe("agentAccountNotice (cartão de conta diferente da pasta)", () => {
  const hinted = (runs_in: string | null) => ({ id: "s1", agent_profile_hint: { id: "acme", runs_in } });

  test("a origem é o perfil em que o agente roda, não o da sessão", () => {
    expect(agentAccountNotice(hinted("personal"), ALL, new Set())).toEqual({
      folderId: "acme",
      runsIn: { name: "Personal", color: "green" },
      folderOf: { name: "Acme", color: "blue" },
    });
    expect(agentAccountNotice(hinted(null), ALL, new Set())?.runsIn).toBeNull();
  });

  test("sem aviso, ou perfil da pasta fora da lista: nada", () => {
    expect(agentAccountNotice({ id: "s1" }, ALL, new Set())).toBeNull();
    expect(agentAccountNotice({ id: "s1", agent_profile_hint: { id: "gone", runs_in: null } }, ALL, new Set())).toBeNull();
  });

  test("Dispensar vale para aquele perfil naquele pane", () => {
    const dismissed = new Set([agentHintKey("s1", "acme")]);
    expect(agentAccountNotice(hinted(null), ALL, dismissed)).toBeNull();
    expect(agentAccountNotice({ ...hinted(null), id: "s2" }, ALL, dismissed)).not.toBeNull();
    expect(
      agentAccountNotice({ id: "s1", agent_profile_hint: { id: "personal", runs_in: null } }, ALL, dismissed),
    ).not.toBeNull();
  });

  test("a dispensa cai quando o aviso da sessão some no core", () => {
    const shell = hintKey("s1", "~/work/acme-api");
    const dismissed = new Set([agentHintKey("s1", "acme"), agentHintKey("s2", "acme"), shell]);
    const s2 = { id: "s2", agent_profile_hint: { id: "acme", runs_in: null } };
    // s1 perdeu o aviso (o agente saiu); s2 segue com ele; a do shell fica.
    const next = withoutStaleAgentDismissals(dismissed, [{ id: "s1", agent_profile_hint: null }, s2]);
    expect([...next].sort()).toEqual([agentHintKey("s2", "acme"), shell].sort());
    // Outro agente no mesmo pane mostra de novo.
    expect(agentAccountNotice(hinted(null), ALL, next)).not.toBeNull();
    // Nada a tirar: a mesma referência.
    expect(withoutStaleAgentDismissals(next, [s2])).toBe(next);
  });
});

describe("tabProfileMenuSession", () => {
  const byId = new Map<string, Pick<Session, "kind">>([
    ["shell", { kind: { type: "shell" } }],
    ["agent", { kind: { type: "agent", runner: "claude_code" } }],
    ["ssh", { kind: { type: "ssh", host_id: "h" } }],
    ["remote", { kind: { type: "remote", host_id: "h" } }],
    ["container", { kind: { type: "container", host_id: null, container_id: "c" } }],
  ]);
  const menu = (ids: string[]) => tabProfileMenuSession(ids, byId)?.id ?? null;

  test("shell local em foco: o menu troca o perfil dele", () => {
    expect(menu(["shell"])).toBe("shell");
    expect(menu(["shell", "agent"])).toBe("shell");
  });

  test("agente, SSH, remota ou container: sem menu", () => {
    for (const id of ["agent", "ssh", "remote", "container"]) expect(menu([id])).toBeNull();
  });

  test("split com o foco fora do shell: sem menu, mesmo com um shell ao lado", () => {
    expect(menu(["agent", "shell"])).toBeNull();
    expect(menu(["ssh", "shell"])).toBeNull();
  });

  test("aba vazia ou sessão sumida: sem menu", () => {
    expect(menu([])).toBeNull();
    expect(menu(["sumiu"])).toBeNull();
  });
});

describe("workspaceProfileSession (etiqueta do cartão da lateral)", () => {
  const leaf = (id: string, session_id: string) => ({ type: "leaf" as const, id, session_id });
  const ws = (active_tab: string, active_pane: string | null): Pick<Workspace, "tabs" | "active_tab"> =>
    ({
      active_tab,
      tabs: [
        {
          id: "t1",
          active_pane,
          root: { type: "split", id: "sp", split: "v", ratio: 0.5, first: leaf("p1", "a"), second: leaf("p2", "b") },
        },
        { id: "t2", active_pane: "p3", root: leaf("p3", "c") },
      ],
    }) as unknown as Pick<Workspace, "tabs" | "active_tab">;
  const byId = new Map<string, { profile: ProfileRef | null }>([
    ["a", { profile: null }],
    ["b", { profile: ACME }],
    ["c", { profile: PERSONAL }],
  ]);

  test("o pane em foco da aba ativa", () => {
    expect(workspaceProfileSession(ws("t1", "p2"), byId)?.id).toBe("b");
    expect(workspaceProfileSession(ws("t2", "p2"), byId)?.id).toBe("c");
  });

  test("outra aba ou outro pane com perfil não emprestam o dele", () => {
    const got = workspaceProfileSession(ws("t1", "p1"), byId);
    expect(got?.id).toBe("a");
    expect(got?.session.profile).toBeNull();
  });

  test("sem pane em foco: a primeira folha; sem aba: nada", () => {
    expect(workspaceProfileSession(ws("t1", null), byId)?.id).toBe("a");
    expect(workspaceProfileSession({ active_tab: "t1", tabs: [] } as unknown as Workspace, byId)).toBeNull();
  });
});
