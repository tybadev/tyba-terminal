import { describe, expect, test } from "bun:test";

import type { RemoteSession, Session, TailnetDevice, TailnetHere, TailnetStatus } from "./ipc";
import {
  accessesThis,
  reachableFromHere,
  PAIR_START,
  LABEL_MAX,
  clockTime,
  connectedDevices,
  countdown,
  deviceAction,
  deviceName,
  isTailnetHost,
  labelLength,
  liveTailnetSessions,
  openableSessions,
  presentDevices,
  presentIn,
  revokedSessions,
  daysUntil,
  deviceState,
  failureReason,
  nodeFailureKey,
  pairFailure,
  pairReducer,
  pairingsBroken,
  pairingsResettable,
  routePairEvent,
  sasGroups,
  splitLoginUrl,
  switchOn,
  tailnetCard,
  tailnetDeviceLabel,
  tailnetHostOf,
} from "./tailnet";

const status = (over: Partial<TailnetStatus> = {}): TailnetStatus =>
  ({
    enabled: true,
    node: { state: "off" },
    serving: "no",
    hostname: "tyba-k3x9",
    relogin: false,
    pairingsError: null,
    ...over,
  }) as TailnetStatus;

const device = (over: Partial<TailnetDevice> = {}): TailnetDevice => ({
  id: `tailnet:${"ab".repeat(32)}`,
  name: "work-laptop",
  label: null,
  stableNodeId: "nSynth1",
  login: "alex@example.com",
  createdAt: 1,
  lastUsedAt: null,
  needsRepair: false,
  connectedHere: 0,
  access: "both",
  ...over,
});

describe("grupo Tailscale (T1)", () => {
  test("sem a flag o grupo some", () => {
    expect(tailnetCard(null).kind).toBe("hidden");
    expect(tailnetCard(status({ enabled: false })).kind).toBe("hidden");
  });

  test("cada estado do nó vira um quadro", () => {
    expect(tailnetCard(status()).kind).toBe("off");
    expect(tailnetCard(status({ node: { state: "starting" } })).kind).toBe("starting");
    expect(tailnetCard(status({ node: { state: "running", me: {} as never } })).kind).toBe("on");
    expect(tailnetCard(status({ node: { state: "failed", reason: "integrity" } }))).toEqual({
      kind: "failed",
      reason: "integrity",
    });
  });

  test("login: primeira entrada ou expirado, pelo `relogin` do core", () => {
    const url = "https://login.tailscale.com/a/0000synthetic";
    const node = { state: "needsLogin" as const, url };
    expect(tailnetCard(status({ node }))).toEqual({ kind: "login", url });
    expect(tailnetCard(status({ node, relogin: true }))).toEqual({ kind: "expired", url });
  });

  test("o interruptor acende em tudo menos desligado", () => {
    expect(switchOn(tailnetCard(status()))).toBe(false);
    expect(switchOn(tailnetCard(status({ node: { state: "starting" } })))).toBe(true);
    expect(switchOn({ kind: "hidden" })).toBe(false);
  });

  test("o host da URL de login sai separado", () => {
    expect(splitLoginUrl("https://login.tailscale.com/a/0000synthetic")).toEqual({
      host: "https://login.tailscale.com",
      rest: "/a/0000synthetic",
    });
  });

  test("dias até o login expirar", () => {
    const now = Date.parse("2026-01-01T00:00:00Z");
    expect(daysUntil("2026-01-03T12:00:00Z", now)).toBe(3);
    expect(daysUntil("2025-12-31T00:00:00Z", now)).toBeNull();
    expect(daysUntil(null, now)).toBeNull();
  });

  test("motivo de falha conhecido ou genérico", () => {
    expect(nodeFailureKey("integrity")).toBe("tailnetFailIntegrity");
    expect(nodeFailureKey("up:timeout")).toBe("tailnetFailGeneric");
    expect(nodeFailureKey("busy")).toBe("tailnetFailBusy");
  });
});

describe("aparelhos pareados (T2)", () => {
  test("três estados", () => {
    expect(deviceState(device({ connectedHere: 2 }))).toBe("connected");
    expect(deviceState(device())).toBe("paired");
    expect(deviceState(device({ needsRepair: true, connectedHere: 1 }))).toBe("repair");
  });

  test("conta quem está conectado aqui agora", () => {
    expect(connectedDevices([device({ connectedHere: 2 }), device(), device({ connectedHere: 1 })])).toBe(2);
  });

  test("a direção diz quem se revoga e quem vira cartão em Conexões (Q4)", () => {
    const incoming = device({ access: "incoming" });
    const outgoing = device({ access: "outgoing" });
    const both = device({ access: "both" });
    expect([incoming, outgoing, both].map(accessesThis)).toEqual([true, false, true]);
    expect([incoming, outgoing, both].map(reachableFromHere)).toEqual([false, true, true]);
  });

  test("só a lista que não abre oferece recomeçar", () => {
    expect(pairingsBroken("pairings_corrupt")).toBe(true);
    expect(pairingsBroken("pairings_version")).toBe(true);
    expect(pairingsBroken("pairings_full")).toBe(false);
    expect(pairingsBroken("busy")).toBe(false);
    expect(pairingsBroken(null)).toBe(false);
  });
});

describe("pareamento (T3)", () => {
  const ev = (phase: object, attempt = 7) =>
    ({ type: "event", now: 1_000, event: { attempt, side: "respond", ...phase } }) as const;

  test("janela, código, confirmação e pareado", () => {
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    expect(s.step).toBe("waiting");
    s = pairReducer(s, ev({ phase: "waiting", expiresInMs: 120_000 }) as never);
    expect(s.deadline).toBe(121_000);
    expect(s.window).toBe(120_000);
    // Confirmar antes do código não existe.
    expect(pairReducer(s, { type: "confirmed" }).confirmed).toBe(false);
    s = pairReducer(s, ev({ phase: "sas", code: "482913", peerName: "tyba-p2w7" }) as never);
    expect(s).toMatchObject({ step: "sas", sas: "482913", peerName: "tyba-p2w7", deadline: 121_000 });
    s = pairReducer(s, { type: "confirmed" });
    expect(s.confirmed).toBe(true);
    s = pairReducer(s, ev({ phase: "paired", device: device() }) as never);
    expect(s.step).toBe("paired");
    expect(s.device?.name).toBe("work-laptop");
  });

  test("evento de outra tentativa não muda nada; fim não volta atrás", () => {
    const s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    expect(pairReducer(s, ev({ phase: "failed", code: "cancelled" }, 8) as never)).toBe(s);
    const failed = pairReducer(s, ev({ phase: "failed", code: "window_expired" }) as never);
    expect(failed.failure).toBe("window_expired");
    expect(pairReducer(failed, ev({ phase: "sas", code: "1", peerName: null }) as never)).toBe(failed);
  });

  test("conexão a mais recusada fica anotada e a tentativa segue", () => {
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    s = pairReducer(s, ev({ phase: "refused", code: "window_closed" }) as never);
    expect(s.step).toBe("waiting");
    expect(s.refused).toEqual(["window_closed"]);
  });

  test("código em dois grupos de 3", () => {
    expect(sasGroups("482913")).toEqual(["482", "913"]);
    expect(sasGroups("7")).toEqual(["000", "007"]);
  });

  test("contagem da janela", () => {
    expect(countdown(121_000, 120_000, 19_000)).toEqual({ text: "1:42", left: 0.85 });
    expect(countdown(1_000, 120_000, 5_000)).toEqual({ text: "0:00", left: 0 });
  });

  test("cada falha tem tom e texto próprios", () => {
    expect(pairFailure("cancelled", "respond")).toMatchObject({ tone: "amber", title: "tailnetPairCancelledTitle" });
    expect(pairFailure("remote_cancelled", "initiate").title).toBe("tailnetPairPeerCancelledTitle");
    expect(pairFailure("window_expired", "respond")).toMatchObject({ tone: "amber", icon: "hourglass" });
    expect(pairFailure("refused:other_user", "respond")).toMatchObject({
      tone: "red",
      icon: "prohibit",
      title: "tailnetPairRefusedOtherUser",
    });
    expect(pairFailure("handshake:closed", "initiate").title).toBe("tailnetPairNoWindowTitle");
    // L: nome que não existe no tailnet não é "recusou".
    expect(pairFailure("dial:dial_failed", "initiate").title).toBe("tailnetPairNotFoundTitle");
    // G: quem disca recusou o outro pelo WhoIs: sem "a janela fechou".
    expect(pairFailure("refused:other_user", "initiate")).toMatchObject({
      title: "tailnetPairNotYoursOtherUser",
      body: "tailnetPairNotYoursBody",
    });
    expect(pairFailure("refused:other_user", "respond").body).toBe("tailnetPairRefusedBody");
    expect(pairFailure("handshake:closed", "respond").title).toBe("tailnetPairFailedTitle");
  });
});

describe("recusa do core", () => {
  test("lê o motivo do AppError do tailnet", () => {
    expect(failureReason({ code: "tailnet.failed", params: { reason: "pairings_corrupt" } })).toBe(
      "pairings_corrupt",
    );
    expect(failureReason(JSON.stringify({ code: "tailnet.disabled", params: {} }))).toBe("disabled");
    expect(failureReason({ code: "other", params: { reason: "x" } })).toBeNull();
    expect(failureReason("texto solto")).toBeNull();
  });
});

describe("gate do T7a", () => {
  const ev = (phase: object, attempt = 7) =>
    ({ type: "event", now: 1_000, event: { attempt, side: "respond", ...phase } }) as const;

  test("J: a recusa a mais segue visível em espera, código e pareado", () => {
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    s = pairReducer(s, ev({ phase: "refused", code: "window_closed" }) as never);
    s = pairReducer(s, ev({ phase: "sas", code: "482913", peerName: "tyba-p2w7", peerLogin: "alex@example.com" }) as never);
    expect(s.refused).toEqual(["window_closed"]);
    s = pairReducer(s, ev({ phase: "refused", code: "refused:other_user" }) as never);
    s = pairReducer(s, ev({ phase: "paired", device: device() }) as never);
    expect(s.step).toBe("paired");
    expect(s.refused).toEqual(["window_closed", "refused:other_user"]);
  });

  test("K: o evento que chega antes do id é guardado, também na segunda janela", () => {
    const e = { attempt: 9, side: "respond", phase: "waiting", expiresInMs: 120_000 } as const;
    // Segunda janela: ainda há o id velho (7), mas o `invoke` não voltou.
    expect(routePairEvent(true, 7, e, "respond")).toBe("buffer");
    expect(routePairEvent(false, null, e, "respond")).toBe("buffer");
    expect(routePairEvent(false, 9, e, "respond")).toBe("apply");
    expect(routePairEvent(false, 9, e, "initiate")).toBe("drop");
    // Diálogo único (2.2, Q2): sem a direção escolhida, nada é deste diálogo.
    expect(routePairEvent(true, null, e, null)).toBe("drop");
    expect(routePairEvent(false, 9, e, null)).toBe("drop");
    // E o `waiting` guardado, aplicado depois do `begin`, liga a contagem.
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 9 });
    s = pairReducer(s, { type: "event", event: e, now: 0 });
    expect(s.deadline).toBe(120_000);
  });

  test("H e I: conta do par e o outro lado já confirmou", () => {
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    s = pairReducer(s, ev({ phase: "sas", code: "482913", peerName: "tyba-p2w7", peerLogin: "alex@example.com" }) as never);
    expect(s.peerLogin).toBe("alex@example.com");
    expect(s.peerConfirmed).toBe(false);
    s = pairReducer(s, ev({ phase: "peerConfirmed" }) as never);
    expect(s.peerConfirmed).toBe(true);
  });

  test("E: só erro de conteúdo recomeça a lista", () => {
    expect(pairingsResettable("pairings_corrupt")).toBe(true);
    expect(pairingsResettable("pairings_version")).toBe(true);
    expect(pairingsResettable("pairings_file")).toBe(false);
    expect(pairingsBroken("pairings_file")).toBe(true);
  });
});

const hereRow = (over: Partial<TailnetHere> = {}): TailnetHere => ({
  sessionId: "s1",
  device: "tailnet:aa",
  name: "work-laptop",
  login: "alex@example.com",
  label: null,
  opened: false,
  here: false,
  since: null,
  ...over,
});

describe("nome do aparelho (T7b)", () => {
  test("o nome que o dono deu vence o do nó, que vence o id", () => {
    expect(deviceName(device({ label: "studio-mac" }))).toBe("studio-mac");
    expect(deviceName(device())).toBe("work-laptop");
    expect(deviceName(device({ name: null }))).toBe("nSynth1");
  });

  test("o tamanho conta como o core: emoji composto é um ou dois char, não quatro unidades", () => {
    expect(labelLength("  mac  ")).toBe(3);
    // U+2699 U+FE0F: dois char no core, dois aqui.
    expect(labelLength("⚙️")).toBe(2);
    // Um emoji fora do BMP: um char (duas unidades UTF-16).
    expect(labelLength("💻")).toBe(1);
    expect("💻".repeat(LABEL_MAX).length).toBe(LABEL_MAX * 2);
    expect(labelLength("💻".repeat(LABEL_MAX))).toBe(LABEL_MAX);
  });

  test("a tela de SAS mostra o nome que veio no pareamento", () => {
    const ev = (phase: object) =>
      ({ type: "event", now: 1_000, event: { attempt: 7, side: "respond", ...phase } }) as const;
    let s = pairReducer(PAIR_START, { type: "begin", attempt: 7 });
    s = pairReducer(
      s,
      ev({ phase: "sas", code: "482913", peerName: "tyba-p2w7", peerLabel: "work-laptop", peerLogin: null }) as never,
    );
    expect(s).toMatchObject({ peerName: "tyba-p2w7", peerLabel: "work-laptop" });
  });

  test("versão diferente do outro lado tem texto próprio", () => {
    expect(pairFailure("peer_version", "initiate")).toMatchObject({ title: "tailnetPairVersionTitle" });
  });
});

describe("revogar nomeia as sessões (T7b)", () => {
  test("só as que ele abriu aqui caem", () => {
    const here = [
      hereRow({ sessionId: "a", opened: true, label: "build · api" }),
      hereRow({ sessionId: "b", here: true }),
      hereRow({ sessionId: "c", device: "tailnet:bb", opened: true }),
    ];
    expect(revokedSessions(here, "tailnet:aa").map((h) => h.sessionId)).toEqual(["a"]);
  });
});

describe("quem está aqui (T4g)", () => {
  test("agrupa por aparelho, com a primeira entrada e as sessões", () => {
    const here = [
      hereRow({ sessionId: "a", here: true, since: 200 }),
      hereRow({ sessionId: "b", here: true, since: 100 }),
      hereRow({ sessionId: "c", opened: true }),
      hereRow({ sessionId: "d", device: "tailnet:bb", name: null, here: true, since: 50 }),
    ];
    expect(presentDevices(here)).toEqual([
      { device: "tailnet:bb", name: null, login: "alex@example.com", since: 50, sessions: ["d"] },
      { device: "tailnet:aa", name: "work-laptop", login: "alex@example.com", since: 100, sessions: ["a", "b"] },
    ]);
    expect(presentIn(here, "c")).toEqual([]);
    expect(presentIn(here, "a").map((h) => h.device)).toEqual(["tailnet:aa"]);
    expect(presentDevices([])).toEqual([]);
  });

  test("a hora sai em HH:MM local", () => {
    const at = new Date(2026, 0, 2, 9, 5).getTime() / 1000;
    expect(clockTime(at)).toBe("09:05");
  });
});

describe("aparelhos em Conexões (T4a/T4b)", () => {
  test("Abrir com aba daqui, Conectar sem, Parear com o nó trocado", () => {
    expect(deviceAction(device(), 1)).toBe("open");
    expect(deviceAction(device(), 0)).toBe("connect");
    expect(deviceAction(device({ needsRepair: true }), 3)).toBe("pair");
  });

  test("só o prefixo do tailnet conta como aparelho", () => {
    expect(isTailnetHost("tailnet:ab")).toBe(true);
    expect(isTailnetHost("host-1")).toBe(false);
    expect(isTailnetHost(null)).toBe(false);
  });

  test("as abas no ar de cada aparelho, sem SSH nem encerradas", () => {
    const remote = (id: string, host: string, over: Partial<Session> = {}) =>
      ({
        id,
        kind: { type: "remote", host_id: host },
        status: { state: "running" },
        connection: "live",
        ...over,
      }) as unknown as Session;
    const sessions = [
      remote("1", "tailnet:aa"),
      remote("2", "tailnet:aa", { connection: "dropped" } as never),
      remote("3", "tailnet:aa", { status: { state: "exited", code: 0 } } as never),
      remote("4", "host-1"),
      remote("5", "tailnet:bb"),
    ];
    const live = liveTailnetSessions(sessions);
    expect(live.get("tailnet:aa")).toEqual(["1"]);
    expect(live.get("tailnet:bb")).toEqual(["5"]);
    expect(live.has("host-1")).toBe(false);
  });

  test("Abrir não lista as mortas nem as do Orbit de lá", () => {
    const s = (id: string, over: Partial<RemoteSession> = {}): RemoteSession => ({
      id,
      cols: 80,
      rows: 24,
      alive: true,
      exit_code: null,
      attached: false,
      ...over,
    });
    expect(openableSessions([s("a"), s("b", { alive: false }), s("c", { orbit: true })]).map((x) => x.id)).toEqual([
      "a",
    ]);
  });
});

describe("sessão do aparelho na lateral", () => {
  const dev = `tailnet:${"cd".repeat(32)}`;

  test("o aparelho do workspace vem da sessão remote com tailnet:", () => {
    expect(
      tailnetHostOf([{ type: "shell" }, undefined, { type: "remote", host_id: dev }]),
    ).toBe(dev);
  });

  test("remote de host SSH (R2), ssh e container não viram aparelho", () => {
    expect(
      tailnetHostOf([
        { type: "remote", host_id: "host-build" },
        { type: "ssh", host_id: "host-build" },
        { type: "container", host_id: "host-build", container_id: "c1" },
        { type: "shell" },
        null,
      ]),
    ).toBeNull();
    expect(tailnetHostOf([])).toBeNull();
  });

  test("o grupo leva o nome do card de Conexões; sem o aparelho na lista, o genérico", () => {
    const list = [device({ id: dev, label: "studio-mac" }), device()];
    expect(tailnetDeviceLabel(dev, list, "aparelho")).toBe("studio-mac");
    expect(tailnetDeviceLabel(device().id, list, "aparelho")).toBe("work-laptop");
    expect(tailnetDeviceLabel(`tailnet:${"ef".repeat(32)}`, list, "aparelho")).toBe("aparelho");
    expect(tailnetDeviceLabel(dev, [], "aparelho")).toBe("aparelho");
  });
});
