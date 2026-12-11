import {
  createContext,
  useContext,
  useEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowCounterClockwise,
  ArrowUpRight,
  Crop,
  CursorClick,
  Pause,
  PaperPlaneRight,
  PencilLine,
  SelectionPlus,
  TextT,
  Warning,
  type Icon,
} from "@phosphor-icons/react";

import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import { Kbd, Shortcut } from "@/components/ui/kbd";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { formatCombo, SEND_PROMPT_COMBO } from "@/lib/keys";
import type { Label } from "@/lib/orbit";
import { previewTime } from "@/lib/orbitBrowser";
import {
  bareUrl,
  dragged,
  dragRect,
  elementAt,
  elementTag,
  markWhat,
  MAX_MARKS,
  MAX_NOTE_CHARS,
  moveMark,
  setNote,
  shapeBadge,
  shapeBounds,
  toPage,
  type CutOutcome,
  type DesignSession,
  type DesignTool,
  type FrozenView,
  type Mark,
  type PageElement,
  type Point,
  type Rect,
  type Shape,
} from "@/lib/orbitDesign";

/**
 * O Design Mode do Orbit (B7, quadro DesignModeOrbit): o que a tela do grafo
 * oferece aos nós Navegador. Um navegador por vez marca; o recorte e o
 * destino são do core (`orbit_design_*`).
 */
export interface DesignCtx {
  /** O nó Navegador marcando agora, ou `null`. */
  active: string | null;
  start: (nodeId: string) => void;
  stop: (nodeId: string) => void;
  /** "Mandar ao agente": recorta e leva ao compositor; `tooBig` fica no modo. */
  send: (
    nodeId: string,
    printId: string,
    marks: Mark[],
    onlyMarks: boolean,
  ) => Promise<CutOutcome>;
  /** O atalho do modo, como o dono o configurou (⌘⇧D de fábrica). */
  combo: string;
  /** Atalhos com modificador que passam pelo modo (`designPass`). */
  pass: readonly string[];
  /** "recorte no rascunho de X": o agente cujo rascunho tem o recorte deste navegador. */
  sentTo: (nodeId: string) => string | null;
  /** A recusa do core ao achar o destino padrão, para o rodapé. */
  failed: (nodeId: string) => string | null;
  /** Quantas marcas o navegador tem: a saída com marcas pergunta (D2). */
  marks: (nodeId: string, n: number) => void;
  /** Uma saída (fechar o Orbit, apagar o nó, trocar de grafo) espera a pergunta. */
  leaving: boolean;
  /** A resposta: Descartar segue a saída; Continuar marcando a cancela. */
  leave: (discard: boolean) => void;
}

export const DesignContext = createContext<DesignCtx>({
  active: null,
  start: () => {},
  stop: () => {},
  send: () => Promise.reject(new Error("sem tela do grafo")),
  combo: "",
  pass: [],
  sentTo: () => null,
  failed: () => null,
  marks: () => {},
  leaving: false,
  leave: () => {},
});

export const useDesign = () => useContext(DesignContext);

const tr = (t: (k: string, o?: Record<string, unknown>) => string, l: Label) => t(l.key, l.params);

const pct = (v: number, of: number) => `${(v / of) * 100}%`;

// ------------------------------------------------------------ o botão

/** "✎ Marcar" na linha do endereço, ao lado de "Abrir fora" (D1). */
export function MarkButton({ blocked, onClick }: { blocked: Label | null; onClick: () => void }) {
  const { t } = useTranslation();
  const { combo } = useDesign();
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        {/* O span segura o tooltip com o botão apagado (botão desligado não tem ponteiro). */}
        <span className="nodrag inline-flex shrink-0">
          <button
            type="button"
            disabled={blocked !== null}
            aria-label={t("orbitDesignMark")}
            onClick={onClick}
            className="inline-flex h-6 items-center gap-1 rounded-[4px] border border-tyba-border-strong px-2 text-[11px] text-tyba-text hover:bg-tyba-raised disabled:text-tyba-text-ghost disabled:hover:bg-transparent"
          >
            <PencilLine size={12} />
            {t("orbitDesignMark")}
          </button>
        </span>
      </TooltipTrigger>
      <TooltipContent side="bottom" align="end" sideOffset={8} className="flex items-center gap-2">
        {blocked ? (
          tr(t, blocked)
        ) : (
          <>
            {t("orbitDesignMarkHint")}
            {combo && <Shortcut combo={combo} joined />}
          </>
        )}
      </TooltipContent>
    </Tooltip>
  );
}

/** A pílula "marcando" no lugar do estado do navegador. */
export function MarkingChip() {
  const { t } = useTranslation();
  return (
    <span className="inline-flex shrink-0 items-center gap-[5px] rounded-full bg-[color-mix(in_srgb,currentColor_var(--tyba-tint-alpha),transparent)] px-2 py-0.5 text-[10.5px] whitespace-nowrap text-tyba-cyan">
      <i className="size-[7px] shrink-0 rounded-full bg-tyba-cyan" />
      {t("orbitDesignMarking")}
    </span>
  );
}

// ------------------------------------------------------------ a barra

const TOOLS: { tool: DesignTool; icon: Icon; label: string; key: string }[] = [
  { tool: "element", icon: CursorClick, label: "orbitDesignToolElement", key: "E" },
  { tool: "box", icon: SelectionPlus, label: "orbitDesignToolBox", key: "C" },
  { tool: "arrow", icon: ArrowUpRight, label: "orbitDesignToolArrow", key: "S" },
  { tool: "text", icon: TextT, label: "orbitDesignToolText", key: "T" },
];

const BAR_BTN =
  "nodrag inline-flex h-7 shrink-0 items-center gap-[7px] rounded-[6px] px-2.5 text-[12px] whitespace-nowrap";
const PRIMARY_KBD =
  "[&_kbd]:border-black/20! [&_kbd]:bg-black/[.08]! [&_kbd]:text-inherit! [&_kbd]:shadow-none!";

/**
 * A barra do modo (D1): troca a linha do endereço enquanto marca —
 * Elemento, Caixa, Seta, Texto, desfazer, Sair e Mandar. Perguntando antes
 * de sair, a pergunta toma o lugar dela (Sair).
 */
export function DesignBar({
  session,
  sending,
  onTool,
  onUndo,
  onExit,
  onSend,
  onDiscard,
  onStay,
}: {
  session: DesignSession;
  sending: boolean;
  onTool: (tool: DesignTool) => void;
  onUndo: () => void;
  onExit: () => void;
  onSend: () => void;
  onDiscard: () => void;
  onStay: () => void;
}) {
  const { t } = useTranslation();
  const count = session.marks.length;
  const send = formatCombo(SEND_PROMPT_COMBO);
  if (session.asking) {
    return (
      <div className="flex shrink-0 items-center gap-1 pr-2 pb-1 pl-2.5">
        <span className="flex px-1 text-tyba-amber">
          <Warning size={14} />
        </span>
        <span className="px-1 text-[12px] whitespace-nowrap text-tyba-text">
          {t("orbitDesignAsk", { count })}
        </span>
        <span className="flex-1" />
        <button
          type="button"
          onClick={onDiscard}
          className={`${BAR_BTN} text-tyba-red shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-red)_45%,transparent)] hover:bg-tyba-red/[.06]`}
        >
          {t("orbitDesignDiscard")}
        </button>
        <button
          type="button"
          onClick={onStay}
          className={`${BAR_BTN} ${PRIMARY_KBD} bg-[var(--tyba-primary)] font-medium text-tyba-text-inverse`}
        >
          {t("orbitDesignKeep")}
          <Kbd>esc</Kbd>
        </button>
      </div>
    );
  }
  return (
    <div className="flex shrink-0 items-center gap-1 pr-2 pb-1 pl-2.5">
      {TOOLS.map(({ tool, icon: ToolIcon, label, key }) => (
        <button
          key={tool}
          type="button"
          aria-pressed={session.tool === tool}
          title={`${t(label)} · ${key}`}
          onClick={() => onTool(tool)}
          className={`nodrag inline-flex h-7 shrink-0 items-center gap-1.5 rounded-[6px] border px-[9px] text-[12px] whitespace-nowrap ${
            session.tool === tool
              ? "border-tyba-cyan/50 bg-[color-mix(in_srgb,var(--tyba-cyan)_var(--tyba-tint-alpha),transparent)] text-tyba-text"
              : "border-transparent text-tyba-text-muted hover:text-tyba-text"
          }`}
        >
          <ToolIcon size={13} />
          {t(label)}
        </button>
      ))}
      <span className="mx-1 h-5 w-px shrink-0 bg-tyba-border-strong" />
      <button
        type="button"
        disabled={session.history.length === 0}
        aria-label={t("orbitDesignUndo")}
        title={t("orbitDesignUndo")}
        onClick={onUndo}
        className="nodrag flex shrink-0 rounded-[4px] p-1 text-tyba-text-muted hover:bg-tyba-raised hover:text-tyba-text disabled:text-tyba-text-ghost disabled:hover:bg-transparent"
      >
        <ArrowCounterClockwise size={14} />
      </button>
      <span className="flex-1" />
      <button
        type="button"
        onClick={onExit}
        className={`${BAR_BTN} text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)] hover:bg-tyba-text/[.06]`}
      >
        {t("orbitDesignExit")}
        <Kbd>esc</Kbd>
      </button>
      <button
        type="button"
        disabled={count === 0 || sending}
        onClick={onSend}
        className={`${BAR_BTN} ${PRIMARY_KBD} font-medium ${
          count > 0
            ? "bg-[var(--tyba-primary)] text-tyba-text-inverse"
            : "bg-tyba-text/[.12] text-tyba-text-faint"
        }`}
      >
        <PaperPlaneRight size={13} />
        {t("orbitDesignSend")}
        <Kbd>{send}</Kbd>
      </button>
    </div>
  );
}

// ------------------------------------------------------------ a página

/** Um gesto em curso sobre a página. */
type Gesture =
  | { kind: "draw"; tool: DesignTool; from: Point; to: Point }
  | { kind: "move"; n: number; base: Mark[]; from: Point };

/** O número da marca: o círculo ciano, que também é a alça de arrastar. */
function Badge({
  n,
  at,
  page,
  onGrab,
}: {
  n: number;
  at: Point;
  page: { w: number; h: number };
  onGrab?: (e: ReactPointerEvent) => void;
}) {
  return (
    <span
      onPointerDown={onGrab}
      style={{ left: pct(at.x, page.w), top: pct(at.y, page.h) }}
      className="absolute z-[3] -mt-2.5 -ml-2.5 size-5 cursor-move rounded-full bg-tyba-cyan text-center font-mono text-[11px] leading-5 font-bold text-tyba-text-inverse shadow-[0_0_0_2px_#fbfaf7]"
    >
      {n}
    </span>
  );
}

/** O rótulo do elemento, colado em cima da caixa ("button · Pagar agora"). */
function Tag({ el, page, offset }: { el: PageElement; page: { w: number; h: number }; offset: number }) {
  return (
    <span
      style={{ left: pct(el.rect.x, page.w), top: pct(el.rect.y, page.h) }}
      className={`pointer-events-none absolute z-[3] -mt-[19px] rounded-[4px] bg-tyba-cyan px-1.5 font-mono text-[10.5px] leading-4 whitespace-nowrap text-tyba-text-inverse ${
        offset ? "ml-[15px]" : ""
      }`}
    >
      {elementTag(el)}
    </span>
  );
}

/** A caixa da marca (elemento: contorno cheio; caixa livre: tracejado). */
function Frame({
  rect,
  page,
  dashed = false,
  hover = false,
}: {
  rect: Rect;
  page: { w: number; h: number };
  dashed?: boolean;
  hover?: boolean;
}) {
  return (
    <span
      style={{
        left: pct(rect.x, page.w),
        top: pct(rect.y, page.h),
        width: pct(rect.w, page.w),
        height: pct(rect.h, page.h),
      }}
      className={`pointer-events-none absolute z-[2] rounded-[5px] border-tyba-cyan ${
        hover
          ? "border bg-[color-mix(in_srgb,var(--tyba-cyan)_16%,transparent)]"
          : `border-[1.5px] bg-[color-mix(in_srgb,var(--tyba-cyan)_8%,transparent)] ${dashed ? "border-dashed" : ""}`
      }`}
    />
  );
}

/** A ponta da seta: dois traços de 14 px CSS a partir do alvo. */
function arrowHead(from: Point, to: Point): string {
  const a = Math.atan2(to.y - from.y, to.x - from.x);
  const len = 14;
  const p = (da: number) => `${to.x - len * Math.cos(a + da)} ${to.y - len * Math.sin(a + da)}`;
  return `M${p(0.5)} L ${to.x} ${to.y} L ${p(-0.5)}`;
}

/**
 * A página parada (D1–D4): o print do core (já coberto) e, por cima, as
 * marcas em px CSS da página — a camada escala com o card, então o zoom do
 * canvas não muda nada. Cada ferramenta vira um gesto; o número da marca é
 * a alça de arrastar.
 */
export function FrozenPage({
  graphId,
  nodeId,
  frozen,
  session,
  setSession,
  add,
  onError,
  bubble,
}: {
  graphId: string;
  nodeId: string;
  frozen: FrozenView;
  session: DesignSession;
  setSession: (f: (s: DesignSession) => DesignSession) => void;
  add: (shape: Shape) => void;
  onError: (e: string) => void;
  bubble: React.RefObject<HTMLTextAreaElement>;
}) {
  const { t } = useTranslation();
  const page = { w: frozen.cssWidth, h: frozen.cssHeight };
  const layer = useRef<HTMLDivElement>(null);
  const [gesture, setGesture] = useState<Gesture | null>(null);
  const [hover, setHover] = useState<PageElement | null>(null);

  const at = (e: { clientX: number; clientY: number }): Point => {
    const r = layer.current!.getBoundingClientRect();
    return toPage({ x: e.clientX, y: e.clientY }, r, page);
  };

  // Elemento: passar o mouse acende o elemento sob o ponteiro (uma pergunta
  // ao core por vez; a última posição espera a resposta da anterior).
  // `seq`: só a resposta da última pergunta vale; `inside`: o ponteiro saiu
  // da página, a resposta que chega depois não acende nada.
  const asking = useRef(false);
  const queued = useRef<Point | null>(null);
  const seq = useRef(0);
  const inside = useRef(false);
  const ask = (p: Point) => {
    if (asking.current) {
      queued.current = p;
      return;
    }
    asking.current = true;
    const mine = ++seq.current;
    const fresh = () => mine === seq.current && inside.current;
    void elementAt(graphId, nodeId, p.x, p.y)
      .then((el) => fresh() && setHover(el))
      .catch(() => fresh() && setHover(null))
      .finally(() => {
        asking.current = false;
        const next = queued.current;
        queued.current = null;
        if (next) ask(next);
      });
  };
  useEffect(() => {
    if (session.tool !== "element") setHover(null);
  }, [session.tool]);

  // O ponteiro pode já ter saído (ou não ser um ponteiro ativo): sem captura,
  // o gesto segue pelos eventos da camada.
  const capture = (el: HTMLDivElement | null, id: number) => {
    try {
      el?.setPointerCapture(id);
    } catch {
      /* sem captura */
    }
  };
  const onDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    // Clicar na página fecha o balão (a nota fica).
    if (session.editing !== null) setSession((s) => ({ ...s, editing: null }));
    capture(layer.current, e.pointerId);
    const p = at(e);
    setGesture({ kind: "draw", tool: session.tool, from: p, to: p });
  };
  const grab = (n: number) => (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    capture(layer.current, e.pointerId);
    setGesture({ kind: "move", n, base: session.marks, from: at(e) });
  };
  const onMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    inside.current = true;
    const p = at(e);
    if (!gesture) {
      if (session.tool === "element") ask(p);
      return;
    }
    if (gesture.kind === "draw") {
      setGesture({ ...gesture, to: p });
      return;
    }
    const { base, n, from } = gesture;
    setSession((s) => moveMark(s, base, n, p.x - from.x, p.y - from.y));
  };
  const onUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    const g = gesture;
    setGesture(null);
    if (layer.current?.hasPointerCapture(e.pointerId)) layer.current.releasePointerCapture(e.pointerId);
    if (!g) return;
    const p = at(e);
    if (g.kind === "move") {
      // Clique sem arrastar no número: escolhe a marca e abre o balão.
      if (!dragged(g.from, p)) setSession((s) => ({ ...s, chosen: g.n, editing: g.n }));
      return;
    }
    switch (g.tool) {
      case "element":
        void elementAt(graphId, nodeId, g.from.x, g.from.y)
          .then((element) => add({ kind: "element", element }))
          .catch((err) => onError(String(err)));
        return;
      case "box":
        if (dragged(g.from, p)) add({ kind: "box", rect: dragRect(g.from, p) });
        return;
      case "arrow":
        if (!dragged(g.from, p)) return;
        // A ponta diz qual elemento está lá; sem resposta, a seta fica no ponto.
        void elementAt(graphId, nodeId, p.x, p.y)
          .catch(() => null)
          .then((target) => add({ kind: "arrow", from: g.from, to: p, target }));
        return;
      case "text":
        add({ kind: "text", at: g.from });
        return;
    }
  };

  const editing = session.marks.find((m) => m.n === session.editing) ?? null;
  const drawing = gesture?.kind === "draw" && dragged(gesture.from, gesture.to) ? gesture : null;
  // As setas (as marcas e a que está sendo puxada) num SVG só, na escala da página.
  const lines = session.marks.flatMap((m) => (m.shape.kind === "arrow" ? [m.shape] : []));
  if (drawing?.tool === "arrow") lines.push({ kind: "arrow", from: drawing.from, to: drawing.to });

  return (
    <>
      <div
        ref={layer}
        onPointerDown={onDown}
        onPointerMove={onMove}
        onPointerUp={onUp}
        onPointerLeave={() => {
          inside.current = false;
          queued.current = null;
          seq.current += 1;
          if (!gesture) setHover(null);
        }}
        style={{ aspectRatio: `${page.w} / ${page.h}` }}
        className="nodrag nopan nowheel absolute top-0 left-0 w-full cursor-crosshair select-none"
      >
        <img
          src={`data:image/png;base64,${frozen.pngB64}`}
          alt=""
          draggable={false}
          className="pointer-events-none absolute inset-0 h-full w-full"
        />
        {hover && !gesture && session.tool === "element" && (
          <>
            <Frame rect={hover.rect} page={page} hover />
            <Tag el={hover} page={page} offset={0} />
          </>
        )}
        <svg
          viewBox={`0 0 ${page.w} ${page.h}`}
          preserveAspectRatio="none"
          className="pointer-events-none absolute inset-0 z-[2] h-full w-full overflow-visible"
        >
          {lines.map((l, i) => (
            <g
              key={i}
              className="fill-none stroke-tyba-cyan"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path
                d={`M${l.from.x} ${l.from.y} L ${l.to.x} ${l.to.y}`}
                strokeWidth={2.5}
                vectorEffect="non-scaling-stroke"
              />
              <path
                d={arrowHead(l.from, l.to)}
                strokeWidth={2.5}
                vectorEffect="non-scaling-stroke"
              />
            </g>
          ))}
        </svg>
        {drawing?.tool === "box" && <Frame rect={dragRect(drawing.from, drawing.to)} page={page} dashed />}
        {session.marks.map((m) => (
          <MarkShape key={m.n} mark={m} page={page} onGrab={grab(m.n)} />
        ))}
        {editing && (
          <NoteBubble
            mark={editing}
            page={page}
            inputRef={bubble}
            onNote={(note) => setSession((s) => setNote(s, editing.n, note))}
            onPointerDown={(e) => e.stopPropagation()}
          />
        )}
      </div>
      <span className="pointer-events-none absolute right-1.5 bottom-1.5 z-[3] inline-flex items-center gap-[5px] rounded-full bg-tyba-surface/[.92] px-2 py-[1px] text-[10.5px] text-tyba-text-muted [box-shadow:var(--tyba-lens)]">
        <Pause size={10} />
        {t("orbitDesignFrozen", { time: previewTime(frozen.at) })}
      </span>
    </>
  );
}

/** Uma marca desenhada: a caixa (elemento ou livre), o número e o rótulo. */
function MarkShape({
  mark,
  page,
  onGrab,
}: {
  mark: Mark;
  page: { w: number; h: number };
  onGrab: (e: ReactPointerEvent) => void;
}) {
  const s = mark.shape;
  return (
    <>
      {s.kind === "element" && (
        <>
          <Frame rect={s.element.rect} page={page} />
          <Tag el={s.element} page={page} offset={1} />
        </>
      )}
      {s.kind === "box" && <Frame rect={s.rect} page={page} dashed />}
      <Badge n={mark.n} at={shapeBadge(s)} page={page} onGrab={onGrab} />
    </>
  );
}

/**
 * O balão da nota (D2): abre com a marca nova já com o cursor; ↵ fecha.
 * Fica embaixo da marca, ou em cima quando ela está no pé da página.
 */
function NoteBubble({
  mark,
  page,
  inputRef,
  onNote,
  onPointerDown,
}: {
  mark: Mark;
  page: { w: number; h: number };
  inputRef: React.RefObject<HTMLTextAreaElement>;
  onNote: (note: string) => void;
  onPointerDown: (e: ReactPointerEvent) => void;
}) {
  const { t } = useTranslation();
  const b = shapeBounds(mark.shape);
  const anchor = shapeBadge(mark.shape);
  const below = b.y + b.h < page.h * 0.7;
  const left = Math.min(anchor.x / page.w, 0.6) * 100;
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  }, [mark.n, inputRef]);
  return (
    <div
      onPointerDown={onPointerDown}
      style={{
        left: `${left}%`,
        ...(below
          ? { top: `calc(${pct(b.y + b.h, page.h)} + 10px)` }
          : { bottom: `calc(${pct(page.h - b.y, page.h)} + 10px)` }),
      }}
      className="absolute z-[4] w-[262px] cursor-auto rounded-[8px] border border-tyba-border-strong bg-tyba-overlay px-[9px] py-[7px] text-[11.5px] leading-[17px] text-tyba-text shadow-[var(--tyba-shadow-lg)]"
    >
      <div className="mb-[3px] flex items-center gap-1.5 text-[10.5px] text-tyba-text-faint">
        <span className="size-4 shrink-0 rounded-full bg-tyba-cyan text-center font-mono text-[10px] leading-4 font-bold text-tyba-text-inverse">
          {mark.n}
        </span>
        <span className="min-w-0 truncate">{tr(t, markWhat(mark.shape))}</span>
      </div>
      <textarea
        ref={inputRef}
        value={mark.note}
        rows={2}
        maxLength={MAX_NOTE_CHARS * 2}
        // Campo técnico nasce sem correção (regra 29, como o compositor).
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        placeholder={t("orbitDesignNotePlaceholder")}
        onChange={(e) => onNote(e.target.value)}
        className="nodrag nokey block w-full resize-none bg-transparent font-mono text-[11.5px] leading-[17px] text-tyba-text outline-none placeholder:text-tyba-text-faint"
      />
    </div>
  );
}

// ------------------------------------------------------------ a lista

/**
 * A lista de marcas (D2): placa ao lado do nó enquanto marca. Cada linha diz
 * o que a marca aponta e a nota; clicar escolhe.
 */
export function MarkList({
  url,
  session,
  onChoose,
}: {
  url: string;
  session: DesignSession;
  onChoose: (n: number) => void;
}) {
  const { t } = useTranslation();
  return (
    <div
      className={`nodrag nopan nowheel absolute top-0 left-[calc(100%+20px)] z-[4] flex w-[420px] flex-col px-1.5 pt-1.5 pb-2 font-mono text-tyba-text ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
    >
      <div className="flex h-[34px] items-center gap-2 px-2 text-[12.5px]">
        <PencilLine size={14} />
        <b className="font-medium">{t("orbitDesignMarks")}</b>
        <span className="min-w-0 truncate text-tyba-text-faint">· {bareUrl(url)}</span>
        <span className="flex-1" />
        <span className="shrink-0 text-tyba-text-faint">
          {t("orbitDesignOf", { count: session.marks.length, max: MAX_MARKS })}
        </span>
      </div>
      {session.marks.map((m) => {
        const on = m.n === session.chosen;
        return (
          <button
            key={m.n}
            type="button"
            onClick={() => onChoose(m.n)}
            className={`grid grid-cols-[22px_1fr] gap-x-2 gap-y-[3px] rounded-[7px] border p-2 text-left text-[11.5px] leading-4 ${
              on
                ? "border-tyba-cyan/40 bg-[color-mix(in_srgb,var(--tyba-cyan)_5%,transparent)]"
                : "border-transparent hover:bg-tyba-text/[.03]"
            }`}
          >
            <span className="row-span-2 size-5 rounded-full bg-tyba-cyan text-center text-[11px] leading-5 font-bold text-tyba-text-inverse">
              {m.n}
            </span>
            <span className="truncate text-[11px] text-tyba-text-muted">{tr(t, markWhat(m.shape))}</span>
            <span className={`truncate ${m.note ? "text-tyba-text" : "text-tyba-text-faint"}`}>
              {m.note || t("orbitDesignNotePlaceholder")}
            </span>
          </button>
        );
      })}
      <div className="mt-1 flex gap-3 px-2 pt-2 text-[10.5px] text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
        <span className="inline-flex items-center gap-[5px]">
          <Kbd>⌫</Kbd>
          {t("orbitDesignListRemove")}
        </span>
        <span>{t("orbitDesignListMove")}</span>
        <span className="inline-flex items-center gap-[5px]">
          <Kbd>1</Kbd>–<Kbd>9</Kbd>
          {t("orbitDesignListChoose")}
        </span>
      </div>
    </div>
  );
}

// ------------------------------------------------------------ grande demais

/**
 * D4, grande demais: o aviso em cima da página, com "Só a área das marcas".
 * Já cortado e ainda grande, só a mensagem.
 */
export function TooBigNotice({ still, onOnlyMarks }: { still: boolean; onOnlyMarks: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="absolute inset-x-3 top-[52px] z-[5] grid grid-cols-[auto_1fr_auto] items-center gap-2.5 rounded-[8px] border border-[var(--tyba-border-field)] bg-tyba-overlay px-2.5 py-[9px] text-[11.5px] leading-[17px] text-tyba-text-muted shadow-[var(--tyba-shadow-lg)]">
      <span className="flex size-[22px] items-center justify-center rounded-[6px] bg-[color-mix(in_srgb,currentColor_var(--tyba-tint-alpha),transparent)] text-tyba-amber">
        <Warning size={13} />
      </span>
      {still ? (
        <span>{t("orbitDesignTooBigStill")}</span>
      ) : (
        <span>
          <b className="font-medium text-tyba-text">{t("orbitDesignTooBig")}</b>{" "}
          {t("orbitDesignTooBigBody")}
        </span>
      )}
      {still ? (
        <span />
      ) : (
        <button
          type="button"
          onClick={onOnlyMarks}
          className="nodrag inline-flex h-[30px] items-center gap-[7px] rounded-[6px] px-3 text-[12px] whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)] hover:bg-tyba-text/[.06]"
        >
          <Crop size={12} />
          {t("orbitDesignOnlyMarks")}
        </button>
      )}
    </div>
  );
}
