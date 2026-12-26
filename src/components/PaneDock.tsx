// A doca da rodada no pé do pane do agente (quadro 2.2 · Subagente no pane,
// v5 "ficha do subagente", aprovado em 2026-12-21). A conversa fica inteira
// em cima; embaixo mora a rodada. A régua: o dono responde "preciso agir?
// está andando? o que mudou? deu certo?" sem ler o transcript — o passo a
// passo é o último nível. A ficha vem pronta do core (`subagent_round_brief`):
// aqui só se desenha. Observar nunca pilota: nada aqui fala com o agente.
import { useEffect, useLayoutEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { ArrowElbowDownRight, CaretDown, CaretRight, CaretUp, Warning, X } from "@phosphor-icons/react";

import {
  subagentRoundBrief,
  type ApprovalRequest,
  type BriefOverlap,
  type BriefStep,
  type RoundBrief,
  type SessionId,
  type SubagentBrief,
  type SubagentSnapshot,
} from "@/lib/ipc";
import { subagentLine } from "@/lib/agentsPanel";
import {
  LIGHT_CLASS,
  buildAgentTree,
  formatElapsed,
  groupByRound,
  type AgentTreeRow,
} from "@/lib/agentTree";
import { dockTrail, fitDockStrip, orderDockFamilies, stripChipWidth } from "@/lib/dockFamilies";
import { NowBox } from "./AgentsPanel";
import { RobotIcon } from "./AgentsSidebar";
import { SubagentTranscript } from "./SubagentViewer";

export type DockMode = "strip" | "cards" | "focus";

/** Configurações › Agentes: a doca no pane (padrão) ou só a janela Agentes. */
export type SubagentsView = "dock" | "window";

/** Enquanto a rodada roda, a ficha é pedida de novo neste ritmo: o "parado"
 *  muda com o relógio, não só com evento. */
const BRIEF_REFRESH_MS = 5_000;

function useNow(active: boolean) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), active ? 1000 : 30_000);
    return () => window.clearInterval(id);
  }, [active]);
  return now;
}

/** A ficha da rodada, do core: a cada mudança do snapshot e, com subagente
 *  rodando, a cada [`BRIEF_REFRESH_MS`]. */
function useRoundBrief(sessionId: SessionId, snapshot: SubagentSnapshot | null, running: boolean) {
  const [brief, setBrief] = useState<RoundBrief | null>(null);
  useEffect(() => {
    let alive = true;
    const load = () =>
      void subagentRoundBrief(sessionId)
        .then((b) => alive && setBrief(b))
        .catch(() => {});
    load();
    const id = running ? window.setInterval(load, BRIEF_REFRESH_MS) : null;
    return () => {
      alive = false;
      if (id !== null) window.clearInterval(id);
    };
  }, [sessionId, snapshot, running]);
  return brief;
}

type Flag =
  | { kind: "stuck"; ms: number }
  | { kind: "overlap"; overlap: BriefOverlap }
  | { kind: "tests"; failed: number; total: number }
  | null;

/** A exceção mais importante do subagente, ou nada quando vai tudo bem. O
 *  parado conta do relógio do core (`at_ms`) até agora. */
function flagOf(brief: SubagentBrief | undefined, atMs: number, now: number): Flag {
  if (!brief) return null;
  if (brief.stuck_ms !== null) return { kind: "stuck", ms: brief.stuck_ms + Math.max(0, now - atMs) };
  if (brief.overlaps.length > 0) return { kind: "overlap", overlap: brief.overlaps[0] };
  if (brief.tests && brief.tests.failed > 0)
    return { kind: "tests", failed: brief.tests.failed, total: brief.tests.total };
  return null;
}

const FLAG_RANK = { stuck: 0, overlap: 1, tests: 2 } as const;

/** Pai que espera um filho rodando: ponto apagado, como no cartão da lateral. */
const Dot = ({ row, waiting = false }: { row: AgentTreeRow; waiting?: boolean }) => (
  <span
    className={`size-[7px] shrink-0 rounded-full ${
      waiting && row.light === "running" ? "bg-tyba-text-ghost" : LIGHT_CLASS[row.light]
    }`}
  />
);

/** A largura da faixa, medida: é ela que diz quantas pílulas cabem. */
function useWidth(el: HTMLElement | null) {
  const [width, setWidth] = useState<number | null>(null);
  useLayoutEffect(() => {
    if (!el) return setWidth(null);
    setWidth(el.clientWidth);
    const ro = new ResizeObserver(() => setWidth(el.clientWidth));
    ro.observe(el);
    return () => ro.disconnect();
  }, [el]);
  return width;
}

/** Um "↳" por nível: filho um, filho de filho dois. */
const Elbows = ({ depth }: { depth: number }) => (
  <span className="flex shrink-0 text-tyba-text-faint">
    {Array.from({ length: depth }, (_, i) => (
      <ArrowElbowDownRight key={i} size={10} weight="bold" className={i > 0 ? "-ml-[3px]" : ""} />
    ))}
  </span>
);

const finished = (row: AgentTreeRow) =>
  row.light === "done" || row.light === "failed" || row.light === "blocked";

const nameOf = (row: AgentTreeRow) => row.run.description || row.run.agent_type;

const fileName = (p: string) => p.split("/").slice(-1)[0] ?? p;

function flagText(flag: NonNullable<Flag>, t: TFunction): string {
  if (flag.kind === "stuck") return t("dockFlagStuck", { time: formatElapsed(flag.ms) });
  if (flag.kind === "overlap")
    return t("dockFlagOverlap", {
      file: fileName(flag.overlap.display),
      who: flag.overlap.with_description || t("dockOtherSubagent"),
    });
  return t("dockFlagTests", { failed: flag.failed, total: flag.total });
}

export function PaneDock({
  sessionId,
  snapshot,
  approvals,
  mode,
  focusId,
  onMode,
  onFocus,
}: {
  sessionId: SessionId;
  snapshot: SubagentSnapshot | null;
  approvals: ApprovalRequest[];
  mode: DockMode;
  focusId: string | null;
  onMode: (m: DockMode) => void;
  onFocus: (id: string) => void;
}) {
  const { t } = useTranslation();
  const subagents = useMemo(() => snapshot?.subagents ?? [], [snapshot]);
  const running = subagents.some((r) => r.status !== "done");
  const now = useNow(running);
  const tree = useMemo(
    () => buildAgentTree(sessionId, subagents, approvals, now),
    [sessionId, subagents, approvals, now],
  );
  const round = useMemo(() => groupByRound(tree.rows)[0] ?? null, [tree.rows]);
  const roundBrief = useRoundBrief(sessionId, snapshot, running);
  const [stripEl, setStripEl] = useState<HTMLElement | null>(null);
  const stripWidth = useWidth(stripEl);
  if (!round) return null;

  // A ficha é da rodada mais nova do core; de outra rodada (resposta velha
  // chegando depois da nova), não vale.
  const briefs = new Map<string, SubagentBrief>();
  if (roundBrief && roundBrief.round === round.round) {
    for (const b of roundBrief.briefs) briefs.set(b.agent_id, b);
  }
  const briefOf = (r: AgentTreeRow) => briefs.get(r.run.agent_id ?? "");
  const flags = new Map<string, Flag>();
  for (const r of round.rows) flags.set(r.key, flagOf(briefOf(r), roundBrief?.at_ms ?? now, now));
  // Exceção primeiro, depois quem roda, depois quem acabou.
  const rank = (r: AgentTreeRow) => {
    const f = flags.get(r.key);
    return f ? FLAG_RANK[f.kind] : finished(r) ? 9 : 5;
  };
  // A família anda junta, no lugar da pior exceção de dentro dela (quadro
  // DocaSubDoSub22); quem concluiu fica no fim, como já ficava.
  const { families, nest } = orderDockFamilies(round.rows, rank);
  const rows = families.flat();
  const nestOf = (r: AgentTreeRow) => nest.get(r.key) ?? { depth: 0 as const, parent: null, waitingOn: 0 };
  // Faixa: o que cabe na largura medida; o resto vira "+N".
  const strip = fitDockStrip(
    families,
    stripWidth,
    (r) => stripChipWidth(nestOf(r).depth),
    (r) => Boolean(flags.get(r.key)),
  );
  const chip = (r: AgentTreeRow) => {
    const n = nestOf(r);
    return (
      <button
        key={r.key}
        type="button"
        title={n.parent ? t("dockOpenedBy", { who: nameOf(n.parent) }) : undefined}
        onClick={() => r.run.agent_id && onFocus(r.run.agent_id)}
        style={n.depth > 0 ? { minWidth: 44 + n.depth * 14 } : undefined}
        className="inline-flex h-6 min-w-[44px] max-w-[200px] shrink items-center gap-1.5 rounded-full px-2 text-tyba-text-muted hover:bg-tyba-text/[.06] hover:text-tyba-text"
      >
        {n.depth > 0 && <Elbows depth={n.depth} />}
        <Dot row={r} waiting={n.waitingOn > 0} />
        <span className="truncate">{nameOf(r)}</span>
        {flags.get(r.key) && <Warning size={10} weight="bold" className="shrink-0 text-tyba-amber" />}
      </button>
    );
  };
  const flagged = rows.filter((r) => flags.get(r.key)).length;
  const focused = rows.find((r) => r.run.agent_id === focusId) ?? rows[0] ?? null;
  const runningCount = round.counts.running + round.counts.starting;
  const counts = [
    runningCount > 0 && t("agentsCountRunning", { count: runningCount }),
    round.counts.done > 0 && t("agentsCountDone", { count: round.counts.done }),
  ].filter(Boolean);

  const head = (
    <div className="flex h-9 shrink-0 items-center gap-2 px-3 text-[11.5px]">
      <span className="flex text-tyba-text-muted">
        <RobotIcon size={14} />
      </span>
      <span className="shrink-0 font-semibold text-tyba-text">
        {t("agentsRound", { n: round.round })}
      </span>
      <span className={`shrink-0 text-tyba-text-faint ${mode === "strip" ? "hidden @min-[720px]:inline" : ""}`}>
        {counts.join(" · ")}
      </span>
      {flagged > 0 && (
        <span className="inline-flex shrink-0 items-center gap-1 font-medium text-tyba-amber">
          <Warning size={11} weight="bold" />
          {t("dockToLook", { count: flagged })}
        </span>
      )}
      {mode === "strip" ? (
        <span ref={setStripEl} className="ml-1 flex min-w-0 flex-1 items-center gap-1 overflow-hidden">
          {strip.shown.map((family) =>
            family.length === 1 ? (
              chip(family[0])
            ) : (
              // A família inteira dentro de um contorno só.
              <span
                key={family[0].key}
                className="inline-flex min-w-0 shrink items-center rounded-full shadow-[inset_0_0_0_1px_var(--tyba-line)]"
              >
                {family.map(chip)}
              </span>
            ),
          )}
          {strip.more > 0 && (
            <button
              type="button"
              title={t("dockMore", { count: strip.more })}
              onClick={() => onMode("cards")}
              className="inline-flex h-6 shrink-0 items-center gap-1 rounded-full px-2 font-mono text-tyba-text-faint hover:bg-tyba-text/[.06] hover:text-tyba-text"
            >
              +{strip.more}
              {strip.moreFlagged && <Warning size={10} weight="bold" className="shrink-0 text-tyba-amber" />}
            </button>
          )}
        </span>
      ) : (
        <span className="flex-1" />
      )}
      {mode === "focus" && (
        <button
          type="button"
          onClick={() => onMode("cards")}
          className="inline-flex h-6 shrink-0 items-center gap-1 rounded-[5px] px-2 text-tyba-text-faint hover:text-tyba-text"
        >
          <X size={11} />
          Esc
        </button>
      )}
      <button
        type="button"
        aria-label={mode === "strip" ? t("dockShow") : t("dockCollapse")}
        title={mode === "strip" ? t("dockShow") : t("dockCollapse")}
        onClick={() => onMode(mode === "strip" ? "cards" : "strip")}
        className="inline-flex size-6 shrink-0 items-center justify-center rounded-[5px] text-tyba-text-faint hover:bg-tyba-text/[.06] hover:text-tyba-text"
      >
        {mode === "strip" ? <CaretUp size={12} /> : <CaretDown size={12} />}
      </button>
    </div>
  );

  return (
    <div
      className={`@container flex shrink-0 flex-col bg-[var(--tyba-glass-section)] shadow-[inset_0_1px_0_var(--tyba-line)] ${
        mode === "focus" ? "h-[66%] min-h-[300px]" : ""
      }`}
      onKeyDown={(e) => {
        if (mode === "focus" && e.key === "Escape") {
          e.stopPropagation();
          onMode("cards");
        }
      }}
    >
      {head}
      {mode === "cards" && (
        <div className="flex gap-2 overflow-x-auto px-3 pb-3">
          {rows.map((r) => (
            <Card
              key={r.key}
              row={r}
              brief={briefOf(r)}
              flag={flags.get(r.key) ?? null}
              onOpen={() => r.run.agent_id && onFocus(r.run.agent_id)}
              waitingOn={nestOf(r).waitingOn}
              openedBy={nestOf(r).parent ? nameOf(nestOf(r).parent!) : null}
            />
          ))}
        </div>
      )}
      {mode === "focus" && (
        <div className="flex min-h-0 flex-1 gap-2 px-3 pb-3">
          <ul className="hidden w-[236px] shrink-0 flex-col gap-1 overflow-y-auto @min-[720px]:flex">
            {rows.map((r) => {
              const on = r.key === focused?.key;
              const flag = flags.get(r.key);
              return (
                <li key={r.key}>
                  <button
                    type="button"
                    onClick={() => r.run.agent_id && onFocus(r.run.agent_id)}
                    className={`flex w-full min-w-0 flex-col gap-0.5 rounded-[10px] px-2.5 py-2 text-left ${
                      on ? "tyba-pill-on" : "hover:bg-tyba-text/[.04]"
                    }`}
                  >
                    <span
                      className="flex w-full min-w-0 items-center gap-2 text-[12.5px]"
                      style={{ paddingLeft: nestOf(r).depth * 12 }}
                    >
                      {nestOf(r).depth > 0 && <Elbows depth={1} />}
                      <Dot row={r} waiting={nestOf(r).waitingOn > 0} />
                      <span className={`min-w-0 flex-1 truncate ${on ? "font-semibold text-tyba-text" : finished(r) ? "text-tyba-text-faint" : "text-tyba-text-muted"}`}>
                        {nameOf(r)}
                      </span>
                      <span className="shrink-0 font-mono text-[10.5px] tabular-nums text-tyba-text-faint">
                        {formatElapsed(r.elapsedMs)}
                      </span>
                    </span>
                    {flag && (
                      <span className="truncate pl-[15px] text-[11px] text-tyba-amber">{flagText(flag, t)}</span>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
          <div className="tyba-pill-on flex min-h-0 min-w-0 flex-1 flex-col rounded-[12px]">
            <div className="flex h-9 shrink-0 items-center gap-1 overflow-hidden px-2 shadow-[inset_0_-1px_0_var(--tyba-line)] @min-[720px]:hidden">
              {rows.map((r) => (
                <button
                  key={r.key}
                  type="button"
                  onClick={() => r.run.agent_id && onFocus(r.run.agent_id)}
                  className={`inline-flex h-6 min-w-0 max-w-[160px] items-center gap-1.5 rounded-full px-2 text-[11px] ${
                    r.key === focused?.key ? "bg-tyba-text/[.08] text-tyba-text" : "text-tyba-text-faint"
                  }`}
                >
                  {nestOf(r).depth > 0 && <Elbows depth={nestOf(r).depth} />}
                  <Dot row={r} waiting={nestOf(r).waitingOn > 0} />
                  <span className="truncate">{nameOf(r)}</span>
                  {flags.get(r.key) && <Warning size={10} weight="bold" className="shrink-0 text-tyba-amber" />}
                </button>
              ))}
            </div>
            {focused && (
              <div className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden">
                <Ficha
                  row={focused}
                  brief={briefOf(focused)}
                  flag={flags.get(focused.key) ?? null}
                  now={now}
                  waitingOn={nestOf(focused).waitingOn}
                  trail={dockTrail(focused, nest).map((p) => ({
                    key: p.key,
                    label: nameOf(p),
                    onOpen: () => p.run.agent_id && onFocus(p.run.agent_id),
                  }))}
                />
                <div className="px-3.5 pb-1 pt-3 text-[10.5px] font-semibold uppercase tracking-[0.08em] text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
                  {t("dockStepByStep")}
                </div>
                <SubagentTranscript
                  sessionId={sessionId}
                  run={focused.run}
                  scrollClassName="px-3.5 pb-3 pt-1"
                  showSummary={false}
                />
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

const STEP_CLASS: Record<BriefStep, string> = {
  read: "bg-tyba-text-faint/45",
  search: "bg-tyba-text-faint/70",
  edit: "bg-tyba-green-fill",
  run: "bg-tyba-blue",
  fail: "bg-tyba-red-fill",
  now: "bg-tyba-blue tyba-pulse",
};

/** Cada passo um traço, na ordem: a forma do trabalho num relance (leu muito,
 *  editou pouco, falhou uma vez, rodando agora). */
function Ribbon({ steps }: { steps: BriefStep[] }) {
  return (
    <span className="flex h-[5px] w-full gap-[2px]">
      {steps.map((k, i) => (
        <span key={i} className={`max-w-[28px] flex-1 rounded-full ${STEP_CLASS[k]}`} />
      ))}
    </span>
  );
}

/** A linha de sinais: o que mudou e se deu certo. */
function Signals({ brief, compact = false }: { brief: SubagentBrief | undefined; compact?: boolean }) {
  const { t } = useTranslation();
  if (!brief) return null;
  const parts: React.ReactNode[] = [];
  if (brief.files.length > 0) {
    parts.push(
      <span key="f" className="whitespace-nowrap">
        {t("dockFiles", { count: brief.files.length })}{" "}
        <span className="text-tyba-green">+{brief.added}</span>{" "}
        <span className="text-tyba-red">−{brief.removed}</span>
      </span>,
    );
  } else {
    parts.push(
      <span key="f" className="whitespace-nowrap">
        {t("dockReadOnly")}
      </span>,
    );
  }
  if (brief.tests) {
    const bad = brief.tests.failed > 0;
    parts.push(
      <span key="t" className={`whitespace-nowrap ${bad ? "text-tyba-red" : "text-tyba-green"}`}>
        {t("dockTests", { passed: brief.tests.passed, total: brief.tests.total })}
      </span>,
    );
  }
  if (!compact) {
    parts.push(
      <span key="s" className="whitespace-nowrap">
        {t("dockSteps", { count: brief.steps.length })}
      </span>,
    );
  }
  return (
    <span className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11.5px] text-tyba-text-muted">
      {parts}
    </span>
  );
}

function Ficha({
  row,
  brief,
  flag,
  now,
  waitingOn,
  trail,
}: {
  row: AgentTreeRow;
  brief: SubagentBrief | undefined;
  flag: Flag;
  now: number;
  waitingOn: number;
  /** Quem abriu, do mais antigo para o mais novo; vazio quando foi o agente. */
  trail: { key: string; label: string; onOpen: () => void }[];
}) {
  const { t } = useTranslation();
  const run = row.run;
  const done = finished(row);
  const overlaps = brief?.overlaps ?? [];
  const idle = brief ? now - brief.last_activity_ms : null;
  const failures =
    brief?.tests?.groups.flatMap((g) => g.failures.map((f) => ({ ...f, group: g.name }))) ?? [];
  const result = brief?.last_text ?? run.summary;
  return (
    <div className="flex flex-col gap-3 px-3.5 pb-3.5 pt-3">
      {trail.length > 0 && (
        <div className="-mb-1 flex min-w-0 items-center gap-1 text-[11.5px] text-tyba-text-faint">
          {trail.map((p) => (
            <span key={p.key} className="flex min-w-0 shrink items-center gap-1">
              <button
                type="button"
                onClick={p.onOpen}
                className="min-w-0 truncate rounded-[4px] text-tyba-text-muted hover:text-tyba-text hover:underline"
              >
                {p.label}
              </button>
              <CaretRight size={9} weight="bold" className="shrink-0" />
            </span>
          ))}
          <span className="min-w-0 shrink-[2] truncate">{nameOf(row)}</span>
        </div>
      )}
      <div className="flex min-w-0 items-center gap-2.5">
        <Dot row={row} waiting={waitingOn > 0} />
        <span className="min-w-0 truncate text-[13.5px] font-semibold text-tyba-text">{nameOf(row)}</span>
        <span className="hidden shrink-0 text-[11.5px] text-tyba-text-faint @min-[560px]:inline">{run.agent_type}</span>
        <span className="flex-1" />
        <span className="shrink-0 font-mono text-[11px] tabular-nums text-tyba-text-faint">
          {done
            ? t("dockDoneIn", { time: formatElapsed((run.ended_at_ms ?? now) - run.started_at_ms) })
            : flag?.kind === "stuck" || idle === null
              ? formatElapsed(row.elapsedMs)
              : t("dockLastAction", {
                  elapsed: formatElapsed(row.elapsedMs),
                  idle: formatElapsed(idle),
                })}
        </span>
      </div>
      {brief && <Ribbon steps={brief.steps} />}
      <Signals brief={brief} />
      {waitingOn > 0 && (
        <span className="text-[11.5px] text-tyba-text-muted">{t("dockWaitingOn", { count: waitingOn })}</span>
      )}

      {flag?.kind === "stuck" && (
        <Callout>
          <b className="font-semibold text-tyba-text">{t("dockStuckTitle", { time: formatElapsed(flag.ms) })}</b>{" "}
          {run.activity_tool && (
            <>
              {t("dockStuckLast")}{" "}
              <span className="font-mono text-tyba-text">
                {run.activity_tool} {run.activity_detail}
              </span>
              , {t("dockStuckTail")}
            </>
          )}
        </Callout>
      )}
      {overlaps.map((o) => (
        <Callout key={`${o.path}-${o.with_agent_id}`}>
          <b className="font-semibold text-tyba-text">{fileName(o.display)}</b> {t("dockOverlapAlso")}{" "}
          <b className="font-semibold text-tyba-text">{o.with_description || t("dockOtherSubagent")}</b>{" "}
          {t("dockOverlapTail")}
        </Callout>
      ))}

      {done && result && (
        <Section title={t("dockResult")}>
          <p className="text-[12.5px] leading-relaxed text-tyba-text">{result}</p>
        </Section>
      )}

      {/* TODO(2.2): a linha do arquivo ainda não abre o diff. A tela de Git só
          abre um arquivo direto na seção Turno, que é o turno do orquestrador
          já fechado — não o que este subagente editou agora. */}
      {brief && brief.files.length > 0 && (
        <Section title={t("dockTouched")}>
          <ul className="flex flex-col">
            {brief.files.map((f) => {
              const shared = overlaps.some((o) => o.path === f.path);
              const name = fileName(f.display);
              return (
                <li key={f.path} className="flex min-w-0 items-center gap-3 rounded-[6px] py-1 font-mono text-[12px]">
                  <span className="min-w-0 flex-1 truncate text-tyba-text" title={f.path}>
                    <span className="text-tyba-text-faint">{f.display.slice(0, f.display.length - name.length)}</span>
                    {name}
                  </span>
                  {shared && <Warning size={11} weight="bold" className="shrink-0 text-tyba-amber" />}
                  <span className="shrink-0 text-tyba-green">+{f.added}</span>
                  <span className="w-7 shrink-0 text-tyba-red">−{f.removed}</span>
                </li>
              );
            })}
          </ul>
        </Section>
      )}

      {failures.length > 0 && (
        <Section title={t("dockFailing")}>
          <ul className="flex flex-col gap-1.5">
            {failures.map((f) => (
              <li key={`${f.group}-${f.name}`} className="min-w-0 font-mono text-[12px]">
                <span className="text-tyba-red">✗ </span>
                <span className="text-tyba-text">{f.name}</span>
                {f.error && <span className="block truncate pl-3.5 text-tyba-text-muted">{f.error}</span>}
              </li>
            ))}
          </ul>
        </Section>
      )}

      {!done && brief?.last_text && (
        <Section title={t("dockSaidLast")}>
          <p className="text-[12.5px] leading-relaxed text-tyba-text-muted">{brief.last_text}</p>
        </Section>
      )}
    </div>
  );
}

function Callout({ children }: { children: React.ReactNode }) {
  return (
    <div className="flex gap-2.5 rounded-[10px] px-3 py-2.5 text-[12px] leading-relaxed text-tyba-text-muted shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber)_45%,transparent)]">
      <Warning size={13} weight="bold" className="mt-[3px] shrink-0 text-tyba-amber" />
      <span className="min-w-0">{children}</span>
    </div>
  );
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <span className="text-[10.5px] font-semibold uppercase tracking-[0.08em] text-tyba-text-faint">{title}</span>
      {children}
    </div>
  );
}

function Card({
  row,
  brief,
  flag,
  onOpen,
  waitingOn,
  openedBy,
}: {
  row: AgentTreeRow;
  brief: SubagentBrief | undefined;
  flag: Flag;
  onOpen: () => void;
  waitingOn: number;
  /** Quem abriu este subagente; `null` quando foi o agente. */
  openedBy: string | null;
}) {
  const { t } = useTranslation();
  const line = subagentLine(row.run);
  const done = finished(row);
  return (
    <button
      type="button"
      onClick={onOpen}
      className={`flex w-[256px] shrink-0 flex-col gap-2 rounded-[12px] p-3 text-left ${
        flag
          ? "tyba-pill-on shadow-[var(--tyba-pill-on),inset_0_0_0_1.5px_color-mix(in_srgb,var(--tyba-amber)_70%,transparent)]!"
          : "tyba-pill-on"
      }`}
    >
      {openedBy && (
        <span className="-mb-0.5 flex w-full min-w-0 items-center gap-1 text-[10.5px] text-tyba-text-faint">
          <ArrowElbowDownRight size={10} weight="bold" className="shrink-0" />
          <span className="truncate">{t("dockOpenedBy", { who: openedBy })}</span>
        </span>
      )}
      <span className="flex w-full min-w-0 items-center gap-2.5 text-[13px] font-semibold">
        <Dot row={row} waiting={waitingOn > 0} />
        <span className={`min-w-0 flex-1 truncate ${done ? "text-tyba-text-muted" : "text-tyba-text"}`}>
          {nameOf(row)}
        </span>
        <span className="shrink-0 font-mono text-[11px] font-medium tabular-nums text-tyba-text-faint">
          {formatElapsed(row.elapsedMs)}
        </span>
      </span>
      {brief && <Ribbon steps={brief.steps} />}
      {flag ? (
        <span className="flex min-w-0 items-start gap-1.5 text-[11.5px] leading-snug text-tyba-amber">
          <Warning size={11} weight="bold" className="mt-[2px] shrink-0" />
          <span className="line-clamp-2">{flagText(flag, t)}</span>
        </span>
      ) : done ? (
        <span className="line-clamp-2 text-[11.5px] leading-snug text-tyba-text-muted">{row.run.summary}</span>
      ) : waitingOn > 0 ? (
        <span className="text-[11.5px] leading-snug text-tyba-text-muted">
          {t("dockWaitingOn", { count: waitingOn })}
        </span>
      ) : line && (line.kind === "run" || line.kind === "tool") ? (
        <span className="-mt-2 -ml-[17px] block w-[calc(100%+17px)]">
          <NowBox line={line} compact />
        </span>
      ) : null}
      <Signals brief={brief} compact />
    </button>
  );
}
