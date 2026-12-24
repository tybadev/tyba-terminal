import { describe, expect, test } from "bun:test";

import type { UpdateInstall, UpdateStatus } from "./ipc";
import { listenThenRead, newerInstall, updateToastView } from "./updateToast";

const none: UpdateInstall = { seq: 0, state: "none" };

function status(dismissed = false, install: UpdateInstall = none): UpdateStatus {
  return {
    info: { version: "2.2.0", url: "https://example.test/r", published_at: null },
    dismissed,
    install,
  };
}

describe("updateToastView", () => {
  test("sem versão nova ou dispensada: nada", () => {
    expect(updateToastView(null, none)).toEqual({ kind: "hidden" });
    const ready: UpdateInstall = { seq: 2, state: "ready", version: "2.2.0", terminals: "closed", admin_password: false };
    expect(updateToastView(status(true), ready)).toEqual({ kind: "hidden" });
  });

  test("onde só há aviso: o toast de sempre", () => {
    expect(updateToastView(status(), none)).toEqual({
      kind: "notice",
      version: "2.2.0",
      failed: false,
    });
    expect(updateToastView(status(), null)).toEqual({
      kind: "notice",
      version: "2.2.0",
      failed: false,
    });
  });

  test("baixando: silencioso", () => {
    const downloading: UpdateInstall = { seq: 1, state: "downloading", version: "2.2.0" };
    expect(updateToastView(status(), downloading)).toEqual({ kind: "hidden" });
  });

  test("pronta: a versão baixada e o que acontece com os terminais", () => {
    const ready: UpdateInstall = {
      seq: 2,
      state: "ready",
      version: "2.2.1",
      terminals: "not_restored",
      admin_password: false,
    };
    expect(updateToastView(status(), ready)).toEqual({
      kind: "ready",
      version: "2.2.1",
      terminals: "not_restored",
      adminPassword: false,
    });
  });

  test("pronta de pacote: avisa do pedido de senha", () => {
    const ready: UpdateInstall = {
      seq: 2,
      state: "ready",
      version: "2.2.1",
      terminals: "not_restored",
      admin_password: true,
    };
    expect(updateToastView(status(), ready)).toMatchObject({ kind: "ready", adminPassword: true });
  });

  test("download falhou: volta o aviso, com o texto da falha", () => {
    const failed: UpdateInstall = { seq: 2, state: "error", version: "2.2.0", message: "rede" };
    expect(updateToastView(status(), failed)).toEqual({
      kind: "notice",
      version: "2.2.0",
      failed: true,
    });
  });
});

describe("newerInstall", () => {
  test("fica o de seq maior, chegue em que ordem chegar", () => {
    const downloading: UpdateInstall = { seq: 1, state: "downloading", version: "2.2.0" };
    const ready: UpdateInstall = { seq: 2, state: "ready", version: "2.2.0", terminals: "closed", admin_password: false };
    expect(newerInstall(null, downloading)).toBe(downloading);
    expect(newerInstall(downloading, ready)).toBe(ready);
    expect(newerInstall(ready, downloading)).toBe(ready);
  });
});

describe("listenThenRead", () => {
  const tick = () => new Promise((r) => setTimeout(r, 0));

  test("lê só depois de o listen estar de pé", async () => {
    const order: string[] = [];
    let resolveListen: (un: () => void) => void = () => {};
    const cleanup = listenThenRead(
      () =>
        new Promise((r) => {
          resolveListen = r;
        }),
      () => order.push("read"),
    );
    await tick();
    expect(order).toEqual([]);
    order.push("listening");
    resolveListen(() => order.push("unlisten"));
    await tick();
    expect(order).toEqual(["listening", "read"]);
    cleanup();
    expect(order).toEqual(["listening", "read", "unlisten"]);
  });

  test("desmontado antes do listen: solta a escuta e não lê", async () => {
    const order: string[] = [];
    let resolveListen: (un: () => void) => void = () => {};
    const cleanup = listenThenRead(
      () =>
        new Promise((r) => {
          resolveListen = r;
        }),
      () => order.push("read"),
    );
    cleanup();
    resolveListen(() => order.push("unlisten"));
    await tick();
    expect(order).toEqual(["unlisten"]);
  });

  test("listen falhou: ainda lê o estado", async () => {
    const order: string[] = [];
    listenThenRead(
      () => Promise.reject(new Error("sem ipc")),
      () => order.push("read"),
    );
    await tick();
    expect(order).toEqual(["read"]);
  });
});
