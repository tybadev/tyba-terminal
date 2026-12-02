// Ponte do OpenCode para o TYBA, gravada por sessão (agent/opencode_hooks.rs).
// Cada evento vira o payload de hook que o `tyba _hook --observe` já entende:
// o turno (UserPromptSubmit/Stop) só observa; o PreToolUse leva o
// guarda-corpo, e o `deny` dele vira exceção, que o OpenCode trata como
// ferramenta recusada. Sem dependências: só `node:child_process`.
import { spawn, spawnSync } from "node:child_process";

const TYBA = "__TYBA_EXE__";
const ARGS = ["_hook", "--observe"];

// Observação: nunca espera o TYBA.
function send(payload) {
  try {
    const child = spawn(TYBA, ARGS, { stdio: ["pipe", "ignore", "ignore"] });
    child.on("error", () => {});
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(payload));
  } catch {}
}

export const TybaHooks = async ({ directory }) => {
  const children = new Set();
  let busy = false;
  const hook = (name, extra) => send({ hook_event_name: name, cwd: directory, ...extra });
  hook("SessionStart", {});
  return {
    event: async ({ event }) => {
      const p = event.properties || {};
      if (event.type === "session.created" && p.info && p.info.parentID) children.add(p.info.id);
      // Sessão filha é subagente (ferramenta task): o turno é o da principal.
      if (!p.sessionID || children.has(p.sessionID)) return;
      const session_id = p.sessionID;
      if (event.type === "session.status" && p.status && p.status.type === "busy" && !busy) {
        busy = true;
        hook("UserPromptSubmit", { session_id });
      } else if (event.type === "session.error" && busy) {
        busy = false;
        const aborted = p.error && p.error.name === "MessageAbortedError";
        hook(aborted ? "Interrupt" : "StopFailure", { session_id });
      } else if (event.type === "session.idle" && busy) {
        busy = false;
        hook("Stop", { session_id });
      }
    },
    // Guarda-corpo: síncrono, porque a recusa tem de chegar antes de a
    // ferramenta rodar. Falha do hook nunca recusa (igual ao Claude/Codex).
    "tool.execute.before": async (input, output) => {
      const payload = {
        hook_event_name: "PreToolUse",
        session_id: input.sessionID,
        cwd: directory,
        tool_name: input.tool,
        tool_input: output.args,
      };
      let reason;
      try {
        const r = spawnSync(TYBA, ARGS, { input: JSON.stringify(payload), timeout: 10000 });
        const out = JSON.parse(String(r.stdout || "").trim() || "{}").hookSpecificOutput;
        if (out && out.permissionDecision === "deny") reason = out.permissionDecisionReason;
      } catch {}
      if (reason) throw new Error(reason);
    },
  };
};
