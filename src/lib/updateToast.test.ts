import { describe, expect, test } from "bun:test";

import type { UpdateInstall, UpdateStatus } from "./ipc";
import { newerInstall, updateToastView } from "./updateToast";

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
    const ready: UpdateInstall = { seq: 2, state: "ready", version: "2.2.0", terminals: "closed" };
    expect(updateToastView(status(true), ready)).toEqual({ kind: "hidden" });
  });

  test("onde só há aviso: o toast de sempre", () => {
    expect(updateToastView(status(), none)).toEqual({ kind: "notice", version: "2.2.0" });
    expect(updateToastView(status(), null)).toEqual({ kind: "notice", version: "2.2.0" });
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
    };
    expect(updateToastView(status(), ready)).toEqual({
      kind: "ready",
      version: "2.2.1",
      terminals: "not_restored",
    });
  });

  test("download falhou: volta o aviso", () => {
    const failed: UpdateInstall = { seq: 2, state: "error", version: "2.2.0", message: "rede" };
    expect(updateToastView(status(), failed)).toEqual({ kind: "notice", version: "2.2.0" });
  });
});

describe("newerInstall", () => {
  test("fica o de seq maior, chegue em que ordem chegar", () => {
    const downloading: UpdateInstall = { seq: 1, state: "downloading", version: "2.2.0" };
    const ready: UpdateInstall = { seq: 2, state: "ready", version: "2.2.0", terminals: "closed" };
    expect(newerInstall(null, downloading)).toBe(downloading);
    expect(newerInstall(downloading, ready)).toBe(ready);
    expect(newerInstall(ready, downloading)).toBe(ready);
  });
});
