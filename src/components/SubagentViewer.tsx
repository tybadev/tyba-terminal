import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type PointerEvent,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft,
  ArrowsInSimple,
  ArrowsOutSimple,
  CaretDown,
  CaretUp,
  Check,
  Copy,
  FolderSimple,
  GitBranch,
  Stop,
  X,
} from "@phosphor-icons/react";

import {
  AGENTS_BELOW_FAMILY_WIDTH,
  nestRows,
  showsFamilyColumn,
} from "@/lib/subagentList";
import { AgentIcon } from "./icons/AgentIcon";
import { Button } from "./ui/button";
import { LoadingState } from "./ui/loading";
import { RoundWaterfall } from "./RoundWaterfall";

import type {
  ApprovalRequest,
  SessionId,
  SubagentContext,
  SubagentRun,
  SubagentSnapshot,
  TestReport,
  TranscriptEntry,
} from "@/lib/ipc";
import {
  agentsDetailPresence,
  onSubagentTranscript,
  subagentContext,
  subagentTranscript,
} from "@/lib/ipc";
import { buildAgentTree, formatElapsed, runLabelKey } from "@/lib/agentTree";
import { ownerHover, ownerPresent } from "@/lib/agentsDrawer";
import { useWindowActive } from "@/lib/useWindowActive";
import { writeClipboardText } from "@/lib/clipboard";
import { translateError } from "@/lib/errors";
import {
  EDIT_TOOLS,
  finalText,
  groupSteps,
  stepMatches,
  toolCount,
  toolLabel,
  testRows,
  testTone,
  visibleLines,
  visibleOutput,
  type ChildEnd,
  type StepFilter,
  type SubagentStep,
} from "@/lib/subagentSteps";

const MAX_ENTRIES = 1000;
const NO_APPROVALS: ApprovalRequest[] = [];

function useLiveClock(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active]);
  return now;
}

/** Carga inicial e streaming do transcript de UM subagente. */
function useSubagentEntries(sessionId: SessionId, run: SubagentRun | null) {
  const { t } = useTranslation();
  const agentId = run?.agent_id ?? null;

  const [entries, setEntries] = useState<TranscriptEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadAt, setLoadAt] = useState(() => Date.now());
  const [error, setError] = useState<string | null>(null);
  // Bumpado pelo "Tentar de novo": refaz a leitura inicial do transcript.
  const [reload, setReload] = useState(0);
  const [trimmed, setTrimmed] = useState(false);
  const cursorRef = useRef(0);
  const receivedRef = useRef(0);

  useEffect(() => {
    if (!agentId) {
      setEntries([]);
      cursorRef.current = 0;
      return;
    }
    let cancelled = false;
    setLoading(true);
    setError(null);
    setLoadAt(Date.now());
    setEntries([]);
    setTrimmed(false);
    cursorRef.current = 0;
    receivedRef.current = 0;
    void subagentTranscript(sessionId, agentId, null)
      .then((res) => {
        if (cancelled) return;
        if (res.cursor < cursorRef.current) return;
        cursorRef.current = res.cursor;
        receivedRef.current = res.entries.length;
        setTrimmed(res.entries.length > MAX_ENTRIES);
        setEntries(
          res.entries.length > MAX_ENTRIES
            ? res.entries.slice(res.entries.length - MAX_ENTRIES)
            : res.entries,
        );
      })
      .catch((e) => {
        if (!cancelled) setError(translateError(e, t));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, agentId, reload]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!agentId) return;
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void onSubagentTranscript((p) => {
      if (p.session_id !== sessionId || p.agent_id !== agentId) return;
      if (p.cursor <= cursorRef.current) return;
      cursorRef.current = p.cursor;
      receivedRef.current += p.entries.length;
      if (receivedRef.current > MAX_ENTRIES) setTrimmed(true);
      setEntries((prev) => {
        const merged = [...prev, ...p.entries];
        return merged.length > MAX_ENTRIES
          ? merged.slice(merged.length - MAX_ENTRIES)
          : merged;
      });
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [sessionId, agentId]);

  return {
    entries,
    loading,
    loadAt,
    error,
    trimmed,
    retry: () => setReload((n) => n + 1),
  };
}

type Loaded = ReturnType<typeof useSubagentEntries>;

/** "+ N linhas": abre no lugar o que estava recolhido. */
function MoreLines({
  count,
  output = false,
  onClick,
}: {
  count: number;
  /** Ao lado da lista de testes: "+ N linhas da saída". */
  output?: boolean;
  onClick: () => void;
}) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      className="mt-0.5 inline-block text-tyba-blue underline decoration-dotted"
    >
      {t(output ? "subagentOutputMore" : "subagentMoreLines", { count })}
    </button>
  );
}

/** Cargo e go agrupam por módulo; os outros, por arquivo. */
const BY_MODULE = new Set(["cargo", "go"]);

/** A lista ✓/✗ de um comando de teste que terminou (quadro
 * `TestesNoSubagente.html`): falhas em cima e abertas, verdes recolhidos. */
function TestList({ report }: { report: TestReport }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const unit = BY_MODULE.has(report.runner) ? "Modules" : "Files";
  const { failing, greenShown, greenHidden } = testRows(report, open);
  const count = (g: TestReport["groups"][number]) =>
    g.total != null ? `${g.passed ?? g.total - g.failed}/${g.total}` : null;
  return (
    <div className="my-1.5 whitespace-normal break-normal rounded-[8px] bg-tyba-text/[.04] px-2 py-1.5 text-[11.5px]">
      <div className="flex items-center gap-2.5 text-tyba-text">
        <span>
          {/* go sem -v só conta pacotes */}
          {t(
            report.runner === "go" && report.groups.every((g) => g.total == null)
              ? "subagentTestsPackages"
              : "subagentTestsTotal",
            { count: report.total },
          )}
        </span>
        <span className="text-tyba-green">✓ {report.passed}</span>
        {report.failed > 0 && (
          <span className="text-tyba-red">✗ {report.failed}</span>
        )}
        <span className="ml-auto text-tyba-text-faint">
          {[
            report.groups_total > 0 &&
              t(`subagentTests${unit}`, { count: report.groups_total }),
            report.duration,
          ]
            .filter(Boolean)
            .join(" · ")}
        </span>
      </div>
      {failing.map((g) => (
        <div key={g.name}>
          {/* Falha sem arquivo conhecido (saída cortada): sem cabeçalho. */}
          {g.name && (
            <div className="flex items-center gap-2 pt-[3px] text-tyba-red">
              <span className="w-3 text-center">✗</span>
              <span className="min-w-0 flex-1 truncate">{g.name}</span>
              <span className="text-tyba-text-faint">{count(g)}</span>
            </div>
          )}
          {g.failures.map((f, i) => (
            <div key={i} className="py-0.5 pl-5 text-tyba-red">
              ✗ {f.name}
              {f.error && (
                <span className="block truncate pl-3 text-tyba-text-faint">
                  {f.error}
                </span>
              )}
            </div>
          ))}
        </div>
      ))}
      {greenShown.map((g) => (
        <div
          key={g.name}
          className="flex items-center gap-2 pt-[3px] text-tyba-text-muted"
        >
          <span className="w-3 text-center text-tyba-green">✓</span>
          <span className="min-w-0 flex-1 truncate">{g.name}</span>
          <span className="text-tyba-text-faint">{count(g)}</span>
        </div>
      ))}
      {greenHidden > 0 && (
        <button
          type="button"
          onClick={() => setOpen(true)}
          className="pt-1 text-tyba-blue underline decoration-dotted"
        >
          {t(`subagentTestsGreen${unit}`, { count: greenHidden })}
        </button>
      )}
    </div>
  );
}

function DiffLine({
  line,
  number,
  width,
}: {
  line: string;
  number?: number;
  width: number;
}) {
  const sign = line[0];
  const body = line.slice(1);
  const tone =
    sign === "+"
      ? "bg-tyba-green/10 text-tyba-green"
      : sign === "-"
        ? "bg-tyba-red/10 text-tyba-red"
        : "text-tyba-text-faint";
  return (
    <span className={`block rounded-[3px] px-1 ${tone}`}>
      {number != null && `${String(number).padEnd(width)}  `}
      {sign === "+" || sign === "-" ? sign : " "} {body}
    </span>
  );
}

/** O corpo `⎿` de um passo: saída (cauda), diff (começo) ou o resumo do Read. */
function StepBody({
  use,
  result,
  live,
}: {
  use: TranscriptEntry | null;
  result: TranscriptEntry | null;
  live: boolean;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const name = use?.tool_name ?? "";
  // O diff do resultado (structuredPatch) tem número de linha; sem ele, o
  // montado do input na chamada.
  const diff =
    EDIT_TOOLS.has(name) && !result?.is_error
      ? (result?.diff ?? use?.diff ?? null)
      : null;
  const numbers = diff?.numbers ?? null;
  const numWidth = numbers ? String(Math.max(0, ...numbers)).length : 0;

  let head: string | null = null;
  let lines: string[] = [];
  let hidden = 0;
  let isDiff = false;
  let isTest = false;
  const tests = !diff && result ? (result.tests ?? null) : null;
  if (diff) {
    isDiff = true;
    head = `+${diff.added} −${diff.removed}`;
    const v = visibleLines(diff.lines, diff.total, "head");
    lines = open ? diff.lines : v.shown;
    hidden = open ? Math.max(0, diff.total - diff.lines.length) : v.hidden;
  } else if (!result) {
    if (!live) return null;
    head = use?.runs_tests ? t("subagentTestsLater") : t("subagentRunning");
  } else if (tests) {
    // A lista resume; a saída inteira segue no "+ N linhas da saída", sem
    // a linha que já está no topo.
    const all = result.output_lines ?? [];
    let at = all.length - 1;
    while (at >= 0 && !all[at].trim()) at--;
    head = at >= 0 ? all[at] : null;
    lines = open ? all.filter((_, i) => i !== at) : [];
    hidden =
      Math.max(result.output_total ?? all.length, all.length) -
      (at >= 0 ? 1 : 0);
  } else if (name === "Read" && !result.is_error) {
    head = t("subagentReadLines", { count: result.output_total ?? 0 });
  } else {
    const all = result.output_lines ?? (result.text ? [result.text] : []);
    const total = result.output_total ?? all.length;
    if (all.length === 0) head = t("subagentNoOutput");
    const v = visibleOutput(all, total);
    isTest = v.test;
    lines = open ? all : v.shown;
    hidden = open ? Math.max(0, total - all.length) : v.hidden;
  }

  return (
    <div
      className={`grid grid-cols-[auto_minmax(0,1fr)] gap-x-2 pl-[15px] ${
        result?.is_error ? "text-tyba-red" : "text-tyba-text-faint"
      }`}
    >
      <span>⎿</span>
      <div className="min-w-0 whitespace-pre-wrap break-all">
        {head && <span className="block">{head}</span>}
        {tests && <TestList report={tests} />}
        {isDiff
          ? lines.map((line, i) => (
              <DiffLine
                key={i}
                line={line}
                number={numbers?.[i]}
                width={numWidth}
              />
            ))
          : isTest
            ? lines.map((line, i) => {
                const tone = testTone(line);
                return (
                  <span
                    key={i}
                    className={`block ${
                      tone === "pass"
                        ? "text-tyba-green"
                        : tone === "fail"
                          ? "text-tyba-red"
                          : ""
                    }`}
                  >
                    {line || " "}
                  </span>
                );
              })
            : lines.length > 0 && <span className="block">{lines.join("\n")}</span>}
        {hidden > 0 && !open && (
          <MoreLines
            count={hidden}
            output={!!tests}
            onClick={() => setOpen(true)}
          />
        )}
      </div>
    </div>
  );
}

const CHILD_END_LINE = {
  done: "subagentChildDone",
  failed: "subagentChildFailed",
  stopped: "subagentChildStopped",
  blocked: "subagentChildBlocked",
} as const;
const CHILD_END_SEAL = {
  done: "subagentSealDone",
  failed: "subagentSealFailed",
  stopped: "subagentSealStopped",
  blocked: "subagentSealBlocked",
} as const;

function ChildEndIcon({ state }: { state: ChildEnd["state"] }) {
  const cls = "relative top-[1.5px] shrink-0";
  if (state === "done") return <Check size={11} weight="bold" className={`${cls} text-tyba-green`} />;
  if (state === "failed") return <X size={11} weight="bold" className={`${cls} text-tyba-red`} />;
  return <Stop size={9} weight="fill" className={`${cls} mx-px text-tyba-amber`} />;
}

/** O aviso de fim do filho, no cabeçalho do cartão do relatório dele. */
function ChildEndSeal({ end }: { end: ChildEnd }) {
  const { t } = useTranslation();
  return (
    <span className="flex shrink-0 items-baseline gap-1">
      <ChildEndIcon state={end.state} />
      {t(CHILD_END_SEAL[end.state])}
      {end.durationMs != null && ` · ${formatElapsed(end.durationMs)}`}
    </span>
  );
}

function StepRow({ step, live }: { step: SubagentStep; live: boolean }) {
  const { t } = useTranslation();
  if (step.kind === "prompt")
    return (
      <div className="whitespace-pre-wrap break-words rounded-[5px] bg-tyba-text/[.02] px-2.5 py-1.5 shadow-[inset_0_0_0_1px_var(--tyba-border)]">
        <span className="text-tyba-text-faint">&gt;</span> {step.text}
      </div>
    );

  if (step.kind === "report")
    return (
      <div className="whitespace-pre-wrap break-words rounded-[5px] bg-tyba-text/[.02] px-2.5 py-1.5 shadow-[inset_0_0_0_1px_var(--tyba-border)]">
        <div className="mb-1 flex items-baseline justify-between gap-3 text-tyba-text-faint">
          <span className="min-w-0">
            {step.from ? t("subagentReportFrom", { who: step.from }) : t("subagentReport")}
          </span>
          {step.end && <ChildEndSeal end={step.end} />}
        </div>
        {step.text}
      </div>
    );

  if (step.kind === "child_end")
    return (
      <div className="flex items-baseline gap-1.5 break-words text-tyba-text-faint">
        <ChildEndIcon state={step.end.state} />
        <span className="min-w-0">
          <span className="text-tyba-text-muted">{step.from ?? t("subagentChildUnnamed")}</span>{" "}
          {t(CHILD_END_LINE[step.end.state])}
          {step.end.durationMs != null && ` · ${formatElapsed(step.end.durationMs)}`}
        </span>
      </div>
    );

  if (step.kind === "say")
    return (
      <div className="whitespace-pre-wrap break-words font-sans text-[12px] text-tyba-text">
        <span className="font-mono text-tyba-green">⏺</span> {step.text}
      </div>
    );

  const { use, result } = step;
  const running = use != null && result == null && live;
  const dot = result?.is_error
    ? "text-tyba-red"
    : running
      ? "text-tyba-amber motion-safe:animate-pulse"
      : "text-tyba-green";
  return (
    <div>
      {use && (
        <div className="whitespace-pre-wrap break-words">
          <span className={dot}>⏺</span>{" "}
          <span className="text-tyba-text">{toolLabel(use.tool_name)}</span>
          {use.detail ? `(${use.detail})` : null}
        </div>
      )}
      <StepBody use={use} result={result} live={live} />
    </div>
  );
}

/**
 * Os passos no desenho do Claude, com "segue o fim": rolado até o fim,
 * acompanha o que chega; rolou para cima, para até voltar ao fim.
 */
function TranscriptView({
  run,
  loaded,
  steps,
  filter,
  showSummary,
  scrollClassName,
}: {
  run: SubagentRun | null;
  loaded: Loaded;
  steps: SubagentStep[];
  filter: StepFilter;
  showSummary: boolean;
  scrollClassName: string;
}) {
  const { t } = useTranslation();
  const { entries, loading, error, loadAt, trimmed, retry } = loaded;
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);
  const live = run != null && run.status !== "done";
  const shown = useMemo(
    () => steps.filter((s) => stepMatches(s, filter)),
    [steps, filter],
  );

  useEffect(() => {
    stickRef.current = true;
  }, [run?.agent_id]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el && stickRef.current) el.scrollTop = el.scrollHeight;
  }, [shown]);

  const onScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    stickRef.current = el.scrollTop + el.clientHeight >= el.scrollHeight - 24;
  };

  return (
    <div ref={scrollRef} onScroll={onScroll} className={scrollClassName}>
      {!run ? (
        <p className="px-1 py-3 text-[12px] text-tyba-text-faint">
          {t("subagentsViewerEmpty")}
        </p>
      ) : (
        <>
          {showSummary && run.status === "done" && run.summary && (
            <div className="mb-2 rounded-[5px] border border-tyba-green/40 bg-tyba-green/[.06] px-2.5 py-1.5">
              <p className="mb-0.5 text-[10px] uppercase tracking-wide text-tyba-green">
                {t("subagentsSummary")}
              </p>
              <p className="whitespace-pre-wrap break-words text-[12px] leading-relaxed text-tyba-text">
                {run.summary}
              </p>
            </div>
          )}
          {(loading || error) && entries.length === 0 && (
            <LoadingState
              op="subagent"
              step={t("loadSubagent")}
              startedAt={loadAt}
              slowCause={t("loadSubagentSlow")}
              error={error}
              onRetry={retry}
              shape="lines"
              rows={6}
            />
          )}
          {!loading && !error && entries.length === 0 && (
            <p className="px-1 py-3 text-[12px] text-tyba-text-faint">
              {t("subagentsViewerNoTranscript")}
            </p>
          )}
          {entries.length > 0 && shown.length === 0 && (
            <p className="px-1 py-3 text-[12px] text-tyba-text-faint">
              {t("subagentFilterEmpty")}
            </p>
          )}
          {trimmed && (
            <p className="pb-1.5 text-center text-[10px] text-tyba-text-faint">
              {t("subagentsViewerTrimmed")}
            </p>
          )}
          <div className="flex flex-col gap-[9px] font-mono text-[11.5px] leading-[18px] text-tyba-text-muted">
            {shown.map((step) => (
              <StepRow key={`${run.agent_id}-${step.key}`} step={step} live={live} />
            ))}
          </div>
        </>
      )}
    </div>
  );
}

/**
 * Transcript de UM subagente (prompt + tool calls + resultado), com carga
 * inicial e streaming. Usado no Orbit; o detalhe da lateral
 * (`SubagentDetail`) monta as mesmas peças com filtro e rodapé.
 */
export function SubagentTranscript({
  sessionId,
  run,
  scrollClassName,
}: {
  sessionId: SessionId;
  run: SubagentRun | null;
  scrollClassName: string;
}) {
  const loaded = useSubagentEntries(sessionId, run);
  const steps = useMemo(() => groupSteps(loaded.entries), [loaded.entries]);
  return (
    <TranscriptView
      run={run}
      loaded={loaded}
      steps={steps}
      filter="all"
      showSummary
      scrollClassName={scrollClassName}
    />
  );
}

/** Pede ao core o contexto do subagente; enquanto ele roda, de novo a cada
 *  poucos segundos (a branch e os arquivos mudam). Falha: sem chips. */
const CONTEXT_POLL_MS = 5000;

function useSubagentContext(
  sessionId: SessionId,
  agentId: string | null,
  live: boolean,
): SubagentContext | null {
  const [ctx, setCtx] = useState<SubagentContext | null>(null);
  useEffect(() => {
    setCtx(null);
  }, [sessionId, agentId]);
  useEffect(() => {
    if (!agentId) return;
    let cancelled = false;
    // Um pedido por vez: git travado (NFS) não empilha chamadas.
    let inflight = false;
    const load = () => {
      if (inflight) return;
      inflight = true;
      void subagentContext(sessionId, agentId)
        .then((c) => {
          if (!cancelled) setCtx(c);
        })
        .catch(() => {
          if (!cancelled) setCtx(null);
        })
        .finally(() => {
          inflight = false;
        });
    };
    load();
    const timer = live ? window.setInterval(load, CONTEXT_POLL_MS) : null;
    return () => {
      cancelled = true;
      if (timer != null) window.clearInterval(timer);
    };
  }, [sessionId, agentId, live]);
  return ctx;
}

function Chip({
  label,
  icon,
  title,
  children,
}: {
  label?: string;
  icon?: ReactNode;
  title?: string;
  children: ReactNode;
}) {
  return (
    <span
      title={title}
      className="inline-flex min-w-0 max-w-full items-center gap-[5px] rounded-[6px] px-2 py-[3px] text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border)]"
    >
      {icon}
      {label && <span className="shrink-0 text-tyba-text-faint">{label}</span>}
      <span className="min-w-0 truncate">{children}</span>
    </span>
  );
}

/** "Onde e com quê": modelo, pasta ou worktree, branch e arquivos mudados. */
function ContextRow({
  ctx,
  live,
  inline = false,
  narrowOnly = false,
}: {
  ctx: SubagentContext;
  live: boolean;
  /** Painel embaixo com 720px ou mais: os chips na linha do filtro, sem
   *  quebrar; só o último encolhe. */
  inline?: boolean;
  /** Painel embaixo: a linha própria dos chips só abaixo de 720px. */
  narrowOnly?: boolean;
}) {
  const { t } = useTranslation();
  if (!ctx.model && !ctx.folder && !ctx.branch && ctx.changed_files == null)
    return null;
  return (
    <div
      className={
        inline
          ? "hidden min-w-0 gap-1.5 overflow-hidden text-[11px] @min-[720px]:flex [&>*:not(:last-child)]:shrink-0"
          : `flex shrink-0 flex-wrap gap-1.5 px-4 pt-2.5 text-[11px]${
              narrowOnly ? " @min-[720px]:hidden" : ""
            }`
      }
    >
      {ctx.model && <Chip label={t("subagentCtxModel")}>{ctx.model}</Chip>}
      {ctx.folder && (
        <Chip
          icon={<FolderSimple size={11} className="shrink-0" />}
          label={t(ctx.is_worktree ? "subagentCtxWorktree" : "subagentCtxFolder")}
          title={ctx.cwd ?? undefined}
        >
          {ctx.folder}
        </Chip>
      )}
      {ctx.branch && (
        <Chip
          icon={<GitBranch size={11} className="shrink-0" />}
          label={t("subagentCtxBranch")}
        >
          {ctx.branch}
        </Chip>
      )}
      {ctx.changed_files != null && (
        <Chip>
          {t(live ? "subagentChangedFilesLive" : "subagentChangedFiles", {
            count: ctx.changed_files,
          })}
        </Chip>
      )}
    </div>
  );
}

const FILTERS: { id: StepFilter; key: string }[] = [
  { id: "all", key: "subagentFilterAll" },
  { id: "commands", key: "subagentFilterCommands" },
  { id: "edits", key: "subagentFilterEdits" },
];

/** A coluna marca quem pede aprovação, mas o cartão com os botões fica só
 *  na gaveta e no toast: aqui o clique leva ao subagente. */
const NO_INLINE_APPROVALS: ReadonlyMap<string, ApprovalRequest> = new Map();

/**
 * A família da rodada, só no painel embaixo (aba dividida): a mesma cascata
 * da gaveta do rodapé, numa coluna. Clicar troca o detalhe ao lado.
 */
function FamilyColumn({
  sessionId,
  runs,
  approvals,
  selectedId,
  onSelect,
}: {
  sessionId: SessionId;
  runs: SubagentRun[];
  approvals: ApprovalRequest[];
  selectedId: string | null;
  onSelect?: (agentId: string) => void;
}) {
  const now = useLiveClock(runs.some((r) => r.status !== "done"));
  const rows = useMemo(
    () => buildAgentTree(sessionId, runs, approvals, now).rows,
    [sessionId, runs, approvals, now],
  );
  const boxRef = useRef<HTMLElement>(null);
  useEffect(() => {
    boxRef.current
      ?.querySelector('[aria-pressed="true"]')
      ?.scrollIntoView({ block: "nearest" });
  }, [selectedId]);
  return (
    <aside
      ref={boxRef}
      style={{ width: AGENTS_BELOW_FAMILY_WIDTH }}
      className="hidden min-h-0 max-w-[45%] shrink-0 flex-col px-3 pb-2 shadow-[inset_-1px_0_0_var(--tyba-line)] @min-[720px]:flex"
    >
      <RoundWaterfall
        column
        rows={rows}
        now={now}
        inline={NO_INLINE_APPROVALS}
        selectedId={selectedId}
        onSelect={(id) => onSelect?.(id)}
        renderApproval={() => null}
      />
    </aside>
  );
}

/**
 * Mouse em cima ou foco de teclado dentro do detalhe: o core não o fecha no
 * fim da rodada enquanto o dono está nele. Mesma regra da gaveta: foco
 * deixado por clique não conta, e o mouse só conta mexendo em cima
 * (`ownerHover`); com a janela em segundo plano nada conta (`ownerPresent`).
 * Desmontar avisa a saída.
 */
function useOwnerPresence(sessionId: SessionId) {
  const [hover, setHover] = useState(false);
  const [focusWithin, setFocusWithin] = useState(false);
  const windowActive = useWindowActive();
  // Saiu para outro app: o hover que ficou não volta a contar sem mexer o mouse.
  useEffect(() => {
    if (!windowActive) setHover(false);
  }, [windowActive]);
  const present = ownerPresent({ windowActive, hover, focusWithin });
  const sent = useRef(false);
  useEffect(() => {
    if (present === sent.current) return;
    sent.current = present;
    void agentsDetailPresence(sessionId, present).catch(() => {});
  }, [present, sessionId]);
  useEffect(
    () => () => {
      if (sent.current) void agentsDetailPresence(sessionId, false).catch(() => {});
    },
    [sessionId],
  );
  return {
    onPointerMove: (e: PointerEvent<HTMLElement>) =>
      setHover((h) =>
        ownerHover(h, { type: "move", movementX: e.movementX, movementY: e.movementY }),
      ),
    onPointerLeave: () => setHover(false),
    onFocus: (e: FocusEvent<HTMLElement>) =>
      setFocusWithin(e.target.matches(":focus-visible")),
    onBlur: (e: FocusEvent<HTMLElement>) => {
      if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
        setFocusWithin(false);
      }
    },
  };
}

/**
 * Quadros S1–S3 (2.1): o detalhe de um subagente — na lateral de 520px ou
 * ampliado na área do pane — com o transcript no desenho do Claude, o filtro
 * no topo e o rodapé que diz se segue o fim ou se o resultado foi entregue.
 */
export function SubagentDetail({
  sessionId,
  snapshot,
  expanded,
  below = false,
  approvals = NO_APPROVALS,
  onToggleExpand,
  onClose,
  onStep,
}: {
  sessionId: SessionId;
  snapshot: SubagentSnapshot | null;
  /** Painel embaixo dos panes (aba dividida): a família entra numa coluna à
   *  esquerda (quadro DetalheHorizontal22). Na lateral nada muda. */
  below?: boolean;
  /** Pedidos pendentes: a coluna marca o subagente que pede aprovação. */
  approvals?: ApprovalRequest[];
  /** Troca o subagente em foco (as setas do cabeçalho). */
  onStep?: (agentId: string) => void;
  expanded: boolean;
  onToggleExpand: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const presence = useOwnerPresence(sessionId);
  const focusedId = snapshot?.focused ?? null;
  const run = useMemo(
    () => snapshot?.subagents.find((s) => s.agent_id === focusedId) ?? null,
    [snapshot, focusedId],
  );
  // Os vizinhos na rodada, na ordem da cascata da gaveta: quem navega pelas
  // setas vê a mesma sequência que vê lá.
  const roundRuns = useMemo(
    () =>
      run
        ? (snapshot?.subagents ?? []).filter(
            (s) => s.round === run.round && s.agent_id != null,
          )
        : [],
    [snapshot, run],
  );
  const [prevId, nextId] = useMemo(() => {
    if (!run) return [null, null] as const;
    const order = nestRows(
      [...roundRuns]
        .sort((a, b) => a.started_at_ms - b.started_at_ms)
        .map((s) => ({ run: s })),
    ).map((entry) => entry.row.run.agent_id as string);
    const at = order.indexOf(run.agent_id as string);
    return [order[at - 1] ?? null, order[at + 1] ?? null] as const;
  }, [roundRuns, run]);
  // O desenho do painel embaixo (filtro colado no passo a passo) e, com
  // família para mostrar, a coluna da cascata.
  const family = below && !expanded;
  const column = showsFamilyColumn({ below, expanded, roundSize: roundRuns.length });
  const live = run != null && run.status !== "done";
  const now = useLiveClock(live);
  const loaded = useSubagentEntries(sessionId, run);
  const steps = useMemo(() => groupSteps(loaded.entries), [loaded.entries]);
  const ctx = useSubagentContext(sessionId, run?.agent_id ?? null, live);
  const [filter, setFilter] = useState<StepFilter>("all");
  const [copied, setCopied] = useState(false);
  const result = run && !live ? (finalText(steps) ?? run.summary) : null;
  const delivered = run?.status === "done" && !run.interrupted && !run.blocked;

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const iconBtn =
    "inline-flex size-6 shrink-0 items-center justify-center rounded-[5px] text-tyba-text-faint hover:text-tyba-text";

  const detail = (
    // A presença do dono fica na caixa de fora, que não é recriada: o detalhe
    // de dentro troca de chave a cada subagente e perderia o `pointerleave`.
    // A lista (`aside`) conta como "em cima" junto com o detalhe.
    <div
      className={`flex min-h-0 min-w-0 flex-1${family ? " @container" : ""}`}
      {...(expanded ? {} : presence)}
    >
    {column && (
      <FamilyColumn
        sessionId={sessionId}
        runs={roundRuns}
        approvals={approvals}
        selectedId={focusedId}
        onSelect={onStep}
      />
    )}
    <div
      // Chave pelo subagente: trocar de linha na lista toca a entrada de novo.
      key={focusedId ?? "none"}
      className="flex min-h-0 min-w-0 flex-1 flex-col motion-safe:animate-tyba-detail-swap"
    >
      <header className="flex h-10 shrink-0 items-center gap-2 pl-4 pr-3 text-[12px] shadow-[inset_0_-1px_0_var(--tyba-line)]">
        {expanded && (
          <button
            type="button"
            onClick={onClose}
            aria-label={t("subagentBack")}
            title={t("subagentBack")}
            className={iconBtn}
          >
            <ArrowLeft size={14} />
          </button>
        )}
        <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-tyba-amber/[.1] text-tyba-amber">
          <AgentIcon size={12} />
        </span>
        <span className="shrink-0 whitespace-nowrap font-medium text-tyba-text">
          {run?.agent_type || t("agentsUnknownType")}
        </span>
        {run?.description && (
          <span className="min-w-0 truncate text-tyba-text-faint">
            {run.description}
          </span>
        )}
        <span className="flex-1" />
        {run &&
          (live ? (
            <span className="shrink-0 whitespace-nowrap text-[11px] text-tyba-green">
              ● {t("agentsLive")}
            </span>
          ) : (
            <span className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap text-[11px] text-tyba-text-faint">
              <Check size={11} />
              {t(runLabelKey(run))}
            </span>
          ))}
        {run && (
          <span className="shrink-0 font-mono text-[11px] text-tyba-text-faint">
            {formatElapsed((run.ended_at_ms ?? now) - run.started_at_ms)}
          </span>
        )}
        {onStep && (prevId || nextId) && (
          <>
            <button
              type="button"
              disabled={!prevId}
              onClick={() => prevId && onStep(prevId)}
              aria-label={t("subagentPrev")}
              title={t("subagentPrev")}
              className={`${iconBtn} disabled:opacity-35 disabled:hover:text-tyba-text-faint`}
            >
              <CaretUp size={13} />
            </button>
            <button
              type="button"
              disabled={!nextId}
              onClick={() => nextId && onStep(nextId)}
              aria-label={t("subagentNext")}
              title={t("subagentNext")}
              className={`${iconBtn} disabled:opacity-35 disabled:hover:text-tyba-text-faint`}
            >
              <CaretDown size={13} />
            </button>
          </>
        )}
        <button
          type="button"
          onClick={onToggleExpand}
          aria-label={expanded ? t("subagentCollapse") : t("subagentExpand")}
          title={expanded ? t("subagentCollapse") : t("subagentExpand")}
          className={iconBtn}
        >
          {expanded ? <ArrowsInSimple size={13} /> : <ArrowsOutSimple size={13} />}
        </button>
        <button
          type="button"
          onClick={onClose}
          aria-label={t("subagentsViewerClose")}
          className={iconBtn}
        >
          <X size={13} />
        </button>
      </header>
      {run && ctx && <ContextRow ctx={ctx} live={live} narrowOnly={family} />}
      {run && (
        <div className="flex shrink-0 items-center gap-2 px-4 pb-1.5 pt-2.5 text-[10.5px] text-tyba-text-faint">
          {!family && (
            <>
              <span>{t("subagentToolCount", { count: toolCount(steps) })}</span>
              <span className="flex-1" />
            </>
          )}
          <span
            role="radiogroup"
            className="inline-flex shrink-0 gap-0.5 rounded-[6px] p-0.5 shadow-[inset_0_0_0_1px_var(--tyba-border)]"
          >
            {FILTERS.map((f) => (
              <button
                key={f.id}
                type="button"
                role="radio"
                aria-checked={filter === f.id}
                onClick={() => setFilter(f.id)}
                className={`rounded-[4px] px-2 py-0.5 ${
                  filter === f.id
                    ? "bg-tyba-text/[.08] text-tyba-text"
                    : "hover:text-tyba-text"
                }`}
              >
                {t(f.key)}
              </button>
            ))}
          </span>
          {family && (
            <>
              <span className="shrink-0">
                {t("subagentToolCount", { count: toolCount(steps) })}
              </span>
              <span className="flex-1" />
              {ctx && <ContextRow ctx={ctx} live={live} inline />}
            </>
          )}
        </div>
      )}
      <TranscriptView
        run={run}
        loaded={loaded}
        steps={steps}
        filter={filter}
        showSummary={false}
        scrollClassName="min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-4 pb-3 pt-1.5"
      />
      {run && (live || delivered || result) && (
        <footer className="flex h-9 shrink-0 items-center gap-2 px-3.5 text-[11px] shadow-[inset_0_1px_0_var(--tyba-line)]">
          <span className="text-tyba-text-faint">
            {live ? t("subagentFollowsEnd") : delivered ? t("subagentDelivered") : null}
          </span>
          <span className="flex-1" />
          {!live && result && (
            <Button
              variant="outline"
              size="xs"
              onClick={() =>
                void writeClipboardText(result).then(() => setCopied(true))
              }
            >
              {copied ? <Check size={11} /> : <Copy size={11} />}
              {copied ? t("subagentCopied") : t("subagentCopyResult")}
            </Button>
          )}
        </footer>
      )}
    </div>
    </div>
  );

  if (!expanded) return detail;
  // S2: ampliado na área do pane, com a trilha de quem é.
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col" {...presence}>
      <div className="flex h-[34px] shrink-0 items-center gap-2 px-3.5 text-[12px] text-tyba-text-muted shadow-[inset_0_-1px_0_var(--tyba-line)]">
        <span className="flex text-tyba-amber">
          <AgentIcon size={13} />
        </span>
        <span>claude</span>
        <span className="text-tyba-text-faint">›</span>
        <span>{t("subagentCrumbAgents")}</span>
        <span className="text-tyba-text-faint">›</span>
        <span className="min-w-0 truncate text-tyba-text">
          {run?.description || run?.agent_type || t("agentsUnknownType")}
        </span>
        <span className="flex-1" />
        <span className="shrink-0 text-[11px] text-tyba-text-faint">
          {t("subagentEscBack")}
        </span>
      </div>
      {detail}
    </div>
  );
}
