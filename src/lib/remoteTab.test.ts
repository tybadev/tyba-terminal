import { describe, expect, test } from "bun:test";

import type { Session } from "./ipc";
import {
  hostDaemonId,
  remoteAgentWaitOnDrop,
  remoteGuardBar,
  remoteTabGlyph,
} from "./remoteTab";

const session = (over: Partial<Session> = {}): Session =>
  ({
    id: "s-1",
    kind: { type: "remote", host_id: "host-build" },
    title: "api",
    repo_root: null,
    worktree: null,
    status: { state: "running" },
    attention: false,
    created_at: "2026-12-05T00:00:00Z",
    ...over,
  }) as Session;

describe("aba de sessão no daemon de um host (R2)", () => {
  test("só a remota tem Host", () => {
    expect(hostDaemonId(session())).toBe("host-build");
    expect(hostDaemonId(session({ kind: { type: "ssh", host_id: "host-build" } }))).toBeNull();
    expect(remoteTabGlyph(session({ kind: { type: "shell" } }))).toBeNull();
  });

  test("glifo aceso ao vivo, apagado fora do ar e depois de acabar", () => {
    expect(remoteTabGlyph(session())?.live).toBe(true);
    expect(remoteTabGlyph(session({ connection: "live" }))?.live).toBe(true);
    for (const connection of ["connecting", "reconnecting", "dropped"] as const) {
      expect(remoteTabGlyph(session({ connection }))?.live).toBe(false);
    }
    expect(remoteTabGlyph(session({ status: { state: "exited", code: 0 } }))?.live).toBe(false);
  });

  const agent = {
    status: { state: "running" },
    tool_name: null,
    subagents_working: false,
    note: null,
    unseen: false,
  } as const;
  const none = new Set<never>();

  test("guarda-corpo parcial: agente visto, não dispensado, host sem 'não avisar'", () => {
    const base = { session: session(), agent: "claude", dismissed: none, quietHosts: new Set<string>(), seenHosts: new Set<string>() };
    expect(remoteGuardBar(base)).toBe("partial");
    expect(remoteGuardBar({ ...base, agent: null })).toBeNull();
    expect(remoteGuardBar({ ...base, dismissed: new Set(["partial"] as const) })).toBeNull();
    expect(remoteGuardBar({ ...base, quietHosts: new Set(["host-build"]) })).toBeNull();
    expect(
      remoteGuardBar({ ...base, session: session({ kind: { type: "ssh", host_id: "host-build" } }) }),
    ).toBeNull();
    expect(
      remoteGuardBar({ ...base, session: session({ status: { state: "exited", code: 0 } }) }),
    ).toBeNull();
  });

  // Quadro SshAgenteRemoto, S1: verde com o hook, texto próprio do codex, e a
  // dispensa de uma faixa não cala a outra (escolha 4).
  test("verde com o hook do servidor, codex à parte, dispensa por faixa", () => {
    const base = { session: session(), agent: "claude", dismissed: none, quietHosts: new Set<string>(), seenHosts: new Set<string>() };
    const hooked = session({ remote_agent: agent });
    expect(remoteGuardBar({ ...base, session: hooked })).toBe("hooked");
    expect(remoteGuardBar({ ...base, session: hooked, agent: null })).toBe("hooked");
    // "Não avisar" é das âmbar: o verde só sai com o próprio "Entendi".
    expect(
      remoteGuardBar({ ...base, session: hooked, quietHosts: new Set(["host-build"]) }),
    ).toBe("hooked");
    // Uma vez por host: vista ali, não volta (nem em outra sessão).
    const seen = new Set(["host-build"]);
    expect(remoteGuardBar({ ...base, session: hooked, seenHosts: seen })).toBeNull();
    // A proteção caiu (sem hook): o âmbar volta mesmo com o verde visto.
    expect(remoteGuardBar({ ...base, seenHosts: seen })).toBe("partial");
    expect(remoteGuardBar({ ...base, agent: "codex" })).toBe("codex");
    expect(
      remoteGuardBar({ ...base, agent: "codex", dismissed: new Set(["partial"] as const) }),
    ).toBe("codex");
  });

  test("o véu diz o que o agente esperava só com a conexão fora do ar", () => {
    const waiting = (reason: "native_prompt" | "reply", connection: Session["connection"]) =>
      session({
        connection,
        remote_agent: { ...agent, status: { state: "awaiting_input", hint: null, reason } },
      });
    expect(remoteAgentWaitOnDrop(waiting("native_prompt", "reconnecting"))).toBe("permission");
    expect(remoteAgentWaitOnDrop(waiting("reply", "dropped"))).toBe("reply");
    expect(remoteAgentWaitOnDrop(waiting("native_prompt", "live"))).toBeNull();
    expect(remoteAgentWaitOnDrop(session({ connection: "reconnecting", remote_agent: agent }))).toBeNull();
    expect(remoteAgentWaitOnDrop(session({ connection: "reconnecting" }))).toBeNull();
  });
});
