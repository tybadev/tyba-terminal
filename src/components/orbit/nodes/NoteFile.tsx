import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  CloudSlash,
  Copy,
  FileText,
  FileX,
  FloppyDisk,
  FolderOpen,
  FolderSimple,
  PlusMinus,
  Trash,
  Warning,
} from "@phosphor-icons/react";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { translateError } from "@/lib/errors";
import { noteDiff, notePath, notePill, revealLabelKey, type NoteView } from "@/lib/orbitNoteFile";
import { IS_MAC } from "@/lib/platform";
import { useNoteFiles } from "../useNoteFiles";

// As peças do B5 no nó Nota (quadro NotaNoDisco), com os componentes de hoje:
// a pílula de contorno inteiro (a do ↻ variáveis), a pílula neutra, o aviso
// neutro com ícone âmbar (o das gavetas) e o dropdown do TYBA.

const pillBase =
  "inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-[7px] text-[10.5px] whitespace-nowrap";

/** ⚠ mudou fora (N3), sem arquivo (N4), só no TYBA (N5). */
export function NoteFilePill({ view }: { view: NoteView | undefined }) {
  const { t } = useTranslation();
  const pill = notePill(view);
  if (!pill) return null;
  if (pill === "outside") {
    return (
      <span
        className={`${pillBase} text-tyba-amber shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber)_45%,transparent)]`}
      >
        <Warning size={11} />
        {t("orbitNoteOutside")}
      </span>
    );
  }
  return (
    <span
      className={`${pillBase} text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]`}
    >
      {pill === "gone" ? <FileX size={11} /> : <CloudSlash size={11} />}
      {t(pill === "gone" ? "orbitNoteGone" : "orbitNoteLocal")}
    </span>
  );
}

const btn =
  "nodrag inline-flex h-[26px] items-center gap-[7px] rounded-[6px] px-2.5 text-[11.5px] whitespace-nowrap";
const outline = `${btn} text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)] hover:bg-tyba-text/[.04]`;
const plain = `${btn} text-tyba-text-muted hover:text-tyba-text`;

/** O aviso dentro do nó, acima do texto: contorno inteiro neutro, ícone âmbar. */
function Notice({ icon, children, actions }: { icon: ReactNode; children: ReactNode; actions?: ReactNode }) {
  return (
    <div
      role="status"
      className="mx-2.5 mt-2 flex shrink-0 flex-col gap-2 rounded-[8px] border border-tyba-border-field bg-tyba-text/[.02] px-2.5 py-[9px] font-sans text-[11.5px] leading-[17px] text-tyba-text-muted [&_b]:font-medium [&_b]:text-tyba-text"
    >
      <div className="grid grid-cols-[auto_1fr] items-start gap-2.5">
        <span className="flex size-[22px] items-center justify-center rounded-[6px] bg-tyba-amber-tint text-tyba-amber">
          {icon}
        </span>
        <span className="min-w-0 break-words">{children}</span>
      </div>
      {actions && <div className="flex flex-wrap items-center gap-1.5">{actions}</div>}
    </div>
  );
}

/**
 * O aviso de cada estado: conflito (N3), arquivo sumido (N4), dado sensível
 * e erro. `diff`/`onDiff`: o Ver diferença do N3.
 */
export function NoteFileNotice({
  id,
  title,
  view,
  diff,
  onDiff,
  onRemove,
}: {
  id: string;
  title: string;
  view: NoteView | undefined;
  diff: boolean;
  onDiff: () => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation();
  const files = useNoteFiles();
  switch (view?.status) {
    case "conflict":
      return (
        <Notice
          icon={<Warning size={13} />}
          actions={
            <>
              <button type="button" className={outline} onClick={() => files.resolve(id, false)}>
                <ArrowClockwise size={12} />
                {t("orbitNoteReload")}
              </button>
              <button type="button" className={outline} onClick={() => files.resolve(id, true)}>
                <FloppyDisk size={12} />
                {t("orbitNoteKeepMine")}
              </button>
              <button
                type="button"
                aria-pressed={diff}
                onClick={onDiff}
                className={`nodrag ml-auto inline-flex items-center gap-1 text-[11px] whitespace-nowrap ${
                  diff ? "text-tyba-text" : "text-tyba-text-muted hover:text-tyba-text"
                }`}
              >
                <PlusMinus size={12} />
                {t(diff ? "orbitNoteHideDiff" : "orbitNoteShowDiff")}
              </button>
            </>
          }
        >
          <b>{t("orbitNoteOutsideTitle")}</b> {t("orbitNoteOutsideBody")}
        </Notice>
      );
    case "missing":
      return (
        <Notice
          icon={<FileX size={13} />}
          actions={
            <>
              <button type="button" className={outline} onClick={() => files.rewrite(id)}>
                <FloppyDisk size={12} />
                {t("orbitNoteRewrite")}
              </button>
              <button type="button" className={plain} onClick={onRemove}>
                <Trash size={12} />
                {t("orbitNoteRemove")}
              </button>
            </>
          }
        >
          <b>{t("orbitNoteGoneTitle", { name: fileName(view.path) || title })}</b>{" "}
          {t(view.mine === null ? "orbitNoteGoneBody" : "orbitNoteGoneMineBody")}
          {view.copied && <> {t("orbitNoteGoneCopied")}</>}
        </Notice>
      );
    case "sensitive":
      return (
        <Notice
          icon={<Warning size={13} />}
          actions={
            <button type="button" className={outline} onClick={() => files.openInEditor(id)}>
              <FileText size={12} />
              {t("orbitNoteOpenEditor")}
            </button>
          }
        >
          <b>{t("orbitNoteSensitive")}</b>
          {view.copied && <> {t("orbitNoteSensitiveCopied")}</>}
        </Notice>
      );
    case "error":
      return (
        <Notice icon={<Warning size={13} />}>
          <b>{t("orbitNoteErrorTitle")}</b> {translateError(view.message, t)}
        </Notice>
      );
    default:
      return null;
  }
}

const fileName = (path: string) => path.split("/").pop() ?? path;

/** N3 Ver diferença: as duas versões linha a linha (− no disco, + a sua). */
export function NoteFileDiff({ disk, mine }: { disk: string; mine: string }) {
  const { t } = useTranslation();
  return (
    <div className="nodrag nowheel mx-2.5 mt-2 min-h-0 shrink overflow-auto rounded-[6px] border border-tyba-border-strong bg-tyba-sunken font-mono text-[11px] leading-[18px]">
      <div className="flex gap-3 px-2 py-1 font-sans text-[10.5px] text-tyba-text-faint shadow-[inset_0_-1px_0_var(--tyba-line)]">
        <span className="text-tyba-red">− {t("orbitNoteDiskSide")}</span>
        <span className="text-tyba-green">+ {t("orbitNoteMineSide")}</span>
      </div>
      {noteDiff(disk, mine).map((r, i) => (
        <div
          key={i}
          className={`px-2 whitespace-pre ${
            r.kind === "removed"
              ? "bg-[color-mix(in_srgb,var(--tyba-red)_12%,transparent)] text-tyba-text"
              : r.kind === "added"
                ? "bg-[color-mix(in_srgb,var(--tyba-green)_12%,transparent)] text-tyba-text"
                : "text-tyba-text-muted"
          }`}
        >
          <span className="inline-block w-[14px] text-tyba-text-faint">
            {r.kind === "removed" ? "−" : r.kind === "added" ? "+" : " "}
          </span>
          {r.text}
        </div>
      ))}
    </div>
  );
}

/**
 * O rodapé da origem: o caminho relativo (N1) com o menu do arquivo; ↻
 * atualizada do disco (N2); riscado sem arquivo (N4); sem pasta do grafo e
 * Escolher pasta (N5).
 */
export function NoteFileSource({ id, view }: { id: string; view: NoteView | undefined }) {
  const { t } = useTranslation();
  const files = useNoteFiles();
  if (!view) return null;
  if (view.status === "local") {
    return (
      <span className="inline-flex min-w-0 items-center gap-1.5">
        <span>{t("orbitNoteNoDir")}</span>
        <span>·</span>
        <button
          type="button"
          onClick={files.chooseDir}
          className="nodrag inline-flex items-center gap-1 whitespace-nowrap text-tyba-text hover:underline"
        >
          <FolderSimple size={11} />
          {t("orbitNoteChooseDir")}
        </button>
      </span>
    );
  }
  if (view.status === "disk" && view.flash) {
    return (
      <span className="inline-flex items-center gap-[5px] whitespace-nowrap text-tyba-violet">
        <ArrowClockwise size={11} />
        {t("orbitNoteReloaded")}
      </span>
    );
  }
  const path = notePath(view);
  if (!path) return null;
  if (view.status === "missing") {
    return (
      <span className="inline-flex min-w-0 items-center gap-[5px]">
        <FileText size={11} className="shrink-0" />
        <span className="truncate line-through">{path}</span>
      </span>
    );
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label={t("orbitNoteFileMenu")}
          className="nodrag -ml-1 inline-flex max-w-full min-w-0 items-center gap-[5px] rounded-[4px] px-1 py-px align-bottom hover:bg-tyba-text/[.06] hover:text-tyba-text-muted data-[state=open]:bg-tyba-text/[.06] data-[state=open]:text-tyba-text-muted"
        >
          <FileText size={11} className="shrink-0" />
          <span className="truncate">{path}</span>
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" side="bottom">
        <DropdownMenuItem onSelect={() => files.openInEditor(id)}>
          <FileText size={13} />
          {t("orbitNoteOpenEditor")}
          <DropdownMenuShortcut className="font-sans">{t("orbitNoteEditorTab")}</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => files.reveal(id)}>
          <FolderOpen size={13} />
          {t(revealLabelKey(IS_MAC))}
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => files.copyPath(id)}>
          <Copy size={13} />
          {t("orbitNoteCopyPath")}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
