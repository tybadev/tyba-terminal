// Ponte do OpenCode para o TYBA (agent/opencode_hooks.rs). Cada evento vira
// o payload de hook que o `tyba _hook --observe` já entende: o turno
// (UserPromptSubmit/Stop) e o pedido de permissão só observam; o PreToolUse
// leva o guarda-corpo, e o `deny` dele vira exceção, que o OpenCode trata
// como ferramenta recusada. Sem dependências: só `node:child_process`.
import { spawn, spawnSync } from "node:child_process";

const TYBA = "__TYBA_EXE__";
const ARGS = ["_hook", "--observe"];
// Um `tyba _hook` preso não segura a fila para sempre.
const SEND_TIMEOUT_MS = 5000;

// Observação: nunca espera o TYBA, mas manda um evento por vez, na ordem —
// cada `tyba _hook` é uma conexão própria e o core atende em paralelo, então
// dois processos juntos poderiam chegar trocados (um UserPromptSubmit
// atrasado reabrindo o turno depois do Stop).
let queue = Promise.resolve();
function send(payload) {
  queue = queue.then(
    () =>
      new Promise((resolve) => {
        const timer = setTimeout(resolve, SEND_TIMEOUT_MS);
        const done = () => {
          clearTimeout(timer);
          resolve();
        };
        try {
          const child = spawn(TYBA, ARGS, { stdio: ["pipe", "ignore", "ignore"] });
          child.on("error", done);
          child.on("exit", done);
          child.stdin.on("error", () => {});
          child.stdin.end(JSON.stringify(payload));
        } catch {
          done();
        }
      }),
  );
}

// O `error` do StopFailure, no vocabulário que o core traduz; o resto vai
// com o nome do OpenCode em snake_case.
const STOP_FAILURE_ERROR = {
  ProviderAuthError: "authentication_failed",
  MessageOutputLengthError: "max_output_tokens",
};
function errorCode(name) {
  return STOP_FAILURE_ERROR[name] || name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
}

export const TybaHooks = async ({ directory }) => {
  const children = new Set();
  // O que o pedido de permissão mostrou, para o PostToolUse da aprovação
  // casar com ele.
  const asked = new Map();
  let busy = false;
  // O último `session.error` desde o busy. Quem fecha o turno é o
  // `session.idle`: depois do ContextOverflowError o OpenCode compacta e
  // segue o mesmo turno.
  let lastError;
  const hook = (name, extra) =>
    send({ hook_event_name: name, cwd: directory, tyba_runner: "opencode", ...extra });
  hook("SessionStart", {});
  return {
    event: async ({ event }) => {
      const p = event.properties || {};
      if (event.type === "session.created" && p.info && p.info.parentID) children.add(p.info.id);
      // Pedido de permissão (também o de um subagente): o nó mostra que
      // precisa do dono. Só observa — quem responde é o dono, no OpenCode.
      if (event.type === "permission.asked") {
        const tool = { tool_name: p.permission, tool_input: { patterns: p.patterns || [] } };
        asked.set(p.id, tool);
        hook("PermissionRequest", { session_id: p.sessionID, ...tool });
        return;
      }
      if (event.type === "permission.replied") {
        const tool = asked.get(p.requestID);
        asked.delete(p.requestID);
        // Recusa não manda nada, como no Claude: o turno segue ou fecha.
        if (tool && p.reply !== "reject") hook("PostToolUse", { session_id: p.sessionID, ...tool });
        return;
      }
      // Sessão filha é subagente (ferramenta task): o turno é o da principal.
      if (!p.sessionID || children.has(p.sessionID)) return;
      const session_id = p.sessionID;
      if (event.type === "session.status" && p.status && p.status.type === "busy" && !busy) {
        busy = true;
        lastError = undefined;
        hook("UserPromptSubmit", { session_id });
      } else if (event.type === "session.error" && busy) {
        lastError = (p.error && p.error.name) || "UnknownError";
      } else if (event.type === "session.idle" && busy) {
        busy = false;
        const error = lastError;
        lastError = undefined;
        if (!error || error === "ContextOverflowError") hook("Stop", { session_id });
        else if (error === "MessageAbortedError") hook("Interrupt", { session_id });
        else hook("StopFailure", { session_id, error: errorCode(error) });
      }
    },
    // Guarda-corpo: síncrono, porque a recusa tem de chegar antes de a
    // ferramenta rodar, e depois dos eventos já na fila, para não passar na
    // frente deles. Falha do hook nunca recusa (igual ao Claude/Codex).
    "tool.execute.before": async (input, output) => {
      await queue;
      const payload = {
        hook_event_name: "PreToolUse",
        session_id: input.sessionID,
        cwd: directory,
        tyba_runner: "opencode",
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
