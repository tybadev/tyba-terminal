import { describe, expect, test } from "bun:test";

import type { Session } from "./ipc";
import { hostDaemonId, remoteTabGlyph, showsRemoteGuard } from "./remoteTab";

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

  test("guarda-corpo parcial: agente visto, não dispensado, host sem 'não avisar'", () => {
    const base = { session: session(), agentSeen: true, dismissed: false, quietHosts: new Set<string>() };
    expect(showsRemoteGuard(base)).toBe(true);
    expect(showsRemoteGuard({ ...base, agentSeen: false })).toBe(false);
    expect(showsRemoteGuard({ ...base, dismissed: true })).toBe(false);
    expect(showsRemoteGuard({ ...base, quietHosts: new Set(["host-build"]) })).toBe(false);
    expect(
      showsRemoteGuard({ ...base, session: session({ kind: { type: "ssh", host_id: "host-build" } }) }),
    ).toBe(false);
    expect(
      showsRemoteGuard({ ...base, session: session({ status: { state: "exited", code: 0 } }) }),
    ).toBe(false);
  });
});
