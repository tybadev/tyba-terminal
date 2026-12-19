import type { CliInstallReport } from "./ipc";

/** O que a linha "Comando tyba no sistema" mostra para um estado do core
 *  (quadro Configurações › CLI, S1–S3). Só desenho: a decisão é do core. */
export interface CommandView {
  tone: "green" | "faint" | "amber" | "red";
  hollow: boolean;
  /** Chave i18n do estado. */
  status: string;
  /** Botão principal: instalar (glass), reinstalar (glass) ou remover (ghost). */
  action: "install" | "reinstall" | "remove" | null;
  /** Aviso embaixo da linha (chave i18n), com `target` quando houver. */
  note: string | null;
  /** Mostra a linha do shell com Copiar (S3). */
  pathHint: boolean;
}

export function commandView(report: CliInstallReport): CommandView {
  const c = report.command;
  switch (c.kind) {
    case "not_installed":
      return { tone: "faint", hollow: true, status: "cliNotInstalled", action: "install", note: null, pathHint: false };
    case "installed":
      return report.on_path
        ? { tone: "green", hollow: false, status: "cliInstalled", action: "remove", note: null, pathHint: false }
        : { tone: "amber", hollow: true, status: "cliOffPath", action: "remove", note: null, pathHint: true };
    case "other_app":
      return {
        tone: "amber",
        hollow: true,
        status: "cliOtherApp",
        action: "reinstall",
        note: "cliOtherAppNote",
        pathHint: !report.on_path,
      };
    case "broken":
      return { tone: "red", hollow: false, status: "cliBroken", action: "reinstall", note: "cliBrokenNote", pathHint: false };
    case "foreign":
      return { tone: "amber", hollow: true, status: "cliForeign", action: null, note: "cliForeignNote", pathHint: false };
    case "move_app_first":
      return { tone: "amber", hollow: true, status: "cliMoveApp", action: null, note: "cliMoveAppNote", pathHint: false };
    case "unsupported":
      return { tone: "faint", hollow: true, status: "cliUnsupported", action: null, note: "cliUnsupportedNote", pathHint: false };
  }
}

/** O caminho do outro app, quando o estado tem um. */
export function commandTarget(report: CliInstallReport): string | null {
  const c = report.command;
  return c.kind === "other_app" || c.kind === "broken" ? c.target : null;
}

/** O bloco "Experimente": o que o Copiar leva (sem os comentários). */
export const TRY_LINES: { cmd: string; note: string }[] = [
  { cmd: "tyba ls", note: "cliTryLs" },
  { cmd: "tyba run --wait -- bun test", note: "cliTryRun" },
  { cmd: "tyba capture 2 --lines 40", note: "cliTryCapture" },
];
export const TRY_COPY = TRY_LINES.map((l) => l.cmd).join("\n");

/** Os comandos por tarefa (quadro: grupo "Comandos"). */
export const COMMAND_GROUPS: { title: string; commands: string[] }[] = [
  { title: "cliCmdSee", commands: ["ls", "session ls", "tab ls", "pane ls", "whoami", "hosts"] },
  { title: "cliCmdRead", commands: ["capture <pane>", "events", "wait <pane>"] },
  { title: "cliCmdRun", commands: ["run -- <cmd>", "new-tab [-- <cmd>]", "split [--right|--down] [-- <cmd>]"] },
  { title: "cliCmdSend", commands: ["send <pane> <text>"] },
  { title: "cliCmdLayout", commands: ["focus", "resize", "swap", "move", "close", "zoom", "rename"] },
];
