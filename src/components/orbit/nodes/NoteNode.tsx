import { useContext, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { List, LockSimple, LockSimpleOpen, NotePencil } from "@phosphor-icons/react";
import type { NodeProps } from "@xyflow/react";

import type { NodeKind, StepState } from "@/lib/orbit";
import { checklistCount, isPlanNote, noteEditable, parseChecklist, planShown } from "@/lib/orbitPlan";
import { clockTime, freshWrite, lineAuthor, memoryAgents, noteMemoryLabel, writeOnBlur } from "@/lib/orbitTalk";
import { notePath, noteReadOnly } from "@/lib/orbitNoteFile";
import { useNoteFiles } from "../useNoteFiles";
import {
  NodeDeleteContext,
  NodeFrame,
  useCanvasActions,
  useOrbit,
  type OrbitFlowNode,
} from "./NodeFrame";
import { NoteFileDiff, NoteFileNotice, NoteFilePill, NoteFileSource } from "./NoteFile";

/** Ícone e cor de cada estado do passo (quadro OrbitPlano). */
const STEP_MARK: Record<StepState, { mark: string; tone: string }> = {
  done: { mark: "✓", tone: "text-tyba-green" },
  doing: { mark: "◐", tone: "text-tyba-blue" },
  todo: { mark: "○", tone: "text-tyba-text-faint" },
  failed: { mark: "✕", tone: "text-tyba-red" },
};

/**
 * A escrita de agente já posta em cada nota, e quando a tela abriu: o card
 * remontado (trocar de grafo, voltar à tela) não desfaz o que o dono editou
 * depois — mesma ideia do `freshPlans`.
 */
const appliedWrites = new Map<string, number>();
const OPENED_AT = Date.now();

/**
 * Nota em Markdown: vira arquivo para quem estiver ligado nela. Texto que é
 * checklist aparece como lista de passos; clicar volta ao markdown cru para
 * editar, e sair renderiza de novo. A nota de plano é do agente: só
 * leitura, mostra o checklist e nada mais. Ligada por memória, é nota viva:
 * os agentes escrevem, a cápsula diz quantos e tem o cadeado (agentes só
 * leem; o dono segue editando), e o rodapé diz quem escreveu por último.
 */
export function NoteNode({ id, data, selected }: NodeProps<OrbitFlowNode>) {
  const { t } = useTranslation();
  const { updateNode } = useCanvasActions();
  const { graph, run, live, runNumber, planWriters, createdIds } = useOrbit();
  const node = data.node;
  const kind = node.kind as Extract<NodeKind, { type: "note" }>;
  const locked = kind.locked === true;
  const [editing, setEditing] = useState(false);
  const plan = isPlanNote(id, graph.edges);
  // Plano: de qual execução é, e o texto dela (Execuções → #N mostra o daquela).
  const shown = plan
    ? planShown(id, kind.markdown, {
        run,
        number: runNumber,
        live,
        writer: planWriters.get(id),
        created: createdIds.has(id),
      })
    : null;
  const steps = parseChecklist(shown?.markdown ?? kind.markdown);
  // B5: o arquivo da nota (quadro NotaNoDisco). Sem arquivo ou com dado
  // sensível, só leitura; em conflito, o dono segue digitando.
  const files = useNoteFiles();
  const view = files.views.get(id);
  const del = useContext(NodeDeleteContext);
  const [diff, setDiff] = useState(false);
  const showDiff = diff && view?.status === "conflict";
  const flash = view?.status === "disk" ? view.flash?.lines : undefined;
  const editable = noteEditable(id, graph.edges) && !noteReadOnly(view);
  const count = steps ? checklistCount(steps) : null;
  // Nota viva (quadro MaestroConversa): agentes ligados por memória leem e
  // escrevem; o cadeado os deixa só lendo (o core recusa a escrita deles).
  const agents = memoryAgents(id, graph.edges);
  const memory = noteMemoryLabel(agents, locked, run?.status === "running");
  const written = run?.nodes[id]?.written ?? null;
  const setMarkdown = (markdown: string) =>
    updateNode(id, (n) =>
      n.kind.type === "note" ? { ...n, kind: { ...n.kind, markdown } } : n,
    );
  // O dono digitando: o texto de quando ele entrou no campo e a escrita de
  // agente que chegou nesse meio-tempo (entra ao sair, se ele não mudou nada).
  const atFocus = useRef<string | null>(null);
  const pending = useRef<string | null>(null);
  // Agente escreveu: o core já gravou o texto no grafo salvo; o canvas
  // acompanha, para o próximo salvar não o desfazer.
  useEffect(() => {
    if (!written || !freshWrite(id, written.at, appliedWrites, OPENED_AT)) return;
    appliedWrites.set(id, written.at);
    // O core já tem o texto do agente: não é edição do dono (B5).
    files.seen(id, written.markdown);
    if (atFocus.current !== null) {
      pending.current = written.markdown;
      return;
    }
    if (written.markdown !== kind.markdown) setMarkdown(written.markdown);
    // Só quando um agente escreve de novo.
  }, [written?.at]);
  const setLocked = (on: boolean) =>
    updateNode(id, (n) => (n.kind.type === "note" ? { ...n, kind: { ...n.kind, locked: on } } : n));

  const footer = shown
    ? t(shown.previous ? "orbitPlanPrevious" : "orbitPlanFooter")
    : written
      ? t("orbitNoteWrittenBy", { name: written.by, time: clockTime(written.at) })
      : undefined;
  const source = view?.status === "local" || notePath(view) !== null;

  return (
    <NodeFrame
      id={id}
      node={node}
      selected={selected}
      mark={plan ? <List size={13} weight="bold" /> : <NotePencil size={13} weight="bold" />}
      markTone="text-tyba-violet"
      paper
      extra={
        <>
          <NoteFilePill view={view} />
          {shown?.number && (
            <span className="shrink-0 text-[11.5px] text-tyba-text-faint">
              · {t("orbitPlanRun", { number: shown.number })}
            </span>
          )}
          {count && (
            <span className="shrink-0 text-[11.5px] text-tyba-violet">
              {t("orbitPlanCount", count)}
            </span>
          )}
          {memory && (
            <span className="min-w-0 shrink truncate text-[11.5px] text-tyba-violet">
              {t(memory.key, memory.params)}
            </span>
          )}
          {!plan && (agents > 0 || locked) && (
            <button
              type="button"
              aria-pressed={locked}
              aria-label={t("orbitNoteLock")}
              title={t(locked ? "orbitNoteLockedHint" : "orbitNoteUnlockedHint")}
              onClick={() => setLocked(!locked)}
              className={`nodrag flex shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[11.5px] hover:bg-tyba-text/[.06] ${
                locked ? "text-tyba-violet" : "text-tyba-text-faint hover:text-tyba-text"
              }`}
            >
              {locked ? <LockSimple size={12} weight="bold" /> : <LockSimpleOpen size={12} />}
              {t(locked ? "orbitYesShort" : "orbitNoShort")}
            </button>
          )}
        </>
      }
      meta={
        (footer || source) && (
          <NoteFooter text={footer} source={source && <NoteFileSource id={id} view={view} />} />
        )
      }
      details={[
        { label: t("orbitDetailKind"), value: t("orbitKindNote") },
        { label: t("orbitOutput"), value: `${t("orbitEdge_context")}, ${t("orbitEdge_file")}` },
        ...(notePath(view) ? [{ label: t("orbitNoteFile"), value: notePath(view) }] : []),
      ]}
    >
      <NoteFileNotice
        id={id}
        title={node.title}
        view={view}
        diff={showDiff}
        onDiff={() => setDiff((v) => !v)}
        onRemove={() => del.request(id)}
      />
      {showDiff && view.status === "conflict" && <NoteFileDiff disk={view.disk} mine={view.mine} />}
      {showDiff ? null : !editable || (steps && !editing) ? (
        <div
          {...(editable && {
            role: "button",
            tabIndex: 0,
            "aria-label": t("orbitNoteEdit"),
            title: t("orbitNoteEdit"),
            onClick: () => setEditing(true),
            onKeyDown: (e: KeyboardEvent) => e.key === "Enter" && setEditing(true),
          })}
          className={`nodrag nowheel min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-3 font-sans text-[13px] leading-[1.45] text-tyba-text${editable ? " cursor-text" : ""}${shown?.previous ? " opacity-50" : ""}${view?.status === "missing" ? " text-tyba-text-muted opacity-60" : ""}`}
        >
          {(shown?.waiting || shown?.none) && (
            <div className="py-1.5 text-tyba-text-faint">
              {t(shown.waiting ? "orbitPlanWaiting" : "orbitPlanNone")}
            </div>
          )}
          {!steps && !shown?.waiting && !shown?.none && (
            <NoteText markdown={shown?.markdown ?? kind.markdown} flash={flash} />
          )}
          {steps?.map((s, i) => (
            <div key={i}>
              <div className="flex items-start gap-2.5 py-1.5">
                <span className={`w-4 shrink-0 text-center ${STEP_MARK[s.state].tone}`}>
                  {STEP_MARK[s.state].mark}
                </span>
                <span
                  className={
                    s.state === "done"
                      ? "text-tyba-text-muted line-through decoration-tyba-text-faint"
                      : undefined
                  }
                >
                  {s.text}
                </span>
              </div>
              {s.made.map((m, j) => (
                <div
                  key={j}
                  className="-mt-1 pl-[26px] font-mono text-[11px] text-tyba-text-faint"
                >
                  {t("orbitPlanMade", { made: m })}
                </div>
              ))}
            </div>
          ))}
        </div>
      ) : (
        <textarea
          aria-label={t("orbitNoteBody")}
          placeholder={t("orbitNoteBody")}
          spellCheck={false}
          autoCorrect="off"
          autoCapitalize="off"
          autoFocus={editing}
          value={kind.markdown}
          onChange={(e) => setMarkdown(e.target.value)}
          onFocus={() => {
            atFocus.current = kind.markdown;
            pending.current = null;
          }}
          onBlur={() => {
            const apply = writeOnBlur(atFocus.current ?? kind.markdown, kind.markdown, pending.current);
            atFocus.current = null;
            pending.current = null;
            if (apply !== null) setMarkdown(apply);
            setEditing(false);
          }}
          className="nodrag nowheel min-h-0 w-full flex-1 resize-none bg-transparent px-4 pt-1 pb-3 font-sans text-[13px] leading-[1.6] text-tyba-text outline-none placeholder:text-tyba-text-ghost"
        />
      )}
    </NodeFrame>
  );
}

/**
 * O texto da nota. Linha escrita por agente (` (dev, 14:22)` no fim) fica em
 * destaque com a autoria em cinza violeta; havendo alguma, as outras ficam
 * apagadas (quadro MaestroConversa).
 */
function NoteText({ markdown, flash }: { markdown: string; flash?: readonly number[] }) {
  const lines = markdown.split("\n").map((l) => ({ line: l, by: lineAuthor(l) }));
  // N2: as linhas que mudaram fora ganham o fundo violeta fraco por uns segundos.
  const mark = (i: number) => (flash?.includes(i) ? CHANGED_LINE : undefined);
  if (!lines.some((l) => l.by)) {
    if (!flash?.length) return <div className="whitespace-pre-wrap">{markdown}</div>;
    return (
      <div className="whitespace-pre-wrap">
        {lines.map(({ line }, i) => (
          <div key={i} className={mark(i)}>
            {line || "\u00a0"}
          </div>
        ))}
      </div>
    );
  }
  return (
    <div className="whitespace-pre-wrap text-tyba-text-muted">
      {lines.map(({ line, by }, i) => (
        <div key={i} className={mark(i)}>
          {by ? (
            <span className="text-tyba-text">
              {by.text}{" "}
              <span className="text-[color-mix(in_srgb,var(--tyba-violet)_45%,var(--tyba-text-faint))]">
                {by.author}
              </span>
            </span>
          ) : (
            line || "\u00a0"
          )}
        </div>
      ))}
    </div>
  );
}

const CHANGED_LINE = "rounded-[3px] bg-[color-mix(in_srgb,var(--tyba-violet)_16%,transparent)]";

/**
 * O rodapé da nota: o de hoje (quem escreveu, o plano) e, depois dele, a
 * origem do arquivo (quadro NotaNoDisco N1).
 */
function NoteFooter({ text, source }: { text?: string; source?: ReactNode }) {
  if (!text && !source) return null;
  return (
    <span className="inline-flex max-w-full min-w-0 items-center gap-1.5">
      {text && <span className="shrink-0">{text}</span>}
      {text && source && <span>·</span>}
      {source}
    </span>
  );
}
