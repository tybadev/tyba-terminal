// Design Mode do Orbit (B7): tipos e chamadas do core (`orbit/design.rs`).
// Todo o estado (print parado, recorte) mora no core; a tela só mostra o
// que recebe. O PNG que chega aqui já vem com os campos sensíveis cobertos.

import { invoke } from "@tauri-apps/api/core";

import type { Draft } from "./orbitCompose";

/** Retângulo em px CSS da janela da página. */
export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Point {
  x: number;
  y: number;
}

/** Elemento no ponto, lido sem a página ver; nome e seletor redigidos. */
export interface PageElement {
  role: string;
  name: string;
  rect: Rect;
  selector: string;
}

export type Shape =
  | { kind: "element"; element: PageElement }
  | { kind: "box"; rect: Rect }
  | { kind: "arrow"; from: Point; to: Point; target?: PageElement | null }
  | { kind: "text"; at: Point };

/** Uma marca: número 1–9, a forma e a nota (até 300 caracteres). */
export interface Mark {
  n: number;
  shape: Shape;
  note: string;
}

export const MAX_MARKS = 9;
export const MAX_NOTE_CHARS = 300;

/** O print parado do modo (PNG já coberto, em base64). */
export interface FrozenView {
  id: string;
  url: string;
  pngB64: string;
  /** Tamanho do PNG, em px. */
  width: number;
  height: number;
  /** Tamanho da página, em px CSS (as marcas usam esta escala). */
  cssWidth: number;
  cssHeight: number;
  /** O texto à vista tem algo que a redação pega (aviso do C6). */
  sensitive: boolean;
  at: number;
}

/** O anexo do compositor. */
export interface ClipInfo {
  id: string;
  url: string;
  width: number;
  height: number;
  marks: number;
  cropped: boolean;
  sensitive: boolean;
  /** "1 nota", redigidas, na ordem das marcas. */
  notes: string[];
  pngB64: string;
}

/** `tooBig`: passou de 8 MB; a tela oferece "Só a área das marcas". */
export type CutOutcome =
  | { status: "ready"; clip: ClipInfo }
  | { status: "tooBig"; bytes: number; onlyMarks: boolean };

export const elementAt = (graphId: string, nodeId: string, x: number, y: number) =>
  invoke<PageElement>("orbit_design_element_at", { graphId, nodeId, x, y });

export const freezePage = (graphId: string, nodeId: string) =>
  invoke<FrozenView>("orbit_design_freeze", { graphId, nodeId });

export const discardFrozen = (graphId: string, nodeId: string) =>
  invoke<void>("orbit_design_discard", { graphId, nodeId });

export const cutClip = (
  graphId: string,
  nodeId: string,
  printId: string,
  marks: Mark[],
  onlyMarks: boolean,
) => invoke<CutOutcome>("orbit_design_cut", { graphId, nodeId, printId, marks, onlyMarks });

/** Destino padrão (decisão 7); `null`: abrir o Para. */
export const designTarget = (graphId: string, nodeId: string) =>
  invoke<string | null>("orbit_design_target", { graphId, nodeId });

export const clipInfo = (clipId: string) => invoke<ClipInfo>("orbit_clip_info", { clipId });

/** O × do anexo: sai do rascunho do nó; o recorte só some se nenhum outro o tem. */
export const dropClip = (graphId: string, nodeId: string, clipId: string) =>
  invoke<string[]>("orbit_clip_drop", { graphId, nodeId, clipId });

/** Aviso C6 com o recorte: texto do dono ou recorte com algo sensível. */
export const composeSensitive = (graphId: string, draft: Draft) =>
  invoke<boolean>("orbit_compose_sensitive", { graphId, draft });
