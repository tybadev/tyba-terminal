// Design Mode do Orbit (B7): tipos e chamadas do core (`orbit/design.rs`).
// Todo o estado (print parado, recorte) mora no core; a tela só mostra o
// que recebe. O PNG que chega aqui já vem com os campos sensíveis cobertos.

import { invoke } from "@tauri-apps/api/core";

import { optionBaseKey } from "./keys";
import type { Label } from "./orbit";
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

/** Navegador → o nó cujo rascunho tem o recorte que saiu dele (o rodapé). */
export type ClipTo = ReadonlyMap<string, { node: string; clip: string }>;

/**
 * O recorte `clip` mudou de destino (o Para levou para `to`): o rodapé do
 * navegador de onde ele veio segue o recorte.
 */
export function followClip(map: ClipTo, clip: string, to: string): ClipTo {
  if (![...map.values()].some((v) => v.clip === clip && v.node !== to)) return map;
  return new Map([...map].map(([b, v]) => [b, v.clip === clip ? { node: to, clip } : v]));
}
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

// ------------------------------------------------------------ a tela (B7)
// O estado do modo é de tela, efêmero (decisão 4: as marcas não ficam). A
// conta pura que a tela desenha mora aqui: ferramentas, marcas, teclas,
// o caminho de saída e o que cada marca aponta.

/** As quatro ferramentas do modo (D2). */
export type DesignTool = "element" | "box" | "arrow" | "text";

/** A tecla de uma letra de cada ferramenta (decisão 8). */
export const TOOL_KEYS: Readonly<Record<string, DesignTool>> = {
  e: "element",
  c: "box",
  s: "arrow",
  t: "text",
};

/** Arrasto menor que isto (px CSS) não vira caixa nem seta. */
export const DRAG_MIN = 4;

export interface DesignSession {
  tool: DesignTool;
  marks: Mark[];
  /** A marca escolhida (número): a da lista acesa, a que o ⌫ apaga. */
  chosen: number | null;
  /** A marca com o balão da nota aberto. */
  editing: number | null;
  /** A barra pergunta antes de sair ("Sair e descartar as N marcas?"). */
  asking: boolean;
  /** As marcas antes de cada mudança, para o ↶. */
  history: Mark[][];
}

/** Entrar no modo: Elemento é a ferramenta inicial (D1). */
export const startSession = (): DesignSession => ({
  tool: "element",
  marks: [],
  chosen: null,
  editing: null,
  asking: false,
  history: [],
});

const remember = (s: DesignSession): Mark[][] => [...s.history, s.marks];

/**
 * Marca nova: ganha o próximo número, fica escolhida e abre o balão da nota.
 * `null`: já são {@link MAX_MARKS} ("até 9 marcas por recorte").
 */
export function addMark(s: DesignSession, shape: Shape): DesignSession | null {
  if (s.marks.length >= MAX_MARKS) return null;
  const n = s.marks.length + 1;
  return {
    ...s,
    marks: [...s.marks, { n, shape, note: "" }],
    chosen: n,
    editing: n,
    asking: false,
    history: remember(s),
  };
}

/** A nota da marca, cortada no teto do core. */
export function setNote(s: DesignSession, n: number, note: string): DesignSession {
  const text = [...note].slice(0, MAX_NOTE_CHARS).join("");
  return { ...s, marks: s.marks.map((m) => (m.n === n ? { ...m, note: text } : m)) };
}

/** Clicar na lista ou 1–9: escolhe a marca e abre o balão dela. */
export function chooseMark(s: DesignSession, n: number): DesignSession {
  if (!s.marks.some((m) => m.n === n)) return s;
  return { ...s, chosen: n, editing: n };
}

/**
 * ⌫ apaga a marca escolhida. As que ficam são renumeradas na ordem em que
 * nasceram: os números seguem 1..N (as teclas 1–9 e a régua do core).
 */
export function removeMark(s: DesignSession, n: number | null = s.chosen): DesignSession {
  if (n === null || !s.marks.some((m) => m.n === n)) return s;
  const marks = s.marks.filter((m) => m.n !== n).map((m, i) => ({ ...m, n: i + 1 }));
  return { ...s, marks, chosen: null, editing: null, history: remember(s) };
}

const shift = (p: Point, dx: number, dy: number): Point => ({ x: p.x + dx, y: p.y + dy });
const shiftRect = (r: Rect, dx: number, dy: number): Rect => ({ ...r, x: r.x + dx, y: r.y + dy });

/** A forma deslocada (arrastar no card move a marca). */
export function moveShape(shape: Shape, dx: number, dy: number): Shape {
  switch (shape.kind) {
    case "element":
      return {
        kind: "element",
        element: { ...shape.element, rect: shiftRect(shape.element.rect, dx, dy) },
      };
    case "box":
      return { kind: "box", rect: shiftRect(shape.rect, dx, dy) };
    case "arrow":
      return { ...shape, from: shift(shape.from, dx, dy), to: shift(shape.to, dx, dy) };
    case "text":
      return { kind: "text", at: shift(shape.at, dx, dy) };
  }
}

/**
 * Move a marca `n` a partir das marcas em `base` (as do começo do arrasto):
 * o ↶ volta ao lugar de antes do arrasto inteiro, não a cada passo.
 */
export function moveMark(
  s: DesignSession,
  base: Mark[],
  n: number,
  dx: number,
  dy: number,
): DesignSession {
  const from = base.find((m) => m.n === n);
  if (!from) return s;
  const history = s.history[s.history.length - 1] === base ? s.history : [...s.history, base];
  return {
    ...s,
    marks: s.marks.map((m) => (m.n === n ? { ...m, shape: moveShape(from.shape, dx, dy) } : m)),
    chosen: n,
    history,
  };
}

/** ↶: as marcas de antes da última mudança. */
export function undoMarks(s: DesignSession): DesignSession {
  if (s.history.length === 0) return s;
  const marks = s.history[s.history.length - 1];
  const keep = (n: number | null) => (n !== null && marks.some((m) => m.n === n) ? n : null);
  return {
    ...s,
    marks,
    chosen: keep(s.chosen),
    editing: keep(s.editing),
    history: s.history.slice(0, -1),
  };
}

/**
 * Sair (Esc ou o botão): sem marcas sai na hora; com marcas a barra pergunta;
 * perguntando, o Esc é "Continuar marcando".
 */
export function exitStep(s: DesignSession): "leave" | "ask" | "stay" {
  if (s.asking) return "stay";
  return s.marks.length === 0 ? "leave" : "ask";
}

// ------------------------------------------------------------ teclas

export type DesignKey =
  | { kind: "tool"; tool: DesignTool }
  | { kind: "choose"; n: number }
  | { kind: "send" }
  | { kind: "exit" }
  | { kind: "closeNote" }
  | { kind: "undo" }
  | { kind: "remove" }
  /** Tecla solta sem uso no modo: fica aqui (não cria nó, não chega ao PTY). */
  | { kind: "swallow" };

type KeyLike = Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey"> & {
  code?: string;
};

/**
 * O atalho como o `comboOf` de `keys.ts` o escreve ("meta+shift+g"), com a
 * mesma régua do ⌥ no mac (a tecla, não o caractere que o ⌥ produz).
 */
function comboLike(e: KeyLike, isMac: boolean): string {
  const key = isMac && e.altKey ? optionBaseKey(e.key, e.code) : e.key;
  const parts: string[] = [];
  if (e.metaKey) parts.push("meta");
  if (e.ctrlKey) parts.push("ctrl");
  if (e.altKey) parts.push("alt");
  if (e.shiftKey) parts.push("shift");
  parts.push(key.toLowerCase());
  return parts.join("+");
}

/**
 * O que passa pelo modo com modificador: as ações do app que valem com o
 * Orbit aberto (`allowedUnderOrbit` — janela nova, fechar o Orbit, que
 * pergunta pelas marcas, e o compositor), menos o próprio atalho do modo, e
 * as do sistema (sair, esconder, minimizar). O resto (⌘D, ⌘V, ⌘A, ⌘K, ⌘⇧Z…)
 * mexeria no canvas embaixo do modo: fica aqui.
 */
export function designPass(
  bindings: { newWindow: string; toggleOrbit: string; richInput: string },
  isMac: boolean,
): string[] {
  const app = [bindings.newWindow, bindings.toggleOrbit, bindings.richInput].filter(Boolean);
  return [...app, ...(isMac ? ["meta+q", "meta+h", "meta+m"] : ["ctrl+q"])];
}

/**
 * A tecla dentro do modo. `typing`: o foco está no balão da nota (lá ↵ e
 * Esc fecham o balão e o resto é texto). ⌘↵ manda de qualquer lugar. Atalho
 * com modificador que não é do modo só passa se estiver em `pass`
 * ({@link designPass}); os outros ficam no modo.
 */
export function designKey(
  e: KeyLike,
  isMac: boolean,
  typing: boolean,
  pass: readonly string[] = [],
): DesignKey | null {
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (e.key === "Enter" && mod && !e.altKey && !e.shiftKey) return { kind: "send" };
  if (typing) {
    if (e.key === "Escape") return { kind: "closeNote" };
    if (e.key === "Enter" && !e.shiftKey && !mod && !e.altKey) return { kind: "closeNote" };
    return null;
  }
  if (e.key === "Escape") return { kind: "exit" };
  if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "z") return { kind: "undo" };
  if (e.metaKey || e.ctrlKey || e.altKey) {
    return pass.includes(comboLike(e, isMac)) ? null : { kind: "swallow" };
  }
  if (e.key === "Backspace" || e.key === "Delete") return { kind: "remove" };
  const tool = e.shiftKey ? undefined : TOOL_KEYS[e.key.toLowerCase()];
  if (tool) return { kind: "tool", tool };
  // Pelo código físico quando houver: no AZERTY a tecla do 1 dá "&".
  const digit = e.code?.startsWith("Digit") ? e.code.slice(5) : e.key;
  if (!e.shiftKey && digit.length === 1 && digit >= "1" && digit <= "9") {
    return { kind: "choose", n: Number(digit) };
  }
  return { kind: "swallow" };
}

// ------------------------------------------------------------ geometria

/** O ponto do ponteiro em px CSS da página, dentro dela. */
export function toPage(
  client: { x: number; y: number },
  box: { left: number; top: number; width: number; height: number },
  page: { w: number; h: number },
): Point {
  const clamp = (v: number, max: number) => Math.min(Math.max(v, 0), max);
  const sx = box.width > 0 ? page.w / box.width : 1;
  const sy = box.height > 0 ? page.h / box.height : 1;
  return {
    x: clamp((client.x - box.left) * sx, page.w),
    y: clamp((client.y - box.top) * sy, page.h),
  };
}

/** O retângulo de um arrasto, com a largura e a altura sempre positivas. */
export function dragRect(a: Point, b: Point): Rect {
  return {
    x: Math.min(a.x, b.x),
    y: Math.min(a.y, b.y),
    w: Math.abs(a.x - b.x),
    h: Math.abs(a.y - b.y),
  };
}

/** O arrasto foi longe o bastante para virar caixa ou seta. */
export const dragged = (a: Point, b: Point) =>
  Math.abs(a.x - b.x) >= DRAG_MIN || Math.abs(a.y - b.y) >= DRAG_MIN;

/** A área que a marca ocupa (a mesma conta de `Shape::bounds` no core). */
export function shapeBounds(shape: Shape): Rect {
  switch (shape.kind) {
    case "element":
      return shape.element.rect;
    case "box":
      return shape.rect;
    case "arrow":
      return dragRect(shape.from, shape.to);
    case "text":
      return { x: shape.at.x, y: shape.at.y, w: 0, h: 0 };
  }
}

/** Onde fica o número da marca (o `Shape::badge` do core). */
export function shapeBadge(shape: Shape): Point {
  switch (shape.kind) {
    case "element":
      return { x: shape.element.rect.x, y: shape.element.rect.y };
    case "box":
      return { x: shape.rect.x, y: shape.rect.y };
    case "arrow":
      return shape.from;
    case "text":
      return shape.at;
  }
}

// ------------------------------------------------------------ textos

/** O rótulo do elemento sobre a marca: "button · Pagar agora". */
export const elementTag = (el: PageElement) => (el.name ? `${el.role} · ${el.name}` : el.role);

const px = (v: number) => Math.round(v);

/** O que a marca aponta, na lista de marcas (D2). */
export function markWhat(shape: Shape): Label {
  switch (shape.kind) {
    case "element":
      return shape.element.name
        ? {
            key: "orbitDesignWhatElement",
            params: { role: shape.element.role, name: shape.element.name },
          }
        : { key: "orbitDesignWhatElementBare", params: { role: shape.element.role } };
    case "box":
      return { key: "orbitDesignWhatBox", params: { w: px(shape.rect.w), h: px(shape.rect.h) } };
    case "arrow":
      if (shape.target?.name)
        return {
          key: "orbitDesignWhatArrow",
          params: { role: shape.target.role, name: shape.target.name },
        };
      if (shape.target)
        return { key: "orbitDesignWhatArrowBare", params: { role: shape.target.role } };
      return { key: "orbitDesignWhatArrowAt", params: { x: px(shape.to.x), y: px(shape.to.y) } };
    case "text":
      return { key: "orbitDesignWhatText", params: { x: px(shape.at.x), y: px(shape.at.y) } };
  }
}

/** "1 cor primária" (as notas do `ClipInfo`): o número e a nota. */
export function splitNote(line: string): { n: string; note: string } {
  const at = line.indexOf(" ");
  return at === -1 ? { n: line, note: "" } : { n: line.slice(0, at), note: line.slice(at + 1) };
}

/** A url sem o esquema, no cabeçalho da lista ("localhost:3000/checkout"). */
export const bareUrl = (url: string) => url.replace(/^https?:\/\//, "");

/** O estado da página que importa para entrar no modo. */
export interface PageNow {
  url: string;
  loading: boolean;
  refused: string | null;
}

/**
 * Por que o Marcar fica apagado (D4), ou `null`: sem o navegador nativo (o
 * iframe do Windows e do Linux até o A7), sem página, endereço recusado ou
 * ainda carregando.
 */
export function designBlock(page: PageNow | null, native: boolean): Label | null {
  if (!native) return { key: "orbitDesignNeedsNative" };
  if (!page || page.url === "") return { key: "orbitDesignBlockedEmpty" };
  if (page.refused) return { key: "orbitDesignBlockedRefused" };
  if (page.loading) return { key: "orbitDesignBlockedLoading" };
  return null;
}

/** ⌘⇧D com o Orbit aberto: o App avisa a tela do grafo (o mesmo caminho do ⌘⇧G). */
export const ORBIT_DESIGN_EVENT = "tyba:orbit-design";

// ------------------------------------------------------------ saída (D2)

/**
 * A saída que desmonta o modo (fechar o Orbit, apagar o nó, trocar de
 * grafo) pergunta antes quando há marcas. A tela do grafo registra quem
 * decide; `proceed` roda depois do "Descartar".
 */
type DesignGuard = (proceed: () => void, nodeId?: string) => boolean;
let designGuard: DesignGuard | null = null;

export function setDesignGuard(guard: DesignGuard | null): void {
  designGuard = guard;
}

/**
 * `true`: a saída ficou esperando a pergunta (não siga agora). `nodeId`: a
 * saída só desmonta o modo se for o nó marcando (apagar nó).
 */
export function guardDesignExit(proceed: () => void, nodeId?: string): boolean {
  return designGuard ? designGuard(proceed, nodeId) : false;
}
