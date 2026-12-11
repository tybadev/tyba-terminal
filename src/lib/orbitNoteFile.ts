// Nota como `.md` no disco (B5, quadro NotaNoDisco): o que a tela guarda do
// core e como mostra. Quem decide conflito, arquivo sumido e dado sensível é
// o core; aqui só o espelho dos estados e eventos dele, a base que volta no
// `saveGraph` e o que o nó desenha.

import { lineDiff, type LineDiffRow } from "./lineDiff";
import type { NoteEvent, NoteState } from "./orbit";

/** O que o nó Nota mostra do arquivo. `path` é sempre relativo à pasta do grafo. */
export type NoteView =
  | { status: "local" }
  | { status: "unconsented" }
  | { status: "unlinked" }
  | { status: "disk"; path: string; flash?: NoteFlash }
  | { status: "missing"; path: string; mine: string | null; copied?: boolean }
  | { status: "sensitive"; path: string; copied?: boolean }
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
  if (!view || !("path" in view)) return null;
  return view.path;
}

/** O estado lido do core; o caminho e o sinal de N2 que ele não traz ficam. */
export function viewOfState(state: NoteState, prev?: NoteView): NoteView {
  switch (state.status) {
    case "local":
    case "unconsented":
    case "unlinked":
      return { status: state.status };
    case "disk":
      return prev?.status === "disk" && prev.path === state.path && prev.flash
        ? { status: "disk", path: state.path, flash: prev.flash }
        : { status: "disk", path: state.path };
    case "missing":
      return prev?.status === "missing" && prev.path === state.path && prev.copied
        ? { status: "missing", path: state.path, mine: state.mine, copied: true }
        : { status: "missing", path: state.path, mine: state.mine };
    case "sensitive":
      return prev?.status === "sensitive" && prev.path === state.path && prev.copied
        ? { status: "sensitive", path: state.path, copied: true }
        : { status: "sensitive", path: state.path };
    case "conflict":
      return { status: "conflict", path: state.path, disk: state.disk, mine: state.mine };
    case "error":
      return { status: "error", path: notePath(prev), message: state.message };
  }
}

export function viewsFromStates(states: readonly NoteState[], prev: NoteViews): Map<string, NoteView> {
  return new Map(states.map((s) => [s.nodeId, viewOfState(s, prev.get(s.nodeId))]));
}

/**
 * A tela relê do core uma nota (ao abrir o grafo, depois de um note-changed
 * que chegou com salvar em voo, ou quando ela vira só leitura). `current`: o
 * texto no editor; `known`: o último que o core viu dela; `stored`: o do
 * banco agora; `hash` dele, a base. Devolve o que entra no editor e a base,
 * ou `null` para deixar como está.
 *
 * - Conflito pendente, ou sem arquivo com conflito: no editor vai a versão
 *   do dono que o core guarda (`mine`), nunca o banco.
 * - Sem arquivo ou sensível (`force`): o editor volta ao banco, só leitura.
 * - O resto: o banco entra se o dono não tem edição que o core não viu.
 */
export function reconcileNote(
  state: NoteState,
  current: string,
  known: string | undefined,
  stored: string,
  force: boolean,
): { markdown: string; base: string | null } | null {
  const untouched = known === undefined || current === known;
  if (state.status === "conflict") return untouched ? { markdown: state.mine, base: null } : null;
  if (state.status === "missing" && state.mine !== null) return { markdown: state.mine, base: null };
  if (force || untouched) return { markdown: stored, base: state.hash };
  return null;
}

/**
 * A nota virou só leitura (dado sensível ou arquivo sumido) e o editor vai trocar `current`
 * por `next`: o texto do dono que o core não viu (`known`: o último que ele
 * recebeu) sairia sem aviso. Devolve esse texto, para a área de
 * transferência, ou `null`. Nunca vai para o arquivo.
 */
export function unsavedOnReadOnly(
  current: string,
  known: string | undefined,
  next: string,
): string | null {
  if (known === undefined || current === known || current === next) return null;
  return current;
}

/** O aviso (dado sensível, arquivo sumido) diz que o digitado por último foi copiado. */
export function markCopied(views: NoteViews, nodeId: string): NoteViews {
  const v = views.get(nodeId);
  if ((v?.status !== "sensitive" && v?.status !== "missing") || v.copied) return views;
  const next = new Map(views);
  next.set(nodeId, { ...v, copied: true });
  return next;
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
      next.set(ev.nodeId, { status: "missing", path: ev.path, mine: ev.mine });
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
  // N5 só com o grafo sem pasta; importado ou ainda sem `.md`, nada.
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
 * (`known`: o último texto que o core respondeu ter recebido) e se não há
 * salvar em voo: a resposta dele pode ser um conflito, e o texto do evento
 * apagaria a versão do dono. Em voo, `defer`: a tela relê ao fim do salvar.
 * Com edição, fica o texto do dono, sem trocar a base, e o core abre o
 * conflito no salvar (N3).
 */
export function adoptChanged(
  current: string,
  known: string | undefined,
  ev: Extract<NoteEvent, { type: "changed" }>,
  saving: boolean,
): { title: string; markdown: string | null; base: string | null; defer: boolean } {
  if (saving) return { title: ev.title, markdown: null, base: null, defer: true };
  if (known !== undefined && current !== known) {
    return { title: ev.title, markdown: null, base: null, defer: false };
  }
  return { title: ev.title, markdown: ev.markdown, base: ev.hash, defer: false };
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
