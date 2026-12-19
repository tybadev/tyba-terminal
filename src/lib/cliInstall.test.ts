import { describe, expect, test } from "bun:test";

import { commandTarget, commandView, TRY_COPY } from "./cliInstall";
import type { CliInstallReport } from "./ipc";

const report = (command: CliInstallReport["command"], on_path = true): CliInstallReport => ({
  command,
  on_path,
  path_hint: { shell: "zsh", line: 'export PATH="$HOME/.local/bin:$PATH"', rc_file: "~/.zshrc" },
  skill: "not_installed",
});

describe("commandView", () => {
  test("S1: não instalado oferece instalar", () => {
    const v = commandView(report({ kind: "not_installed" }));
    expect([v.status, v.action, v.pathHint]).toEqual(["cliNotInstalled", "install", false]);
  });
  test("S2: instalado e no PATH remove", () => {
    const v = commandView(report({ kind: "installed" }));
    expect([v.tone, v.status, v.action, v.pathHint]).toEqual(["green", "cliInstalled", "remove", false]);
  });
  test("S3: fora do PATH mostra a linha do shell", () => {
    const v = commandView(report({ kind: "installed" }, false));
    expect([v.tone, v.status, v.action, v.pathHint]).toEqual(["amber", "cliOffPath", "remove", true]);
  });
  test("o PATH não importa enquanto não estiver instalado", () => {
    expect(commandView(report({ kind: "not_installed" }, false)).pathHint).toBe(false);
  });
  test("quebrado e outro app reinstalam", () => {
    expect(commandView(report({ kind: "broken", target: "/x" })).action).toBe("reinstall");
    expect(commandView(report({ kind: "other_app", target: "/y" })).action).toBe("reinstall");
    expect(commandTarget(report({ kind: "broken", target: "/x" }))).toBe("/x");
  });
  test("de outro e Windows não têm botão", () => {
    expect(commandView(report({ kind: "foreign" })).action).toBeNull();
    expect(commandView(report({ kind: "unsupported" })).action).toBeNull();
    expect(commandView(report({ kind: "move_app_first" }))).toMatchObject({ action: null, note: "cliMoveAppNote" });
    expect(commandTarget(report({ kind: "foreign" }))).toBeNull();
  });
});

test("Copiar do Experimente leva só os comandos", () => {
  expect(TRY_COPY).toBe("tyba ls\ntyba run --wait -- bun test\ntyba capture 2 --lines 40");
});
