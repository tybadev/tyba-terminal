// Nota como `.md` no disco (B5, quadro NotaNoDisco): o que a tela guarda do
// core e como mostra. Quem decide conflito, arquivo sumido e dado sensível é
// o core; aqui só o espelho dos estados e eventos dele, a base que volta no
// `saveGraph` e o que o nó desenha.

import { lineDiff, type LineDiffRow } from "./lineDiff";
import type { NoteEvent, NoteState } from "./orbit";

/** O que o nó Nota mostra do arquivo. `path` é sempre relativo à pasta do grafo. */
export type NoteView =
  | { status: "local" }
  | { status: "disk"; path: string; flash?: NoteFlash }
  | { status: "missing"; path: string }
  | { status: "sensitive"; path: string }
  | { status: "conflict"; path: string | null; disk: string; mine: string }
  | { status: "error"; path: string | null; message: string };

/** N2: "atualizada do disco" e as linhas que mudaram, por uns segundos. */
export interface NoteFlash {
  at: number;
  lines: number[];
}

/** Quanto o sinal de N2 fica à vista. */
export const NOTE_FLASH_MS = 3000;

export type NoteViews = ReadonlyMap<string, NoteView>;

/** O caminho do arquivo, quando a nota tem (ou teve) um. */
export function notePath(view: NoteView | undefined): string | null {
  if (!view || view.status === "local") return null;
  return view.path;
}

/** O estado lido do core; o caminho e o sinal de N2 que ele não traz ficam. */
export function viewOfState(state: NoteState, prev?: NoteView): NoteView {
  switch (state.status) {
    case "local":
      return { status: "local" };
    case "disk":
      return prev?.status === "disk" && prev.path === state.path && prev.flash
        ? { status: "disk", path: state.path, flash: prev.flash }
        : { status: "disk", path: state.path };
    case "missing":
    case "sensitive":
      return { status: state.status, path: state.path };
    case "conflict":
      return { status: "conflict", path: state.path, disk: state.disk, mine: state.mine };
    case "error":
      return { status: "error", path: notePath(prev), message: state.message };
  }
}

export function viewsFromStates(states: readonly NoteState[], prev: NoteViews): Map<string, NoteView> {
  return new Map(states.map((s) => [s.nodeId, viewOfState(s, prev.get(s.nodeId))]));
}

/** Conflitos pendentes ao abrir o grafo: a versão do dono de cada nota. */
export function pendingMine(states: readonly NoteState[]): [string, string][] {
  return states.flatMap((s): [string, string][] =>
    s.status === "conflict" ? [[s.nodeId, s.mine]] : [],
  );
}

/** As bases de quando a tela leu o grafo (o `hash` de cada `NoteState`). */
export function basesFromStates(states: readonly NoteState[]): Map<string, string> {
  return new Map(states.map((s) => [s.nodeId, s.hash]));
}

/**
 * Um evento do core. `before`: o texto que a tela tinha quando o arquivo
 * mudou fora e ela adotou o novo (marca as linhas que mudaram); `null` quando
 * ela manteve o do dono (o conflito vem do core no salvar).
 */
export function applyNoteEvent(
  views: NoteViews,
  ev: NoteEvent,
  opts: { before: string | null; at: number },
): Map<string, NoteView> {
  const next = new Map(views);
  const prev = views.get(ev.nodeId);
  switch (ev.type) {
    case "changed": {
      if (opts.before === null) {
        next.set(
          ev.nodeId,
          prev?.status === "conflict" ? { ...prev, path: ev.path } : { status: "disk", path: ev.path },
        );
        break;
      }
      next.set(ev.nodeId, {
        status: "disk",
        path: ev.path,
        flash: { at: opts.at, lines: changedLines(opts.before, ev.markdown) },
      });
      break;
    }
    case "conflict":
      next.set(ev.nodeId, { status: "conflict", path: notePath(prev), disk: ev.disk, mine: ev.mine });
      break;
    case "missing":
      next.set(ev.nodeId, { status: "missing", path: ev.path });
      break;
    case "sensitive":
      next.set(ev.nodeId, { status: "sensitive", path: ev.path });
      break;
    case "error":
      next.set(ev.nodeId, { status: "error", path: notePath(prev), message: ev.message });
      break;
  }
  return next;
}

/** Tira o sinal de N2 dado em `at` (um mais novo fica). */
export function clearFlash(views: NoteViews, nodeId: string, at: number): NoteViews {
  const v = views.get(nodeId);
  if (v?.status !== "disk" || v.flash?.at !== at) return views;
  const next = new Map(views);
  next.set(nodeId, { status: "disk", path: v.path });
  return next;
}

/** Índices (no texto novo) das linhas que entraram ou mudaram. */
export function changedLines(before: string, after: string): number[] {
  const out: number[] = [];
  let i = 0;
  for (const row of lineDiff(before, after)) {
    if (row.kind === "removed") continue;
    if (row.kind === "added") out.push(i);
    i++;
  }
  return out;
}

/** N3 "Ver diferença": − no disco, + a sua. */
export function noteDiff(disk: string, mine: string): LineDiffRow[] {
  return lineDiff(disk, mine);
}

/** Sem arquivo (N4) e com dado sensível: o TYBA não edita a nota. */
export function noteReadOnly(view: NoteView | undefined): boolean {
  return view?.status === "missing" || view?.status === "sensitive";
}

/** A pílula do cabeçalho: ⚠ mudou fora (N3), sem arquivo (N4), só no TYBA (N5). */
export type NotePill = "outside" | "gone" | "local";

export function notePill(view: NoteView | undefined): NotePill | null {
  switch (view?.status) {
    case "conflict":
      return "outside";
    case "missing":
      return "gone";
    case "local":
      return "local";
    default:
      return null;
  }
}

/**
 * O arquivo mudou fora e o core recarregou (note-changed). O título vem
 * sempre (um `mv` fora muda o nome, e o salvar seguinte não pode desfazê-lo).
 * O texto só entra se o dono não tem edição que o core ainda não viu
 * (`known`: o último texto em que tela e core concordam); senão fica o dele,
 * sem trocar a base, e o core abre o conflito no salvar (N3).
 */
export function adoptChanged(
  current: string,
  known: string | undefined,
  ev: Extract<NoteEvent, { type: "changed" }>,
): { title: string; markdown: string | null; base: string | null } {
  if (known !== undefined && current !== known) {
    return { title: ev.title, markdown: null, base: null };
  }
  return { title: ev.title, markdown: ev.markdown, base: ev.hash };
}

/**
 * As bases que vão num `saveGraph`: as que a tela recebeu do core e ainda
 * não mandou. Depois de mandada, quem guarda a base é o core (a de cada
 * gravação do dono); mandá-la de novo num salvar seguinte a faria velha.
 */
export function takeBases(bases: ReadonlyMap<string, string>): Record<string, string> {
  return Object.fromEntries(bases);
}

/** O salvar falhou: as bases mandadas voltam, menos as que chegaram depois. */
export function restoreBases(
  current: ReadonlyMap<string, string>,
  sent: Record<string, string>,
): Map<string, string> {
  const next = new Map(Object.entries(sent));
  for (const [k, v] of current) next.set(k, v);
  return next;
}

/** "Mostrar no Finder" no macOS; "Mostrar na pasta" no resto. */
export const revealLabelKey = (mac: boolean) => (mac ? "orbitNoteRevealMac" : "orbitNoteReveal");
