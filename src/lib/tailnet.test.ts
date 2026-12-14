import { describe, expect, test } from "bun:test";

import type { TailnetDevice, TailnetStatus } from "./ipc";
import {
  PAIR_START,
  connectedDevices,
  countdown,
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
  stableNodeId: "nSynth1",
  login: "alex@example.com",
  createdAt: 1,
  lastUsedAt: null,
  needsRepair: false,
  connectedHere: 0,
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
