import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowsOut,
  DotsSixVertical,
  FileText,
  Minus,
  Plus,
  Robot,
  UsersThree,
  X,
} from "@phosphor-icons/react";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { LINE_B } from "@/components/plate";
import {
  runnerName,
  shownSession,
  type Graph,
  type OrbitGroup,
  type OrbitNode,
} from "@/lib/orbit";
import {
  MAX_GROUP_MEMBERS,
  MEMBER_LABEL,
  groupLinks,
  memberIds,
  memberState,
} from "@/lib/orbitGroups";
import { DRAWER_WIDE } from "./drawer";
import { MEMBER_DOT, MEMBER_WORD } from "./nodes/GroupNode";
import { useOrbit } from "./nodes/NodeFrame";

const outlineBtn =
  "inline-flex h-6 shrink-0 items-center gap-[5px] rounded-[6px] px-2 text-[11px] text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)] hover:bg-tyba-text/[.06] disabled:cursor-not-allowed disabled:opacity-45 disabled:hover:bg-transparent";

/**
 * A gaveta do grupo (quadro GruposOrbit G4): nome, membros (Terminal, tirar,
 * reordenar), Adicionar agente com o teto, o resumo das ligações e
 * Desagrupar. Cada mudança é uma operação do core (`groupEdit`); a gaveta
 * não guarda grupo nenhum.
 */
export function GroupPanel({
  group,
  graph,
  onRename,
  onRemove,
  onReorder,
  onAdd,
  onAddNew,
  onUngroup,
  onClose,
}: {
  group: OrbitGroup;
  graph: Pick<Graph, "nodes" | "edges" | "groups">;
  onRename: (name: string) => void;
  onRemove: (nodeId: string) => void;
  onReorder: (members: string[]) => void;
  onAdd: (nodeId: string) => void;
  onAddNew: () => void;
  onUngroup: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { run, runs, live, approvals, setFocusNode } = useOrbit();
  const members = group.members.flatMap((id) => {
    const n = graph.nodes.find((x) => x.id === id);
    return n ? [n] : [];
  });
  const inGroups = memberIds(graph.groups ?? []);
  const free = graph.nodes.filter((n) => n.kind.type === "agent" && !inGroups.has(n.id));
  const full = group.members.length >= MAX_GROUP_MEMBERS;
  const links = groupLinks(graph.edges, graph.nodes, group);

  const [name, setName] = useState(group.name);
  useEffect(() => setName(group.name), [group.name]);
  const saveName = () => {
    const next = name.trim();
    if (next && next !== group.name) onRename(next);
    else setName(group.name);
  };

  // A alça ⋮⋮: arrastar a linha para outra posição.
  const [dragging, setDragging] = useState<string | null>(null);
  const drop = (onto: string) => {
    if (!dragging || dragging === onto) return;
    const order = group.members.filter((m) => m !== dragging);
    order.splice(order.indexOf(onto) + (group.members.indexOf(dragging) < group.members.indexOf(onto) ? 1 : 0), 0, dragging);
    onReorder(order);
  };

  const box = (icon: ReactNode, label: string) => (
    <span className="inline-flex shrink-0 items-center gap-1.5 rounded-[7px] border border-tyba-border-strong bg-tyba-raised px-[9px] py-1 whitespace-nowrap text-tyba-text">
      {icon}
      {label}
    </span>
  );
  const all = box(
    <UsersThree size={12} className="text-tyba-amber" />,
    t("orbitGroupAll", { count: members.length }),
  );
  const line = <span className="mx-2 min-w-3.5 flex-1 border-t-[1.5px] border-dashed border-tyba-text-faint" />;

  return (
    <aside
      data-orbit-sheet
      role="dialog"
      aria-labelledby="orbit-group-title"
      onKeyDown={(e) => {
        if (e.key === "Escape") onClose();
      }}
      className={`${DRAWER_WIDE} w-[600px] font-mono`}
    >
      <div className={`flex h-14 shrink-0 items-center gap-3 pr-2.5 pl-5 ${LINE_B}`}>
        <span className="flex size-6 shrink-0 items-center justify-center rounded-[6px] bg-tyba-amber-tint text-tyba-amber">
          <UsersThree size={14} weight="bold" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span id="orbit-group-title" className="truncate text-[13.5px] font-medium text-tyba-text">
            {group.name}
          </span>
          <span className="truncate text-[11px] text-tyba-text-faint">
            {t("orbitGroupDrawerSub", { count: members.length })}
          </span>
        </span>
        <button
          type="button"
          aria-label={t("orbitIntClose")}
          onClick={onClose}
          className="rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-raised hover:text-tyba-text"
        >
          <X size={14} />
        </button>
      </div>
      <div className="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-[18px] py-4">
        <label className="flex flex-col gap-1.5">
          <span className="text-[10px] tracking-[0.08em] text-tyba-text-faint uppercase">
            {t("orbitGroupName")}
          </span>
          <input
            value={name}
            spellCheck={false}
            autoCorrect="off"
            autoCapitalize="off"
            onChange={(e) => setName(e.target.value)}
            onBlur={saveName}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                saveName();
              }
            }}
            className="rounded-[6px] border border-tyba-border-strong bg-tyba-sunken px-2.5 py-1.5 text-[12.5px] text-tyba-text outline-none focus:border-tyba-violet/60"
          />
        </label>

        <div className="flex flex-col gap-1.5">
          <span className="text-[10px] tracking-[0.08em] text-tyba-text-faint uppercase">
            {t("orbitGroupMembersOf", { count: members.length, max: MAX_GROUP_MEMBERS })}
          </span>
          {members.map((m) => {
            const st = memberState(run, m.id, approvals.has(m.id));
            const session = shownSession(m.kind, run, runs, m.id, live);
            const role = m.kind.type === "agent" ? m.kind.role : "";
            return (
              <div
                key={m.id}
                draggable
                onDragStart={(e) => {
                  e.dataTransfer.effectAllowed = "move";
                  setDragging(m.id);
                }}
                onDragEnd={() => setDragging(null)}
                // Clique na linha abre a vista do membro, como o ⤢ (decisão do dono).
                onClick={(e) => {
                  if (session && !(e.target as Element).closest("button")) setFocusNode(m.id);
                }}
                onDragOver={(e) => dragging && e.preventDefault()}
                onDrop={(e) => {
                  e.preventDefault();
                  drop(m.id);
                  setDragging(null);
                }}
                className={`grid grid-cols-[12px_8px_minmax(0,1fr)_auto_auto_auto_auto] items-center gap-2.5 rounded-[7px] border border-tyba-border py-[7px] pr-2 pl-2.5 text-[12px] text-tyba-text ${
                  dragging === m.id ? "opacity-50" : ""
                } ${session ? "cursor-pointer hover:bg-tyba-text/[.03]" : ""}`}
              >
                <span title={t("orbitGroupReorder")} className="flex cursor-grab text-tyba-text-ghost">
                  <DotsSixVertical size={12} />
                </span>
                <i className={`size-[7px] rounded-full ${MEMBER_DOT[st]}`} />
                <span className="min-w-0 truncate">
                  {m.title}
                  {role && <small className="ml-1.5 text-[10.5px] text-tyba-text-faint">{role}</small>}
                </span>
                <span className="rounded-[4px] px-1.5 text-[10.5px] leading-[18px] text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]">
                  {m.kind.type === "agent" ? runnerName(m.kind.runner).toLowerCase() : ""}
                </span>
                <span className={`text-[11px] whitespace-nowrap ${MEMBER_WORD[st]}`}>
                  {t(MEMBER_LABEL[st])}
                </span>
                <button
                  type="button"
                  disabled={!session}
                  title={session ? undefined : t("orbitGroupNoTerminal", { name: m.title })}
                  onClick={() => setFocusNode(m.id)}
                  className={outlineBtn}
                >
                  <ArrowsOut size={12} />
                  {t("orbitGroupTerminal")}
                </button>
                <button
                  type="button"
                  aria-label={t("orbitGroupRemove")}
                  title={t("orbitGroupRemove")}
                  onClick={() => onRemove(m.id)}
                  className="flex rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-raised hover:text-tyba-text"
                >
                  <Minus size={13} />
                </button>
              </div>
            );
          })}
          <DropdownMenu>
            <DropdownMenuTrigger asChild disabled={full}>
              <button
                type="button"
                title={full ? t("orbitGroupFull", { max: MAX_GROUP_MEMBERS }) : undefined}
                className="inline-flex h-7 items-center gap-1.5 self-start rounded-[6px] px-2 text-[12px] text-tyba-text-muted hover:bg-tyba-text/[.06] hover:text-tyba-text disabled:cursor-not-allowed disabled:opacity-45"
              >
                <Plus size={13} />
                {t("orbitGroupAdd")}
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="min-w-[240px] font-mono">
              {free.length === 0 && (
                <DropdownMenuLabel className="text-[11px] font-normal text-tyba-text-faint">
                  {t("orbitGroupAddNone")}
                </DropdownMenuLabel>
              )}
              {free.map((n: OrbitNode) => (
                <DropdownMenuItem key={n.id} className="gap-2 text-xs" onSelect={() => onAdd(n.id)}>
                  <Robot size={13} />
                  <span className="min-w-0 flex-1 truncate">{n.title}</span>
                  <span className="text-[10.5px] text-tyba-text-faint">
                    {n.kind.type === "agent" ? runnerName(n.kind.runner).toLowerCase() : ""}
                  </span>
                </DropdownMenuItem>
              ))}
              <DropdownMenuSeparator />
              <DropdownMenuItem className="gap-2 text-xs" onSelect={onAddNew}>
                <Plus size={13} />
                {t("orbitGroupAddNew")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>

        <div className="flex flex-col gap-1.5">
          <span className="text-[10px] tracking-[0.08em] text-tyba-text-faint uppercase">
            {t("orbitGroupLinks")}
          </span>
          {links.length === 0 && (
            <span className="text-[11.5px] text-tyba-text-faint">{t("orbitGroupNoLinks")}</span>
          )}
          {links.map((l) => {
            const kind = t(`orbitEdge_${l.edge.kind}`);
            const other = box(
              l.into ? (
                <FileText size={12} className="text-tyba-violet" />
              ) : (
                <Robot size={12} className="text-tyba-amber" />
              ),
              l.other,
            );
            return (
              <div key={l.edge.id} className="flex items-center text-[11px] text-tyba-text-muted">
                {l.into ? other : all}
                {line}
                <span className="whitespace-nowrap">
                  {l.into
                    ? t("orbitGroupLinkIn", { kind })
                    : l.edge.kind === "context"
                      ? t("orbitGroupLinkOutContext", { kind, count: members.length })
                      : t("orbitGroupLinkOut", { kind })}
                </span>
                {line}
                {l.into ? all : other}
              </div>
            );
          })}
        </div>

        <div className="mt-auto flex items-center gap-2 pt-1">
          <button type="button" onClick={onUngroup} className={`${outlineBtn} h-7 text-[12px]`}>
            <UsersThree size={13} />
            {t("orbitGroupUngroup")}
          </button>
          <p className="m-0 flex-1 text-[11.5px] leading-[17px] text-tyba-text-faint">
            {t("orbitGroupUngroupHint", { count: members.length })}
          </p>
        </div>
      </div>
    </aside>
  );
}
