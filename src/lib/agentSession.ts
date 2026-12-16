import type { AgentRepoConfig, CreateSessionOpts, ProfileMode } from "./ipc";

/** O `.tyba/config.toml` do repo pede consentimento: ele escolhe o agente
 * padrão e põe snippets (comandos) na paleta. Sem nada disso, ou já
 * consentido, nada a perguntar. */
export function needsConsentPrompt(config: AgentRepoConfig | null): boolean {
  if (config === null || config.consent === true) return false;
  return config.default_agent !== null || config.snippets.length > 0;
}

export type ConsentDecision = "allow" | "skip";

export interface ConsentOutcome {
  persist: boolean;
  config: AgentRepoConfig;
}

export function applyConsentDecision(
  config: AgentRepoConfig,
  decision: ConsentDecision,
): ConsentOutcome {
  if (decision === "allow") {
    return { persist: true, config: { ...config, consent: true } };
  }
  return { persist: false, config: { ...config, consent: false } };
}

export type AgentRunnerId = "claude_code" | "codex";

export function runnerFromDefault(
  value: string | null | undefined,
): AgentRunnerId | null {
  if (value === "codex") return "codex";
  if (value === "claude" || value === "claude_code") return "claude_code";
  return null;
}

/** A preferência de review é uma linha de comando (`claude`, `codex --flag`), mas
 * uma sessão de agente exige o runner do core — é ele que carrega os hooks. Casa pelo binário, ignorando argumentos; o que não for
 * reconhecido cai no Claude Code, que é o default do produto. */
export function runnerFromCommand(
  command: string | null | undefined,
): AgentRunnerId {
  const binary = (command ?? "").trim().split(/\s+/)[0] ?? "";
  const name = binary.split("/").pop()?.toLowerCase() ?? "";
  return name === "codex" ? "codex" : "claude_code";
}

export interface AgentSessionParams {
  cwd: string;
  task: string;
  runner?: AgentRunnerId;
  cols?: number;
  rows?: number;
  /** O modo de perfil escolhido no ⌘T, quando a sessão nasce de lá. */
  profileMode?: ProfileMode;
}

export function buildAgentSessionOpts(
  params: AgentSessionParams,
): CreateSessionOpts {
  return {
    kind: { type: "agent", runner: params.runner ?? "claude_code" },
    title: params.task,
    cwd: params.cwd,
    cols: params.cols ?? 100,
    rows: params.rows ?? 30,
    worktree_task: params.task,
    ...(params.profileMode ? { profile_mode: params.profileMode } : {}),
  };
}

/** O agente padrão do repo, só depois do consentimento; antes dele vale o
 * padrão do app (`null`). */
export function repoDefaultRunner(
  config: AgentRepoConfig | null,
): AgentRunnerId | null {
  return config?.consent === true ? runnerFromDefault(config.default_agent) : null;
}
