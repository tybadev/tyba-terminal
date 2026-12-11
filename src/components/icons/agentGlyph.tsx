import { AgentIcon } from "./AgentIcon";
import { ClaudeIcon } from "./ClaudeIcon";
import { OpenAIIcon } from "./OpenAIIcon";

/** O glifo do agente pelo nome do binário: o da barra lateral, do pane e da aba. */
export function agentGlyph(label: string, size = 16): React.ReactNode {
  if (label === "claude")
    return (
      <ClaudeIcon
        size={size}
        className="shrink-0"
        style={{ color: "#d97757" }}
      />
    );
  if (label === "codex")
    return <OpenAIIcon size={size} className="shrink-0 text-tyba-text" />;
  return <AgentIcon size={size} className="shrink-0" />;
}
