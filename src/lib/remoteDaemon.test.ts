import { describe, expect, test } from "bun:test";

import type { RemoteDaemon, RemoteHostDaemon, RemoteSession, Session } from "./ipc";
import {
  checkedAt,
  confirmedSessionIds,
  daemonReady,
  daemonRow,
  hereSessionIds,
  liveCounts,
  promptSessionRows,
  remoteSessionRows,
  removableSessions,
  socketDirLabel,
  targetLabel,
} from "./remoteDaemon";

const host = (daemon: RemoteDaemon | null, consent: RemoteHostDaemon["consent"] = { kind: "ask" }) =>
  ({
    consent,
    quiet_installed: false,
    checked: daemon ? { at_ms: 0, daemon } : null,
  }) satisfies RemoteHostDaemon;

const installed: RemoteDaemon = {
  state: "installed",
  version: "2.0.1",
  path: "~/.tyba/remote-server/tyba-ptyd-2.0.1",
  socket_dir: "/tmp/tyba-channel-1000/",
  linger: false,
  link: "forwarded",
  sessions: [],
};

describe("confirmedSessionIds (gate do #512)", () => {
  test("só as vivas da última conferência, de todos os daemons", () => {
    const s = (id: string, alive: boolean) => ({ id, cols: 80, rows: 24, alive, exit_code: null, attached: false });
    const d: RemoteDaemon = { ...installed, sessions: [s("a", true), s("b", false), s("c", true)] };
    expect(confirmedSessionIds(host(d))).toEqual(["a", "c"]);
    expect(confirmedSessionIds(host({ state: "missing" }))).toEqual([]);
    expect(confirmedSessionIds(undefined)).toEqual([]);
  });
});

describe("daemonRow (quadro 2)", () => {
  test("um estado por host, como o quadro", () => {
    expect(daemonRow(host(installed))).toMatchObject({
      tone: "green",
      labelKey: "remoteDaemonInstalled",
      labelParams: { version: "2.0.1" },
      detail: true,
      action: null,
    });
    expect(daemonRow(host({ state: "missing" }))).toMatchObject({
      tone: "faint",
      hollow: true,
      labelKey: "remoteDaemonMissing",
      action: "install",
    });
    expect(daemonRow(host({ state: "unsupported", os: "Darwin", arch: "arm64" }))).toMatchObject({
      labelKey: "remoteDaemonUnsupported",
      reason: { params: { os: "macOS", arch: "arm64" }, recheck: false },
    });
    expect(
      daemonRow(host({ state: "unsafe", component: "tyba_dir", reason: "writable" })),
    ).toMatchObject({
      tone: "red",
      labelKey: "remoteDaemonUnsafe",
      action: null,
      reason: { key: "remoteDaemonUnsafeWritable", params: { path: "~/.tyba" }, recheck: true },
    });
  });

  test("sem ferramenta de hash é Não suportado (escolha 6)", () => {
    expect(daemonRow(host({ state: "no_hash_tool" }))).toMatchObject({
      labelKey: "remoteDaemonUnsupported",
      reason: { key: "remoteDaemonNoHashReason" },
    });
  });

  test("Nunca vence a última conferência e oferece Permitir", () => {
    expect(daemonRow(host(installed, { kind: "never" }))).toMatchObject({
      labelKey: "remoteDaemonNever",
      action: "allow",
      detail: false,
    });
  });

  test("nunca conferido não conecta para descobrir (escolha 4)", () => {
    expect(daemonRow(undefined)).toMatchObject({ labelKey: "remoteDaemonUnchecked", action: null });
    expect(daemonRow(host(null))).toMatchObject({ labelKey: "remoteDaemonUnchecked" });
  });
});

test("o Remover conta só as vivas, e delas as anexadas", () => {
  const s = (alive: boolean, attached: boolean) => ({
    id: "x",
    cols: 80,
    rows: 24,
    alive,
    exit_code: alive ? null : 0,
    attached,
  });
  expect(liveCounts([s(true, true), s(true, false), s(false, true)])).toEqual({ alive: 2, attached: 1 });
  expect(liveCounts(null)).toEqual({ alive: 0, attached: 0 });
});

test("textos pequenos", () => {
  expect(targetLabel("linux_x86_64")).toBe("Linux x86_64");
  expect(socketDirLabel("/tmp/tyba-channel-1000/")).toBe("/tmp/tyba-channel-1000");
  const now = new Date(2026, 11, 3, 18, 0).getTime();
  expect(checkedAt(new Date(2026, 11, 3, 14, 3).getTime(), now)).toMatchObject({
    key: "remoteDaemonCheckedToday",
    time: "14:03",
  });
  expect(checkedAt(new Date(2026, 11, 2, 9, 5).getTime(), now)).toMatchObject({
    key: "remoteDaemonCheckedOn",
    date: "02/12",
  });
});

describe("falha só da pasta de hooks (gate do #516)", () => {
  const s = (id: string, alive: boolean, attached = false) => ({
    id,
    cols: 80,
    rows: 24,
    alive,
    exit_code: null,
    attached,
  });

  test("com o binário conferido, a linha oferece Remover e a confirmação conta as vivas", () => {
    const d: RemoteDaemon = {
      state: "failed",
      detail: "a pasta de hooks do TYBA no host foi mexida",
      remove: [s("a", true, true), s("b", false), s("c", true)],
    };
    expect(daemonRow(host(d))).toMatchObject({
      tone: "amber",
      labelKey: "remoteDaemonFailed",
      remove: true,
      detail: false,
      reason: { key: "remoteDaemonFailedReason", recheck: true },
    });
    expect(confirmedSessionIds(host(d))).toEqual(["a", "c"]);
    expect(liveCounts(removableSessions(host(d)))).toEqual({ alive: 2, attached: 1 });
  });

  test("falha comum (sem remove) não oferece Remover", () => {
    const plain: RemoteDaemon[] = [
      { state: "failed", detail: "ssh caiu" },
      { state: "failed", detail: "ssh caiu", remove: null },
    ];
    for (const d of plain) {
      expect(daemonRow(host(d)).remove).toBe(false);
      expect(confirmedSessionIds(host(d))).toEqual([]);
    }
    expect(daemonRow(host(installed)).remove).toBe(false);
  });
});

describe("sessões do daemon como linhas (R2, quadros 3 e 4)", () => {
  const s = (id: string, over: Partial<RemoteSession> = {}): RemoteSession => ({
    id,
    cols: 120,
    rows: 36,
    alive: true,
    exit_code: null,
    attached: false,
    ...over,
  });

  test("pronto só com o daemon instalado e sem 'nunca'", () => {
    expect(daemonReady(host(installed))).toBe(true);
    expect(daemonReady(host(installed, { kind: "never" }))).toBe(false);
    expect(daemonReady(host({ state: "missing" }))).toBe(false);
    expect(daemonReady(host(null))).toBe(false);
    expect(daemonReady(undefined)).toBe(false);
  });

  test("nome é o rótulo; sem rótulo, o id curto", () => {
    const [a, b, c] = remoteSessionRows(
      [s("aaaaaaaa-1", { label: "deploy-log" }), s("bbbbbbbb-2", { label: "  " }), s("cccccccc-3")],
      new Set(),
    );
    expect(a.name).toBe("deploy-log");
    expect(b.name).toBe("bbbbbbbb");
    expect(b.label).toBeNull();
    expect(c.size).toBe("120×36");
  });

  test("onde: aqui vence; Orbit não abre; outro TYBA abre", () => {
    const rows = remoteSessionRows(
      [
        s("here-1", { attached: true }),
        s("orbit-1", { orbit: true }),
        s("other-1", { attached: true }),
        s("free-1"),
        s("gone-1", { alive: false, exit_code: 0 }),
      ],
      new Set(["here-1"]),
    );
    expect(rows.map((r) => [r.where, r.canOpen])).toEqual([
      ["here", false],
      ["orbit", false],
      ["elsewhere", true],
      ["none", true],
      ["none", false],
    ]);
  });

  test("⌘T lista as vivas que não estão aqui, com as do Orbit", () => {
    const rows = remoteSessionRows(
      [s("here-1"), s("orbit-1", { orbit: true }), s("free-1"), s("gone-1", { alive: false })],
      new Set(["here-1"]),
    );
    expect(promptSessionRows(rows).map((r) => r.id)).toEqual(["orbit-1", "free-1"]);
  });
});

// Gate do R2: só a desanexada (de host, encerrada, sem pane) sai do "aqui".
describe("o que já é sessão deste app (espelho do core)", () => {
  const s = (id: string, kind: Session["kind"], done: boolean): Session =>
    ({
      id,
      kind,
      title: id,
      repo_root: null,
      worktree: null,
      status: done ? { state: "exited", code: -1 } : { state: "running" },
      attention: false,
      created_at: "",
    }) as Session;
  test("encerrada de shell ou SSH, ou de host com aba, segue daqui", () => {
    const sessions = [
      s("detached", { type: "remote", host_id: "a" }, true),
      s("tabbed", { type: "remote", host_id: "a" }, true),
      s("live", { type: "remote", host_id: "a" }, false),
      s("ssh-dead", { type: "ssh", host_id: "a" }, true),
      s("shell-dead", { type: "shell" }, true),
    ];
    const here = hereSessionIds(sessions, new Set(["tabbed", "live"]));
    expect([...here].sort()).toEqual(["live", "shell-dead", "ssh-dead", "tabbed"]);
  });
});
