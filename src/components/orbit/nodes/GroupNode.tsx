import { createContext, useContext, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowClockwise, ArrowsOut, Stop, UsersThree } from "@phosphor-icons/react";
import { Handle, Position, useConnection, useStore, type Node, type NodeProps } from "@xyflow/react";

import {
  NEW_IN_HANDLE,
  nodeControls,
  OUT_HANDLE,
  runnerName,
  shownSession,
  type OrbitGroup,
  type OrbitNode,
} from "@/lib/orbit";
import { waitingYouOf } from "@/lib/orbitCard";
import {
  MEMBER_LABEL,
  failedMembers,
  groupArrival,
  groupConnection,
  memberState,
  worstState,
  type MemberState,
} from "@/lib/orbitGroups";
import {
  DraftPill,
  EDGE_COLOR,
  NodeRing,
  chipClass,
  inStyle,
  portStyle,
  useOrbit,
} from "./NodeFrame";

export type GroupFlowNode = Node<{ group: OrbitGroup; members: OrbitNode[] }, "orbitGroup">;

/** O que o card do grupo pede à tela (o grupo é do core; a tela só chama). */
export interface GroupActions {
  groups: readonly OrbitGroup[];
  /** ⤢ ou duplo clique: a gaveta do grupo (G4). */
  open: (groupId: string) => void;
  rename: (groupId: string, name: string) => void;
  /** "↻ o que falhou (N)" (G6). */
  rerun: (groupId: string) => void;
  /** O grupo recém-criado nasce com o nome em edição (G1). */
  renaming: string | null;
  setRenaming: (groupId: string | null) => void;
}

export const GroupActionsContext = createContext<GroupActions>({
  groups: [],
  open: () => {},
  rename: () => {},
  rerun: () => {},
  renaming: null,
  setRenaming: () => {},
});

/** O ponto de cada estado (quadro G2): cheio quando roda ou acabou, vazado antes. */
export const MEMBER_DOT: Record<MemberState, string> = {
  run: "bg-[var(--tyba-primary)] tyba-pulse",
  wait: "bg-tyba-amber-fill",
  done: "bg-tyba-text-muted",
  fail: "bg-tyba-red",
  stop: "bg-tyba-text-faint",
  idle: "border-[1.5px] border-tyba-text-faint",
  skip: "border-[1.5px] border-tyba-text-faint",
  saved: "border-[1.5px] border-tyba-text-faint",
};

/** A palavra de cada estado, na cor do canvas. */
export const MEMBER_WORD: Record<MemberState, string> = {
  run: "text-[var(--tyba-primary)]",
  wait: "text-tyba-amber",
  done: "text-tyba-text-muted",
  fail: "text-tyba-red",
  stop: "text-tyba-text-muted",
  idle: "text-tyba-text-faint",
  skip: "text-tyba-text-faint",
  saved: "text-tyba-text-faint",
};

/** O chip do cabeçalho (o estado mais urgente): fundo na cor do estado. */
const CHIP: Record<MemberState, string> = {
  run: "bg-[color-mix(in_srgb,var(--tyba-primary)_12%,transparent)] text-[var(--tyba-primary)]",
  wait: "bg-tyba-amber-tint text-tyba-amber",
  fail: "bg-tyba-red-tint text-tyba-red",
  done: "bg-tyba-text/[.06] text-tyba-text-muted",
  stop: "bg-tyba-text/[.06] text-tyba-text-muted",
  idle: "bg-tyba-text/[.06] text-tyba-text-faint",
  skip: "bg-tyba-text/[.06] text-tyba-text-faint",
  saved: "bg-tyba-text/[.06] text-tyba-text-faint",
};

const RING = {
  wait: "you",
  fail: "failed",
  run: "working",
  done: "done",
} as const;

const iconBtn =
  "nodrag flex size-[26px] shrink-0 items-center justify-center rounded-full text-tyba-text-muted hover:bg-tyba-text/[.08] hover:text-tyba-text disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:bg-transparent";

/** A fileira de pontos do cabeçalho, um por membro, na ordem das linhas. */
export function MemberDots({ states }: { states: readonly MemberState[] }) {
  return (
    <span className="flex shrink-0 items-center gap-[3px]">
      {states.map((s, i) => (
        <i key={i} className={`size-[7px] shrink-0 rounded-full ${MEMBER_DOT[s]}`} />
      ))}
    </span>
  );
}

/**
 * O nó de grupo (quadro GruposOrbit G2): a cápsula do NodeFrame com o ícone
 * de grupo, o nome, a quantidade, a fileira de pontos e o chip do mais
 * urgente; na janela, uma linha por membro. Os membros seguem nós Agente no
 * core (sessão, ↻ e terminal próprios): a linha só mostra o retrato do run.
 */
export function GroupNode({ id, data, selected }: NodeProps<GroupFlowNode>) {
  const { t } = useTranslation();
  const { group, members } = data;
  const {
    run,
    runs,
    live,
    approvals,
    drafts,
    graph,
    integrations,
    setFocusNode,
    restartNode,
    stopNode,
  } = useOrbit();
  const actions = useContext(GroupActionsContext);
  const states = members.map((m) => memberState(run, m.id, approvals.has(m.id)));
  const worst = worstState(states);
  const failed = failedMembers(run, group);
  const running = members.filter((m) => run?.nodes[m.id]?.status === "running");
  const dragging = useStore((s) => s.nodeLookup.get(id)?.dragging === true);

  // Ligação em curso: o grupo aceita? Então acende como o nó (G3).
  const from = useConnection((c) => (c.inProgress ? c.fromNode.id : null));
  const dropKind = useMemo(() => {
    if (!from || from === id) return null;
    const pick = groupConnection(graph.nodes, graph.edges, actions.groups, integrations, from, id);
    return "kind" in pick ? pick.kind : null;
  }, [from, id, graph, actions.groups, integrations]);

  // O rodapé repete o que é urgente: quem espera, quem falhou.
  const waitingIdx = states.indexOf("wait");
  const failIdx = states.indexOf("fail");
  const waitingRun = waitingIdx >= 0 ? waitingYouOf(run?.nodes[members[waitingIdx].id]) : null;
  const failRun = failIdx >= 0 ? run?.nodes[members[failIdx].id] : undefined;
  const arrived = groupArrival(graph, run, group);
  const footer =
    waitingIdx >= 0 ? (
      <span className="min-w-0 flex-1 truncate text-tyba-amber">
        {t("orbitGroupFootWaiting", {
          name: members[waitingIdx].title,
          reason: waitingRun
            ? t(`orbitWaitReason_${waitingRun.reason}`)
            : t("orbitWaitReason_permission"),
        })}
      </span>
    ) : failIdx >= 0 ? (
      <span className="min-w-0 flex-1 truncate text-tyba-red">
        {failRun?.exitCode != null
          ? t("orbitGroupFootExit", { name: members[failIdx].title, code: failRun.exitCode })
          : t("orbitGroupFootFailed", { name: members[failIdx].title })}
      </span>
    ) : worst === "saved" ? (
      <span className="min-w-0 flex-1 truncate text-tyba-text-faint">
        {t("orbitGroupFootSaved")}
      </span>
    ) : arrived ? (
      <span className="min-w-0 flex-1 truncate text-tyba-text-faint">
        {t("orbitGroupFootArrived", arrived)}
      </span>
    ) : (
      <span className="flex-1" />
    );

  const ring = (RING as Record<string, "you" | "failed" | "working" | "done">)[worst] ?? "idle";
  const win = dropKind
    ? "border-tyba-violet shadow-[0_0_0_4px_color-mix(in_srgb,var(--tyba-violet)_22%,transparent)]"
    : dragging
      ? "border-tyba-border shadow-[0_30px_70px_rgba(0,0,0,0.75)]"
      : selected
        ? "border-[var(--tyba-primary)] shadow-[0_0_0_0.5px_var(--tyba-primary),var(--tyba-shadow-md)]"
        : worst === "wait"
          ? "border-tyba-amber-fill shadow-[0_0_0_0.5px_var(--tyba-amber-fill),var(--tyba-shadow-md)]"
          : worst === "fail"
            ? "border-tyba-red/35"
            : "border-[var(--tyba-line)] shadow-[var(--tyba-shadow-sm)] group-hover:border-tyba-text/[.16]";

  return (
    <div
      className={`group relative flex h-full w-full flex-col pt-[22px] font-mono text-tyba-text ${
        dragging ? "rotate-[-0.6deg]" : ""
      }`}
    >
      <Handle
        type="target"
        id={NEW_IN_HANDLE}
        position={Position.Left}
        isConnectableStart={false}
        style={inStyle}
      />
      <Handle
        type="source"
        id={OUT_HANDLE}
        position={Position.Right}
        title={t("orbitOutPort", { kinds: t("orbitEdge_context") })}
        style={portStyle(EDGE_COLOR.context)}
      />
      <div
        className={`absolute top-0 right-3 left-3 z-[1] flex h-11 items-center gap-2 rounded-full border px-1.5 ${
          dragging
            ? "cursor-grabbing shadow-[0_22px_50px_rgba(0,0,0,0.7)]"
            : "cursor-grab [box-shadow:var(--tyba-plate-shadow,var(--tyba-edge),var(--tyba-shadow-lg))]"
        } ${
          dragging
            ? "border-tyba-violet/60"
            : worst === "wait"
              ? "border-tyba-amber/55"
              : worst === "fail"
                ? "border-tyba-red/60"
                : "border-[var(--tyba-line)]"
        } bg-[var(--tyba-glass-section)] backdrop-blur-[28px] backdrop-saturate-150`}
        onDoubleClick={(e) => {
          if ((e.target as Element).closest("button, input")) return;
          actions.open(group.id);
        }}
      >
        <NodeRing state={ring} tone="text-tyba-amber">
          <UsersThree size={14} weight="bold" />
        </NodeRing>
        <GroupTitle group={group} />
        <span className="inline-flex h-5 shrink-0 items-center rounded-[5px] px-1.5 text-[11px] text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]">
          {members.length}
        </span>
        <MemberDots states={states} />
        <span className={`${chipClass} ${CHIP[worst]}`}>
          <i className={`size-[7px] shrink-0 rounded-full ${MEMBER_DOT[worst]}`} />
          {t(MEMBER_LABEL[worst])}
        </span>
        {!dragging && (
          <>
            <span aria-hidden className="h-4 w-px shrink-0 bg-tyba-text/10" />
            {running.length > 0 && (
              <button
                type="button"
                aria-label={t("orbitGroupStop")}
                title={t("orbitGroupStop")}
                onClick={() => running.forEach((m) => stopNode(m.id))}
                className={iconBtn}
              >
                <Stop size={13} weight="fill" />
              </button>
            )}
            <button
              type="button"
              aria-label={t("orbitGroupOpen")}
              title={t("orbitGroupOpen")}
              onClick={() => actions.open(group.id)}
              className={iconBtn}
            >
              <ArrowsOut size={14} />
            </button>
          </>
        )}
      </div>
      <div
        className={`nodrag relative flex min-h-0 flex-1 flex-col overflow-hidden rounded-[14px] border bg-tyba-surface pt-[26px] ${win}`}
      >
        <div className="flex flex-col">
          {members.map((m, i) => {
            const st = states[i];
            const session = shownSession(m.kind, run, runs, m.id, live);
            // ↻ só no run ao vivo, como o do nó solto (`nodeControls().rerun`).
            const again =
              (st === "fail" || st === "stop") && nodeControls(m.kind, run, m.id, live).rerun;
            return (
              <div
                key={m.id}
                // Clique na linha abre a vista do membro, como o ⤢ (decisão do dono).
                onClick={(e) => {
                  if (session && !(e.target as Element).closest("button")) setFocusNode(m.id);
                }}
                className={`flex h-9 items-center gap-2 px-3.5 text-[12px] shadow-[inset_0_-1px_0_var(--tyba-line)] ${
                  session ? "cursor-pointer hover:bg-tyba-text/[.03]" : ""
                }`}
              >
                <i className={`size-[7px] shrink-0 rounded-full ${MEMBER_DOT[st]}`} />
                <span className="min-w-0 truncate font-semibold text-tyba-text">{m.title}</span>
                <span className="shrink-0 text-[11px] text-tyba-text-faint">
                  {m.kind.type === "agent" ? runnerName(m.kind.runner).toLowerCase() : ""}
                </span>
                <span className="min-w-0 flex-1" />
                {drafts.has(m.id) && <DraftPill />}
                <span className={`shrink-0 text-[11.5px] whitespace-nowrap ${MEMBER_WORD[st]}`}>
                  {t(MEMBER_LABEL[st])}
                </span>
                {again && (
                  <button
                    type="button"
                    aria-label={t("orbitGroupRestartOf", { name: m.title })}
                    title={t("orbitGroupRestartOf", { name: m.title })}
                    onClick={() => restartNode(m.id)}
                    className={`${iconBtn} size-[22px] text-tyba-amber`}
                  >
                    <ArrowClockwise size={12} />
                  </button>
                )}
                <button
                  type="button"
                  aria-label={t("orbitGroupTerminalOf", { name: m.title })}
                  title={
                    session
                      ? t("orbitGroupTerminalOf", { name: m.title })
                      : t("orbitGroupNoTerminal", { name: m.title })
                  }
                  disabled={!session}
                  onClick={() => setFocusNode(m.id)}
                  className={`${iconBtn} size-[22px] rounded-[6px] shadow-[inset_0_0_0_1px_var(--tyba-border-field)]`}
                >
                  <ArrowsOut size={11} />
                </button>
              </div>
            );
          })}
        </div>
        <div className="flex min-h-[30px] shrink-0 items-center gap-2 px-3.5 py-1.5 text-[11px]">
          {footer}
          {failed.length > 0 && run && live && (
            <button
              type="button"
              onClick={() => actions.rerun(group.id)}
              className="nodrag inline-flex h-[22px] shrink-0 items-center gap-1 rounded-full px-2 text-[11px] font-medium whitespace-nowrap text-tyba-amber shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber)_55%,transparent)] hover:bg-tyba-amber-tint"
            >
              <ArrowClockwise size={11} />
              {t("orbitGroupRerun", { count: failed.length })}
            </button>
          )}
        </div>
        {dropKind && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-[color-mix(in_srgb,var(--tyba-violet)_10%,transparent)]">
            <span className="rounded-full border border-tyba-violet/60 bg-tyba-surface px-3 py-1 text-[12px] text-tyba-text shadow-[var(--tyba-shadow-md)]">
              {t("orbitDropHere", { kind: t(`orbitEdge_${dropKind}`) })}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}

/** O nome na cápsula: duplo clique renomeia; o grupo novo já nasce em edição (G1). */
function GroupTitle({ group }: { group: OrbitGroup }) {
  const { t } = useTranslation();
  const { rename, renaming, setRenaming } = useContext(GroupActionsContext);
  const editing = renaming === group.id;
  const [draft, setDraft] = useState(group.name);
  const closed = useRef(false);
  const save = () => {
    if (closed.current) return;
    closed.current = true;
    setRenaming(null);
    const name = draft.trim();
    if (name && name !== group.name) rename(group.id, name);
  };
  if (!editing) {
    return (
      <span
        onDoubleClick={(e) => {
          e.stopPropagation();
          closed.current = false;
          setDraft(group.name);
          setRenaming(group.id);
        }}
        className="min-w-[5.5em] flex-1 truncate font-sans text-[14px] font-semibold text-tyba-text"
      >
        {group.name}
      </span>
    );
  }
  return (
    <input
      aria-label={t("orbitGroupRename")}
      autoFocus
      spellCheck={false}
      autoCorrect="off"
      autoCapitalize="off"
      value={draft}
      onChange={(e) => setDraft(e.target.value)}
      onFocus={(e) => {
        closed.current = false;
        e.target.select();
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          e.stopPropagation();
          save();
        } else if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          closed.current = true;
          setRenaming(null);
        }
      }}
      onBlur={save}
      className="nodrag min-w-0 flex-1 rounded-[6px] bg-tyba-sunken px-2 py-[3px] font-sans text-[14px] font-semibold text-tyba-text caret-tyba-violet outline outline-1 outline-tyba-violet/60"
    />
  );
}
