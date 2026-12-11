import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft,
  ClockCounterClockwise,
  Files,
  GitDiff,
  GitPullRequest,
  Lightning,
  PlusMinus,
  X,
  type Icon,
} from "@phosphor-icons/react";

import "./gitScreen.css";
import { Button } from "@/components/ui/button";
import { CiView } from "./CiView";
import { DiffView } from "./DiffView";
import { GitChangesView } from "./GitChangesView";
import { GitHistoryView } from "./GitHistoryView";
import { GitTurnView } from "./GitTurnView";
import { PrDetailView } from "./PrDetailView";
import { PrListView } from "./PrListView";
import { requestConfirm } from "../lib/confirm";
import { translateError } from "../lib/errors";
import {
  hasTurnDiff,
  railSections,
  resolvePlace,
  setGitPlace,
  slideOf,
  useGitPlace,
  type GitPlace,
  type GitSection,
} from "../lib/gitScreen";
import {
  forgeWorkflowRuns,
  sessionFetch,
  worktreePull,
  worktreePush,
  type ConflictState,
  type RepoSnapshot,
  type Session,
  type SessionId,
} from "../lib/ipc";
import { snapshotForDir } from "../lib/repoSnapshots";

const RAIL: Record<GitSection, { icon: Icon; label: string }> = {
  changes: { icon: Files, label: "gitScreenChanges" },
  turn: { icon: PlusMinus, label: "gitScreenTurn" },
  review: { icon: GitDiff, label: "gitScreenReview" },
  history: { icon: ClockCounterClockwise, label: "gitScreenHistory" },
  prs: { icon: GitPullRequest, label: "gitScreenPrs" },
  ci: { icon: Lightning, label: "gitScreenCi" },
};

function agentOf(session: Session): string | null {
  if (session.kind.type !== "agent") return null;
  const { runner } = session.kind;
  if (typeof runner !== "string") return runner.custom;
  return runner === "claude_code" ? "claude" : runner;
}

/**
 * Tela cheia de Git (protótipo "Git em tela cheia"). Cobre abas e shell; a
 * sidebar de sessões, o header e a barra de status seguem visíveis. Trilho na
 * borda direita; cada seção ocupa a página inteira.
 */
export function GitScreen({
  session,
  repoRoot,
  snapshots,
  exiting,
  editor,
  suggestAgent,
  onClose,
  onFocusSession,
  findSession,
  onSendToAgent,
  onResolveConflicts,
  onOpenSession,
}: {
  session: Session;
  repoRoot: string | null;
  snapshots: Record<string, RepoSnapshot>;
  exiting: boolean;
  editor: string;
  suggestAgent: string;
  onClose: () => void;
  onFocusSession: (id: SessionId) => void;
  findSession: (id: SessionId) => Session | undefined;
  onSendToAgent: (target: Session, prompt: string) => Promise<void>;
  onResolveConflicts: (target: Session, state: ConflictState) => Promise<void>;
  /** "Abrir no TYBA" de um PR sem sessão: põe a sessão numa aba e foca. */
  onOpenSession: (opened: Session) => Promise<void>;
}) {
  const { t } = useTranslation();
  const hasWorktree = Boolean(session.worktree);
  const hasTurn = hasTurnDiff(session);
  const place = resolvePlace(useGitPlace(session.id), hasWorktree, hasTurn);
  const prev = useRef<GitPlace>(place);
  const [slide, setSlide] = useState<"up" | "down" | "left" | "right">("up");
  const [busy, setBusy] = useState<null | "fetch" | "pull" | "push">(null);
  const [note, setNote] = useState<{ text: string; error: boolean } | null>(null);
  const [ciFailing, setCiFailing] = useState(false);
  // Foco na tela ao abrir: sem isso o Esc cai no terminal por baixo.
  const sectionRef = useRef<HTMLElement>(null);
  useEffect(() => {
    sectionRef.current?.focus({ preventScroll: true });
  }, []);

  const go = (next: GitPlace) => {
    setSlide(slideOf(prev.current, next));
    prev.current = next;
    setGitPlace(session.id, next);
  };
  // Pedido de fora (Ver diff, abrir PR) também anima.
  useEffect(() => {
    if (prev.current.section !== place.section || prev.current.pr !== place.pr) {
      setSlide(slideOf(prev.current, place));
      prev.current = place;
    }
  }, [place]);

  const snapshot = repoRoot ? snapshotForDir(snapshots, repoRoot) : undefined;
  const sections = railSections(hasWorktree, hasTurn);

  useEffect(() => {
    let alive = true;
    void forgeWorkflowRuns(session.id, false)
      .then((runs) => {
        if (!alive || !runs) return;
        const branch = snapshot?.branch;
        // O ponto vermelho é o último resultado: um run ainda rodando não apaga
        // a falha do anterior (quadro: CI rodando e o ponto aceso).
        const latest = runs.find(
          (r) => (!branch || r.head_branch === branch) && r.status === "completed",
        );
        setCiFailing(latest?.conclusion === "failure");
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [session.id, snapshot?.branch]);

  const run = async (kind: "fetch" | "pull" | "push") => {
    if (busy) return;
    if (kind === "push") {
      const ok = await requestConfirm({
        title: t("gitScreenPushConfirm", { branch: snapshot?.branch ?? "HEAD" }),
        detail: t("gitScreenPushConfirmDetail"),
        confirmLabel: t("gitScreenPush"),
      });
      if (!ok) return;
    }
    setBusy(kind);
    setNote(null);
    try {
      if (kind === "fetch") {
        await sessionFetch(session.id);
        setNote({ text: t("gitScreenFetched"), error: false });
      } else if (kind === "pull") {
        const count = await worktreePull(session.id);
        setNote({
          text: count === 0 ? t("gitScreenPulledNone") : t("gitScreenPulled", { count }),
          error: false,
        });
      } else {
        await worktreePush(session.id);
        setNote({ text: t("diffPushed"), error: false });
      }
    } catch (e) {
      setNote({ text: translateError(e, t), error: true });
    } finally {
      setBusy(null);
    }
  };

  const titleKey =
    place.section === "prs" && place.pr !== null ? "tabPr" : RAIL[place.section].label;
  const ahead = snapshot?.ahead ?? null;
  const behind = snapshot?.behind ?? null;
  const changed = snapshot?.status?.changed ?? 0;
  const animClass = `tyba-git-in-${slide}`;
  const sectionKey = `${place.section}:${place.pr ?? ""}`;

  return (
    <section
      ref={sectionRef}
      tabIndex={-1}
      aria-label={t("gitScreenTitle")}
      data-exiting={exiting}
      className="tyba-git-screen absolute inset-0 z-30 flex outline-none flex-row-reverse"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || e.defaultPrevented) return;
        const target = e.target as HTMLElement;
        if (
          target.isContentEditable ||
          target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT"
        ) {
          return;
        }
        e.preventDefault();
        onClose();
      }}
    >
      <nav
        aria-label={t("gitScreenSections")}
        className="tyba-frost relative flex w-[52px] shrink-0 flex-col items-center gap-1.5 tyba-divide-l py-2.5"
      >
        {sections.map((key) => {
          const { icon: SectionIcon, label } = RAIL[key];
          const on = key === place.section;
          const badge =
            key === "changes" && changed > 0 ? (
              <span className="absolute right-0 top-px flex h-4 min-w-4 items-center justify-center rounded-full bg-[var(--tyba-spark,var(--tyba-amber))] px-1 text-[10px] font-bold text-[var(--tyba-on-spark,var(--tyba-text-inverse))]">
                {changed > 99 ? "99+" : changed}
              </span>
            ) : key === "ci" && ciFailing ? (
              <span className="absolute right-1.5 top-1.5 size-[7px] rounded-full bg-tyba-red-fill shadow-[0_0_0_2px_var(--tyba-ring-bg,transparent)]" />
            ) : null;
          return (
            <button
              key={key}
              type="button"
              aria-label={t(label)}
              aria-pressed={on}
              title={t(label)}
              onClick={() => go({ section: key, pr: null })}
              className={`relative flex size-9 items-center justify-center rounded-[10px] transition-colors ${
                on ? "tyba-icon-on text-tyba-blue" : "text-tyba-text-faint hover:text-tyba-text"
              }`}
            >
              <SectionIcon size={17} />
              {badge}
            </button>
          );
        })}
        <span className="flex-1" />
        <button
          type="button"
          aria-label={t("gitScreenClose")}
          title={t("gitScreenClose")}
          onClick={onClose}
          className="flex size-9 items-center justify-center rounded-[10px] text-tyba-text-faint hover:text-tyba-text"
        >
          <X size={15} />
        </button>
      </nav>

      <div className="tyba-frost flex min-w-0 flex-1 flex-col">
        <div className="flex h-[46px] shrink-0 items-center gap-3 tyba-divide-b px-[18px] text-[12px]">
          {place.section === "prs" && place.pr !== null && (
            <button
              type="button"
              className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-[12.5px] text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-line)] hover:text-tyba-text focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
              onClick={() => go({ section: "prs", pr: null })}
            >
              <ArrowLeft size={13} />
              {t("gitScreenPrs")}
            </button>
          )}
          <span className="shrink-0 text-[15px] font-bold tracking-[-0.01em] text-tyba-text">
            {t(titleKey, { number: place.pr ?? 0 })}
          </span>
          <span className="min-w-0 flex-1 truncate text-[12px] text-tyba-text-faint">
            {note ? (
              <span className={note.error ? "text-tyba-red" : "text-tyba-green"} title={note.text}>
                {note.text}
              </span>
            ) : (
              // Quadro: "api · claude" — a sessão (a pasta, como na barra
              // lateral) e o agente dela.
              [session.repo_root?.split("/").filter(Boolean).pop() ?? session.title, agentOf(session)]
                .filter(Boolean)
                .join(" · ")
            )}
          </span>
          <span className="flex shrink-0 items-center gap-2">
            {snapshot?.branch && <span className="font-mono font-semibold text-tyba-blue">{snapshot.branch}</span>}
            {ahead !== null && behind !== null && (
              <span className="font-mono text-tyba-text-muted">
                ↑{ahead} ↓{behind} {snapshot?.upstream ?? ""}
              </span>
            )}
            <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => void run("fetch")}>
              {busy === "fetch" ? t("gitScreenFetching") : t("gitScreenFetch")}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={busy !== null || behind === null}
              onClick={() => void run("pull")}
            >
              {busy === "pull" ? t("gitScreenPulling") : t("gitScreenPull")}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={busy !== null}
              onClick={() => void run("push")}
            >
              {busy === "push"
                ? t("diffPushing")
                : ahead
                  ? `${t("gitScreenPush")} ↑${ahead}`
                  : t("gitScreenPush")}
            </Button>
          </span>
        </div>

        <div key={sectionKey} className={`relative flex min-h-0 flex-1 ${animClass}`}>
          {place.section === "changes" && (
            <GitChangesView session={session} suggestAgent={suggestAgent} />
          )}
          {place.section === "turn" && session.last_turn && (
            <GitTurnView
              sessionId={session.id}
              turn={session.last_turn}
              initialPath={place.path ?? null}
            />
          )}
          {place.section === "review" && (
            <DiffView
              key={session.id}
              session={session}
              editor={editor}
              suggestAgent={suggestAgent}
              expanded
              asTab
              onToggleExpand={() => {}}
              onClose={onClose}
              onSendToAgent={(prompt) => onSendToAgent(session, prompt)}
              onResolveConflicts={(state) => onResolveConflicts(session, state)}
            />
          )}
          {place.section === "history" && <GitHistoryView session={session} />}
          {place.section === "prs" && place.pr === null && (
            <PrListView
              session={session}
              onFocusSession={onFocusSession}
              onOpenPr={(n) => go({ section: "prs", pr: n })}
            />
          )}
          {place.section === "prs" && place.pr !== null && (
            <PrDetailView
              session={session}
              number={place.pr}
              onForward={async (sid, prompt) => {
                const target = findSession(sid);
                if (target) await onSendToAgent(target, prompt);
              }}
              onOpenSession={onOpenSession}
            />
          )}
          {place.section === "ci" && (
            <CiView
              session={session}
              branch={snapshot?.branch ?? null}
              onSendToAgent={(prompt) => onSendToAgent(session, prompt)}
            />
          )}
        </div>
      </div>
    </section>
  );
}
