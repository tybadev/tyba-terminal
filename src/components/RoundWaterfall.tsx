// A rodada na gaveta do rodapé (protótipo 2.2, quadro PainelAgentesLista22):
// um grupo por subagente que o agente abriu, os filhos em cascata, cada um
// com a sua barra numa régua de tempo comum. Quem roda mostra o próprio
// comando; quem concluiu dobra numa linha só. A gaveta observa, não pilota.
import { useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { CaretRight } from "@phosphor-icons/react";
import type { ApprovalRequest } from "@/lib/ipc";
import { subagentLine } from "@/lib/agentsPanel";
import {
  LIGHT_CLASS,
  formatElapsed,
  type AgentLight,
  type AgentTreeRow,
} from "@/lib/agentTree";
import { barOf, nestRows, roundWindow, tickLabel, timeTicks } from "@/lib/subagentList";

/** Nome à esquerda, tempo na régua comum, duração à direita. */
const COLS = "grid grid-cols-[minmax(0,55%)_minmax(0,1fr)_42px] items-center gap-x-2";
const WIRE = "bg-tyba-text-faint/50";

const BAR: Record<AgentLight, string> = {
  running: "bg-tyba-green-fill",
  starting: "bg-tyba-amber-fill tyba-pulse",
  awaiting: "bg-tyba-amber-fill",
  done: "bg-tyba-text-faint/45",
  failed: "bg-tyba-red-fill",
  blocked: "bg-transparent ring-1 ring-inset ring-tyba-amber",
};

interface Block {
  root: AgentTreeRow;
  kids: { row: AgentTreeRow; depth: number }[];
}

/** Uma linha da cascata: um filho, ou a dobra dos que já concluíram. */
type Item =
  | { kind: "kid"; row: AgentTreeRow; depth: number }
  | { kind: "fold"; rows: AgentTreeRow[]; depth: 1 };

const quiet = (row: AgentTreeRow) => row.run.status === "done" && row.light === "done";

/** Os fios de uma linha: para cada nível acima, se o fio segue descendo; e
 *  se a própria linha é a última do seu nível (cotovelo fechado). */
function guidesOf(depths: number[], i: number): { pass: boolean[]; last: boolean } {
  const continues = (level: number) => {
    for (let j = i + 1; j < depths.length; j++) {
      if (depths[j] < level) return false;
      if (depths[j] === level) return true;
    }
    return false;
  };
  const pass: boolean[] = [];
  for (let level = 1; level < depths[i]; level++) pass.push(continues(level));
  return { pass, last: !continues(depths[i]) };
}

/** O fio que desce do pai e dobra para a linha. */
function Wires({ depths, index }: { depths: number[]; index: number }) {
  const { pass, last } = guidesOf(depths, index);
  return (
    <>
      {pass.map((on, level) => (
        <span key={level} className="relative h-full w-[14px] shrink-0">
          {on && <span className={`absolute inset-y-0 left-[3px] w-px ${WIRE}`} />}
        </span>
      ))}
      <span className="relative h-full w-[14px] shrink-0">
        <span
          className={`absolute left-[3px] w-px ${WIRE} ${last ? "bottom-1/2" : "bottom-0"} ${
            index === 0 ? "-top-[6px]" : "top-0"
          }`}
        />
        <span className={`absolute left-[3px] right-[2px] top-1/2 h-px ${WIRE}`} />
      </span>
    </>
  );
}

export function RoundWaterfall({
  rows,
  now,
  inline,
  selectedId,
  onSelect,
  renderApproval,
  column = false,
}: {
  /** Na coluna do painel embaixo (quadro DetalheHorizontal22): ocupa a altura
   *  que tem, em vez do teto da gaveta, e não dobra o grupo do selecionado. */
  column?: boolean;
  rows: AgentTreeRow[];
  now: number;
  inline: ReadonlyMap<string, ApprovalRequest>;
  selectedId: string | null;
  onSelect: (agentId: string) => void;
  renderApproval: (approval: ApprovalRequest) => ReactNode;
}) {
  const { t } = useTranslation();
  // Os grupos com os concluídos abertos: fechado é o padrão.
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  // Ordem de largada; cada raiz leva junto todos os que nasceram dela.
  const blocks = useMemo(() => {
    const out: Block[] = [];
    const sorted = [...rows].sort((a, b) => a.run.started_at_ms - b.run.started_at_ms);
    for (const { row, depth } of nestRows(sorted)) {
      if (depth === 0 || out.length === 0) out.push({ root: row, kids: [] });
      else out[out.length - 1].kids.push({ row, depth: Math.max(1, depth) });
    }
    return out;
  }, [rows]);
  const win = roundWindow(
    rows.map((r) => r.run),
    now,
  );
  const ticks = timeTicks(win.span);
  const count = (light: AgentLight) => rows.filter((r) => r.light === light).length;
  const asking = count("awaiting");
  const stopped = count("failed") + count("blocked");
  const moving = count("running") + count("starting");

  const lane = (bars: AgentTreeRow[], thick: boolean) => (
    <span className="relative h-full">
      {ticks.map((tick) => (
        <span
          key={tick}
          className="absolute inset-y-0 w-px bg-[var(--tyba-line)]"
          style={{ left: `${(tick / win.span) * 100}%` }}
        />
      ))}
      {bars.map((row) => {
        const bar = barOf(row.run, win, now);
        return (
          <span
            key={row.key}
            className={`absolute top-1/2 -translate-y-1/2 rounded-full motion-safe:transition-[width] motion-safe:duration-1000 motion-safe:ease-linear ${
              thick ? "h-[6px]" : "h-[4px]"
            } ${BAR[row.light]}`}
            style={{ left: `${bar.left}%`, width: `${bar.width}%` }}
          />
        );
      })}
    </span>
  );

  /** O comando (ou o resultado) de um subagente, numa linha. */
  const said = (row: AgentTreeRow) => {
    const line = subagentLine(row.run);
    if (line == null) return null;
    const tool = line.kind === "run" ? "Bash" : line.kind === "tool" ? line.tool : null;
    const text =
      line.kind === "run"
        ? line.detail
        : line.kind === "tool"
          ? (line.detail ?? "")
          : line.kind === "result"
            ? line.text
            : t("agentsInterrupted");
    return (
      <span className="block min-w-0 truncate font-mono text-[11px] text-tyba-text-faint" title={text}>
        {tool && <span className="text-tyba-blue">{tool} </span>}
        {text}
      </span>
    );
  };

  const rowClass = (id: string | null) =>
    `${COLS} -mx-1 w-[calc(100%+8px)] rounded-[5px] px-1 text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-tyba-green ${
      id != null && id === selectedId ? "bg-tyba-text/[.08]" : "hover:bg-tyba-text/[.05]"
    }`;

  return (
    <div className={`flex min-w-0 flex-col pt-1.5${column ? " min-h-0 flex-1" : ""}`}>
      {/* O que pede o dono vem primeiro; à direita, quanto a rodada já durou. */}
      <div className="flex h-6 min-w-0 items-center gap-3 px-2 text-[12px]">
        {asking > 0 && (
          <span className="flex shrink-0 items-center gap-1.5 font-medium text-tyba-amber">
            <span className="size-[6px] rounded-full bg-tyba-amber-fill" />
            {t("agentsCountAsking", { count: asking })}
          </span>
        )}
        {stopped > 0 && (
          <span className="flex shrink-0 items-center gap-1.5 font-medium text-tyba-red">
            <span className="size-[6px] rounded-full bg-tyba-red-fill" />
            {t("agentsCountFailed", { count: stopped })}
          </span>
        )}
        <span className="min-w-0 flex-1 truncate text-tyba-text-muted">
          {moving > 0 ? t("agentsCountRunning", { count: moving }) : t("agentsRoundDone")}
        </span>
        <span className="shrink-0 font-mono text-[11px] tabular-nums text-tyba-text-muted">
          {formatElapsed(win.span)}
        </span>
      </div>
      {/* A régua, alinhada com a coluna das barras. */}
      <div className={`${COLS} h-4 px-2`}>
        <span />
        <span className="relative h-full font-mono text-[10px] tabular-nums text-tyba-text-faint">
          {ticks.map((tick) => (
            <span
              key={tick}
              className="absolute top-0 -translate-x-1/2"
              style={{ left: `${(tick / win.span) * 100}%` }}
            >
              {tickLabel(tick)}
            </span>
          ))}
        </span>
        <span />
      </div>

      <ul
        className={`flex min-w-0 flex-col gap-1 overflow-y-auto overflow-x-hidden ${
          column ? "min-h-0 flex-1" : "max-h-[40vh]"
        }`}
      >
        {blocks.map(({ root, kids }) => {
          const rootId = root.run.agent_id;
          const settled = quiet(root) && kids.every((k) => quiet(k.row));
          const folded = kids.filter((k) => quiet(k.row)).map((k) => k.row);
          const fold =
            !settled &&
            folded.length >= 2 &&
            !open.has(root.key) &&
            !(column && folded.some((r) => r.run.agent_id === selectedId));
          // Dobrados, os concluídos viram a primeira linha da cascata; os
          // demais seguem, sem pular nível por causa de um pai dobrado.
          // Na coluna, o grupo concluído do selecionado também fica aberto.
          const shut =
            settled && !(column && kids.some((k) => k.row.run.agent_id === selectedId));
          const items: Item[] = shut
            ? []
            : fold
              ? [{ kind: "fold", rows: folded, depth: 1 }]
              : [];
          if (!shut) {
            for (const k of kids) {
              if (fold && quiet(k.row)) continue;
              const prev = items.length > 0 ? items[items.length - 1].depth : 0;
              items.push({ kind: "kid", row: k.row, depth: Math.min(k.depth, prev + 1) });
            }
          }
          const depths = items.map((item) => item.depth);
          const members = [root, ...kids.map((k) => k.row)];
          const asks = members.some((m) => m.light === "awaiting");
          const broke = kids.filter((k) => k.row.light === "failed" || k.row.light === "blocked").length;
          const liveKids = kids.some((k) => k.row.run.status !== "done");
          const rootApproval = rootId ? inline.get(rootId) : undefined;
          return (
            <li
              key={root.key}
              // Contorno só para quem pede o dono; o resto se separa por espaço.
              className={`min-w-0 shrink-0 rounded-[9px] border px-2 py-1 ${
                asks ? "border-tyba-amber/60 bg-tyba-amber/[.06]" : "border-transparent"
              }`}
            >
              <button
                type="button"
                disabled={rootId == null}
                aria-pressed={rootId != null && rootId === selectedId}
                onClick={() => rootId && onSelect(rootId)}
                className={`${rowClass(rootId)} h-[22px]`}
                title={settled ? (root.run.summary ?? undefined) : undefined}
              >
                <span className="flex min-w-0 items-center gap-2">
                  <span className={`size-[7px] shrink-0 rounded-full ${LIGHT_CLASS[root.light]}`} />
                  <span
                    className={`min-w-0 flex-1 truncate text-[12.5px] ${
                      settled ? "text-tyba-text-faint" : "font-medium text-tyba-text"
                    }`}
                  >
                    {root.run.description || root.run.agent_type || t("agentsUnknownType")}
                  </span>
                  {broke > 0 && (
                    <span className="flex shrink-0 items-center gap-1 font-mono text-[11px] tabular-nums text-tyba-red">
                      <span className="size-[5px] rounded-full bg-tyba-red-fill" />
                      {broke}
                    </span>
                  )}
                  {kids.length > 0 && (
                    <span className="shrink-0 font-mono text-[11px] tabular-nums text-tyba-text-faint">
                      {kids.filter((k) => k.row.run.status === "done").length}/{kids.length}
                    </span>
                  )}
                </span>
                {lane([root], true)}
                <span
                  className={`text-right font-mono text-[11px] tabular-nums ${
                    settled ? "text-tyba-text-faint" : "text-tyba-text-muted"
                  }`}
                >
                  {formatElapsed(root.elapsedMs)}
                </span>
              </button>
              {rootApproval ? (
                <div className="pb-1 pt-1">{renderApproval(rootApproval)}</div>
              ) : (
                // O comando do próprio subagente só quando é ele quem trabalha.
                !settled &&
                !liveKids &&
                root.run.status !== "done" && <div className="pb-0.5 pl-[15px]">{said(root)}</div>
              )}

              {items.map((item, i) => {
                if (item.kind === "fold") {
                  return (
                    <button
                      key="fold"
                      type="button"
                      aria-expanded={false}
                      onClick={() => setOpen((prev) => new Set(prev).add(root.key))}
                      className={`${rowClass(null)} h-[18px]`}
                    >
                      <span className="flex h-full min-w-0 items-center">
                        <Wires depths={depths} index={i} />
                        <CaretRight size={9} className="mr-1.5 shrink-0 text-tyba-text-faint" />
                        <span className="truncate text-[11.5px] text-tyba-text-faint">
                          {t("agentsCountDone", { count: item.rows.length })}
                        </span>
                      </span>
                      {lane(item.rows, false)}
                      <span />
                    </button>
                  );
                }
                const { row } = item;
                const id = row.run.agent_id;
                const approval = id ? inline.get(id) : undefined;
                const live = !quiet(row);
                return (
                  <div key={row.key} className="min-w-0">
                    <button
                      type="button"
                      disabled={id == null}
                      aria-pressed={id != null && id === selectedId}
                      onClick={() => id && onSelect(id)}
                      className={`${rowClass(id)} h-[18px]`}
                    >
                      <span className="flex h-full min-w-0 items-center">
                        <Wires depths={depths} index={i} />
                        <span className={`mr-2 size-[5px] shrink-0 rounded-full ${LIGHT_CLASS[row.light]}`} />
                        <span
                          className={`truncate text-[11.5px] ${
                            live ? "text-tyba-text" : "text-tyba-text-faint"
                          }`}
                          title={row.run.description || undefined}
                        >
                          {row.run.description || row.run.agent_type}
                        </span>
                      </span>
                      {lane([row], false)}
                      <span className="text-right font-mono text-[10.5px] tabular-nums text-tyba-text-faint">
                        {formatElapsed(row.elapsedMs)}
                      </span>
                    </button>
                    {/* Embaixo de quem roda, o que ele roda; o fio dos irmãos
                        segue descendo ao lado. */}
                    {(approval || live) && (
                      <div className="flex min-w-0">
                        {guidesOf(depths, i).pass.map((on, level) => (
                          <span key={level} className="relative w-[14px] shrink-0">
                            {on && <span className={`absolute inset-y-0 left-[3px] w-px ${WIRE}`} />}
                          </span>
                        ))}
                        <span className="relative w-[14px] shrink-0">
                          {!guidesOf(depths, i).last && (
                            <span className={`absolute inset-y-0 left-[3px] w-px ${WIRE}`} />
                          )}
                        </span>
                        <div className={`min-w-0 flex-1 pl-[13px] ${approval ? "pb-1.5 pt-0.5" : "pb-0.5"}`}>
                          {approval ? renderApproval(approval) : said(row)}
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
