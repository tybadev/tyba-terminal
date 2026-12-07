import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowClockwise, Terminal } from "@phosphor-icons/react";
import { Handle, Position, type NodeProps } from "@xyflow/react";

import { OpenAIIcon } from "@/components/icons/OpenAIIcon";
import {
  ORCHESTRATOR_HANDLE,
  hostedAgentOf,
  nodeDir,
  shownSession,
  shortDir,
  terminalClosedInLive,
  terminalRun,
  terminalStaleVars,
  type NodeKind,
} from "@/lib/orbit";
import { lastNoteWritten, terminalInboxLine } from "@/lib/orbitTalk";
import { LiveChip, NodeDir, NodeFrame, useOrbit, type OrbitFlowNode } from "./NodeFrame";
import { NodeTerminal } from "./NodeTerminal";

type TerminalKind = Extract<NodeKind, { type: "terminal" }>;

const hidden = { opacity: 0, width: 1, height: 1, minWidth: 0, minHeight: 0, border: 0 };

/**
 * Nó Terminal (quadro OrbitTerminal 3): o shell do dono no canvas. Aberto,
 * a cápsula diz "ao vivo" e o corpo é o terminal de verdade; fechado (o nó
 * salvo, ao reabrir o app), o corpo tem só o Abrir — nunca abre sozinho.
 */
export function TerminalNode({ id, data, selected }: NodeProps<OrbitFlowNode>) {
  const { t } = useTranslation();
  const { run, runs, live, graph, graphDir, openTerminal } = useOrbit();
  const node = data.node;
  const kind = node.kind as TerminalKind;
  // Aberto pela sessão ao vivo que o segura, não pelo run à vista.
  const liveRun = terminalRun(runs, id);
  const open = liveRun !== null;
  // Quadro TerminaisAoVivo V4: fechado com a sessão ao vivo seguindo.
  const closedInLive = !open && terminalClosedInLive(runs, id);
  const session = shownSession(kind, run, runs, id, live);
  const dir = nodeDir(kind, graphDir);
  // O claude/codex digitado no shell, com as ferramentas do Orbit (quadro
  // OrbitTerminalTyba, B): o nome na cápsula e o anel trabalhando.
  const hostedAgent = open ? hostedAgentOf(runs, id) : null;
  // Quadro GavetasOrbit O2: variável mudou depois que o shell abriu (o core
  // compara); ele segue com o valor de antes até o dono parar e abrir de novo.
  const staleVars = terminalStaleVars(runs, id);
  // Quadro TerminalConversa: a fila que o claude digitado puxa com
  // orbit_inbox (nada é escrito no shell), a última mensagem que ele mandou
  // e a nota em que escreveu — as linhas do rodapé do nó Agente.
  const inbox = liveRun?.nodes[id]?.inbox ?? 0;
  const inboxLine = terminalInboxLine(liveRun, id, graph.nodes, hostedAgent);
  const sent = liveRun?.nodes[id]?.sent ?? null;
  const wroteIn = lastNoteWritten(id, graph.nodes, graph.edges, liveRun);
  const footer = [
    sent && (
      <div key="sent" className="truncate">
        <span className="text-tyba-amber">{t("orbitSentTo", { name: sent.to })}</span>{" "}
        <span className="text-tyba-text-muted">“{sent.text}”</span>
      </div>
    ),
    wroteIn && (
      <div key="wrote" className="truncate text-tyba-violet">
        {t("orbitWroteIn", { name: wroteIn })}
      </div>
    ),
    inboxLine && (
      <div
        key="inbox"
        className={`truncate ${inboxLine.lost ? "text-tyba-red" : "text-tyba-amber"}`}
        title={inboxLine.lost ? liveRun?.nodes[id]?.undelivered ?? undefined : undefined}
      >
        {t(inboxLine.key, inboxLine.params)}
      </div>
    ),
    open && dir && (
      <div key="dir" className="truncate">
        {shortDir(dir)}
      </div>
    ),
  ].filter(Boolean);
  // Trava o Abrir até o core responder: sem dois cliques abrindo dois shells.
  const [opening, setOpening] = useState(false);
  const openNow = () => {
    if (opening) return;
    setOpening(true);
    void openTerminal(id).finally(() => setOpening(false));
  };

  return (
    <NodeFrame
      id={id}
      node={node}
      selected={selected}
      mark={<Terminal size={14} weight="bold" />}
      markTone={open ? "text-[var(--tyba-primary)]" : "text-tyba-text-muted"}
      ring={hostedAgent ? "working" : open ? "live" : "idle"}
      status={
        open ? (
          <>
            {staleVars.length > 0 && (
              <span
                title={`${t("orbitStaleVarsHint")}: ${staleVars.join(", ")}`}
                className="inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-[7px] text-[10.5px] whitespace-nowrap text-tyba-amber shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber)_45%,transparent)]"
              >
                <ArrowClockwise size={11} />
                {t("orbitStaleVars")}
              </span>
            )}
            {inbox > 0 && (
              <span className="inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-[7px] text-[10.5px] whitespace-nowrap text-tyba-amber shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber)_45%,transparent)]">
                {t("orbitInboxWaiting", { count: inbox })}
              </span>
            )}
            {hostedAgent === "claude" && (
              <span className="shrink-0 text-[11.5px] leading-[20px] text-tyba-amber">✳ claude</span>
            )}
            {hostedAgent === "codex" && (
              <span className="flex shrink-0 items-center gap-1 text-[11.5px] leading-[20px] text-tyba-cyan">
                <OpenAIIcon size={11} />
                codex
              </span>
            )}
            <LiveChip>{t("orbitTerminalLive")}</LiveChip>
          </>
        ) : closedInLive ? (
          // Quadro TerminaisAoVivo V4: o Abrir no cabeçalho ao lado da tinta
          // "fechado"; o corpo fica só com a pasta.
          <>
            <button
              type="button"
              disabled={opening}
              onClick={openNow}
              className="nodrag shrink-0 rounded-[6px] px-2 py-px text-[11px] whitespace-nowrap text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-line)] hover:text-tyba-text disabled:opacity-60"
            >
              {t("orbitTerminalOpen")}
            </button>
            <span className="inline-flex shrink-0 items-center rounded-full bg-tyba-text-muted/[.12] px-2 py-0.5 text-[10.5px] whitespace-nowrap text-tyba-text-muted">
              {t("orbitTerminalClosedTint")}
            </span>
          </>
        ) : (
          false
        )
      }
      meta={footer.length > 0 ? footer : undefined}
      details={[{ label: t("orbitDetailDir"), value: dir ? shortDir(dir) : "" }]}
    >
      {/* Saída invisível das ligações tracejadas até os nós que o claude/codex digitado criou. */}
      <Handle
        type="source"
        id={ORCHESTRATOR_HANDLE}
        position={Position.Right}
        isConnectable={false}
        style={{ ...hidden, top: 20, right: 14 }}
      />
      {session ? (
        <NodeTerminal
          nodeId={id}
          sessionId={session}
          selected={selected}
          tyba
          hostedAgent={hostedAgent}
        />
      ) : (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 bg-tyba-sunken">
          {!closedInLive && (
            <button
              type="button"
              disabled={opening}
              onClick={openNow}
              className="nodrag inline-flex items-center gap-1.5 rounded-full border border-tyba-green/45 bg-tyba-green-tint px-3.5 py-1 text-[12px] font-medium text-tyba-green hover:border-tyba-green disabled:opacity-60"
            >
              <Terminal size={13} weight="bold" />
              {t("orbitTerminalOpen")}
            </button>
          )}
          <NodeDir id={id} kind={kind} />
        </div>
      )}
    </NodeFrame>
  );
}
