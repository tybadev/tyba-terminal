import { describe, expect, test } from "bun:test";

import {
  addMark,
  bareUrl,
  chooseMark,
  designBlock,
  designKey,
  designPass,
  guardDesignExit,
  setDesignGuard,
  dragged,
  dragRect,
  elementTag,
  exitStep,
  followClip,
  markWhat,
  MAX_MARKS,
  MAX_NOTE_CHARS,
  moveMark,
  removeMark,
  setNote,
  shapeBadge,
  shapeBounds,
  splitNote,
  startSession,
  toPage,
  undoMarks,
  type DesignSession,
  type PageElement,
  type Shape,
} from "./orbitDesign";

// Fixtures sintéticas (quadro DesignModeOrbit): o site inventado "pomar".
const pay: PageElement = {
  role: "button",
  name: "Pagar agora",
  rect: { x: 19, y: 291, w: 210, h: 50 },
  selector: "main > form > button.pay",
};
const total: PageElement = {
  role: "div",
  name: "Total R$ 101,90",
  rect: { x: 410, y: 280, w: 242, h: 30 },
  selector: "aside.card > div.total",
};
const element: Shape = { kind: "element", element: pay };
const box: Shape = { kind: "box", rect: { x: 410, y: 164, w: 242, h: 122 } };
const arrow: Shape = { kind: "arrow", from: { x: 322, y: 356 }, to: { x: 408, y: 302 }, target: total };
const text: Shape = { kind: "text", at: { x: 40, y: 60 } };

const withMarks = (...shapes: Shape[]): DesignSession =>
  shapes.reduce<DesignSession>((s, shape) => addMark(s, shape)!, startSession());

describe("sessão do modo", () => {
  test("entra com Elemento, sem marcas e sem perguntar", () => {
    const s = startSession();
    expect(s.tool).toBe("element");
    expect(s.marks).toEqual([]);
    expect(s.asking).toBe(false);
  });

  test("cada marca ganha o próximo número, fica escolhida e abre o balão", () => {
    const s = withMarks(element, box, arrow);
    expect(s.marks.map((m) => m.n)).toEqual([1, 2, 3]);
    expect(s.chosen).toBe(3);
    expect(s.editing).toBe(3);
    expect(s.marks[2].note).toBe("");
  });

  test("a décima marca é recusada", () => {
    const nine = withMarks(...Array.from({ length: MAX_MARKS }, () => text));
    expect(nine.marks).toHaveLength(9);
    expect(addMark(nine, box)).toBeNull();
  });

  test("a nota corta no teto do core, contando caracteres", () => {
    const s = setNote(withMarks(element), 1, "é".repeat(MAX_NOTE_CHARS + 20));
    expect([...s.marks[0].note]).toHaveLength(MAX_NOTE_CHARS);
  });

  test("escolher só vale para marca que existe", () => {
    const s = withMarks(element, box);
    expect(chooseMark(s, 1).chosen).toBe(1);
    expect(chooseMark(s, 1).editing).toBe(1);
    expect(chooseMark(s, 7)).toBe(s);
  });

  test("⌫ apaga a escolhida e renumera as outras em ordem", () => {
    const s = setNote(withMarks(element, box, arrow), 3, "Total em negrito");
    const out = removeMark(chooseMark(s, 2));
    expect(out.marks.map((m) => [m.n, m.shape.kind])).toEqual([
      [1, "element"],
      [2, "arrow"],
    ]);
    expect(out.marks[1].note).toBe("Total em negrito");
    expect(out.chosen).toBeNull();
  });

  test("⌫ sem marca escolhida não faz nada", () => {
    const s = { ...withMarks(element), chosen: null };
    expect(removeMark(s)).toBe(s);
  });

  test("↶ desfaz a última mudança, uma por vez", () => {
    const s = removeMark(chooseMark(withMarks(element, box), 1));
    expect(s.marks).toHaveLength(1);
    const back = undoMarks(s);
    expect(back.marks.map((m) => m.shape.kind)).toEqual(["element", "box"]);
    expect(undoMarks(back).marks).toHaveLength(1);
    expect(undoMarks(startSession())).toEqual(startSession());
  });

  test("arrastar move a marca e o ↶ volta ao lugar de antes do arrasto inteiro", () => {
    const s = withMarks(box);
    const base = s.marks;
    const step1 = moveMark(s, base, 1, 5, 5);
    const step2 = moveMark(step1, base, 1, 20, -10);
    expect(step2.marks[0].shape).toEqual({ kind: "box", rect: { x: 430, y: 154, w: 242, h: 122 } });
    // Um passo de histórico só pelo arrasto.
    expect(step2.history).toHaveLength(s.history.length + 1);
    expect(undoMarks(step2).marks[0].shape).toEqual(box);
  });

  test("sair: sem marcas sai, com marcas pergunta, perguntando fica", () => {
    expect(exitStep(startSession())).toBe("leave");
    const s = withMarks(element);
    expect(exitStep(s)).toBe("ask");
    expect(exitStep({ ...s, asking: true })).toBe("stay");
  });
});

describe("teclas do modo", () => {
  const key = (k: string, o: Partial<KeyboardEvent> & { code?: string } = {}) => ({
    key: k,
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    ...o,
  });

  test("E C S T trocam a ferramenta, com ou sem caps", () => {
    expect(designKey(key("e"), true, false)).toEqual({ kind: "tool", tool: "element" });
    expect(designKey(key("C"), true, false)).toEqual({ kind: "tool", tool: "box" });
    expect(designKey(key("s"), true, false)).toEqual({ kind: "tool", tool: "arrow" });
    expect(designKey(key("t"), true, false)).toEqual({ kind: "tool", tool: "text" });
  });

  test("1–9 escolhem pelo código físico (AZERTY)", () => {
    expect(designKey(key("3"), true, false)).toEqual({ kind: "choose", n: 3 });
    expect(designKey(key("&", { code: "Digit1" }), true, false)).toEqual({ kind: "choose", n: 1 });
    expect(designKey(key("0"), true, false)).toEqual({ kind: "swallow" });
  });

  test("Esc sai; ⌫ apaga; ⌘Z desfaz; ⌘↵ manda", () => {
    expect(designKey(key("Escape"), true, false)).toEqual({ kind: "exit" });
    expect(designKey(key("Backspace"), true, false)).toEqual({ kind: "remove" });
    expect(designKey(key("z", { metaKey: true }), true, false)).toEqual({ kind: "undo" });
    expect(designKey(key("z", { ctrlKey: true }), false, false)).toEqual({ kind: "undo" });
    expect(designKey(key("Enter", { metaKey: true }), true, false)).toEqual({ kind: "send" });
    expect(designKey(key("Enter", { ctrlKey: true }), false, false)).toEqual({ kind: "send" });
  });

  test("letra solta sem uso fica no modo: não cria nó nem chega ao terminal", () => {
    // A e B são ferramentas do canvas; no modo, nada.
    expect(designKey(key("a"), true, false)).toEqual({ kind: "swallow" });
    expect(designKey(key("b"), true, false)).toEqual({ kind: "swallow" });
    expect(designKey(key("Enter"), true, false)).toEqual({ kind: "swallow" });
  });

  test("atalho com modificador só passa se estiver na lista; o resto fica no modo", () => {
    const pass = designPass({ newWindow: "meta+shift+n", toggleOrbit: "meta+o", richInput: "meta+shift+g" }, true);
    expect(designKey(key("g", { metaKey: true, shiftKey: true }), true, false, pass)).toBeNull();
    expect(designKey(key("q", { metaKey: true }), true, false, pass)).toBeNull();
    expect(designKey(key("o", { metaKey: true }), true, false, pass)).toBeNull();
    // O que mexeria no canvas não chega lá.
    for (const k of ["d", "v", "g", "a", "k", "e", "w"]) {
      expect(designKey(key(k, { metaKey: true }), true, false, pass)).toEqual({ kind: "swallow" });
    }
    expect(designKey(key("z", { metaKey: true, shiftKey: true }), true, false, pass)).toEqual({
      kind: "swallow",
    });
    expect(designKey(key("1", { altKey: true }), true, false, pass)).toEqual({ kind: "swallow" });
    // Sem lista, nada com modificador passa.
    expect(designKey(key("g", { metaKey: true, shiftKey: true }), true, false)).toEqual({ kind: "swallow" });
  });

  test("atalho do dono com ⌥ no mac passa pela tecla, não pelo caractere (∂ = ⌥D)", () => {
    const pass = designPass({ newWindow: "", toggleOrbit: "", richInput: "meta+alt+d" }, true);
    expect(designKey(key("∂", { metaKey: true, altKey: true, code: "KeyD" }), true, false, pass)).toBeNull();
  });

  test("a lista do que passa: o que vale com o Orbit aberto (menos o próprio modo) e o sistema", () => {
    const b = { newWindow: "meta+shift+n", toggleOrbit: "meta+o", richInput: "meta+shift+g" };
    expect(designPass(b, true)).toEqual(["meta+shift+n", "meta+o", "meta+shift+g", "meta+q", "meta+h", "meta+m"]);
    expect(designPass({ ...b, toggleOrbit: "" }, false)).toEqual(["meta+shift+n", "meta+shift+g", "ctrl+q"]);
  });

  test("no balão: ↵ e Esc fecham, ⌘↵ manda, letras são texto", () => {
    expect(designKey(key("Enter"), true, true)).toEqual({ kind: "closeNote" });
    expect(designKey(key("Escape"), true, true)).toEqual({ kind: "closeNote" });
    expect(designKey(key("Enter", { metaKey: true }), true, true)).toEqual({ kind: "send" });
    expect(designKey(key("e"), true, true)).toBeNull();
    expect(designKey(key("3"), true, true)).toBeNull();
    expect(designKey(key("Backspace"), true, true)).toBeNull();
    expect(designKey(key("Enter", { shiftKey: true }), true, true)).toBeNull();
  });
});

describe("geometria", () => {
  test("o ponteiro vira px CSS da página com o zoom do canvas", () => {
    // O card à vista com metade do tamanho da página (zoom 0.5).
    const box = { left: 100, top: 50, width: 343, height: 207 };
    const page = { w: 686, h: 414 };
    expect(toPage({ x: 100 + 50, y: 50 + 25 }, box, page)).toEqual({ x: 100, y: 50 });
    // Fora do card fica na borda.
    expect(toPage({ x: 0, y: 9999 }, box, page)).toEqual({ x: 0, y: 414 });
  });

  test("arrasto vira retângulo positivo e só conta acima do mínimo", () => {
    expect(dragRect({ x: 50, y: 40 }, { x: 10, y: 60 })).toEqual({ x: 10, y: 40, w: 40, h: 20 });
    expect(dragged({ x: 0, y: 0 }, { x: 2, y: 3 })).toBe(false);
    expect(dragged({ x: 0, y: 0 }, { x: 0, y: 6 })).toBe(true);
  });

  test("o número fica no canto do elemento e da caixa, na partida da seta e no ponto do texto", () => {
    expect(shapeBadge(element)).toEqual({ x: 19, y: 291 });
    expect(shapeBadge(box)).toEqual({ x: 410, y: 164 });
    expect(shapeBadge(arrow)).toEqual({ x: 322, y: 356 });
    expect(shapeBadge(text)).toEqual({ x: 40, y: 60 });
  });

  test("a área da marca: a seta vira o retângulo entre as pontas", () => {
    expect(shapeBounds(arrow)).toEqual({ x: 322, y: 302, w: 86, h: 54 });
    expect(shapeBounds(text)).toEqual({ x: 40, y: 60, w: 0, h: 0 });
  });
});

describe("textos das marcas", () => {
  test("o que cada marca aponta, como na lista do quadro", () => {
    expect(markWhat(element)).toEqual({
      key: "orbitDesignWhatElement",
      params: { role: "button", name: "Pagar agora" },
    });
    expect(markWhat(box)).toEqual({ key: "orbitDesignWhatBox", params: { w: 242, h: 122 } });
    expect(markWhat(arrow)).toEqual({
      key: "orbitDesignWhatArrow",
      params: { role: "div", name: "Total R$ 101,90" },
    });
    expect(markWhat({ ...arrow, target: null })).toEqual({
      key: "orbitDesignWhatArrowAt",
      params: { x: 408, y: 302 },
    });
    expect(markWhat(text)).toEqual({ key: "orbitDesignWhatText", params: { x: 40, y: 60 } });
    expect(markWhat({ kind: "element", element: { ...pay, name: "" } }).key).toBe(
      "orbitDesignWhatElementBare",
    );
  });

  test("rótulo do elemento, nota do recorte e url sem esquema", () => {
    expect(elementTag(pay)).toBe("button · Pagar agora");
    expect(elementTag({ ...pay, name: "" })).toBe("button");
    expect(splitNote("1 cor primária e 48 px")).toEqual({ n: "1", note: "cor primária e 48 px" });
    expect(splitNote("2")).toEqual({ n: "2", note: "" });
    expect(bareUrl("http://localhost:3000/checkout")).toBe("localhost:3000/checkout");
  });
});

describe("quando o Marcar fica apagado (D4)", () => {
  const page = { url: "http://localhost:3000/checkout", loading: false, refused: null };

  test("sem o navegador nativo, sem página, recusado e carregando", () => {
    expect(designBlock(page, false)?.key).toBe("orbitDesignNeedsNative");
    expect(designBlock(null, true)?.key).toBe("orbitDesignBlockedEmpty");
    expect(designBlock({ ...page, url: "" }, true)?.key).toBe("orbitDesignBlockedEmpty");
    expect(designBlock({ ...page, refused: "notLocal" }, true)?.key).toBe(
      "orbitDesignBlockedRefused",
    );
    expect(designBlock({ ...page, loading: true }, true)?.key).toBe("orbitDesignBlockedLoading");
  });

  test("página local carregada: dá para marcar", () => {
    expect(designBlock(page, true)).toBeNull();
  });
});

describe("saída com marcas (D2)", () => {
  test("sem tela do grafo, a saída segue", () => {
    setDesignGuard(null);
    expect(guardDesignExit(() => {})).toBe(false);
  });

  test("a tela segura a saída e guarda o que fazer depois", () => {
    let held: (() => void) | null = null;
    setDesignGuard((proceed) => {
      held = proceed;
      return true;
    });
    let left = false;
    expect(guardDesignExit(() => (left = true))).toBe(true);
    expect(left).toBe(false);
    (held as unknown as () => void)();
    expect(left).toBe(true);
    setDesignGuard(null);
  });
});

describe("followClip", () => {
  test("o rodapé do navegador segue o recorte que o Para levou", () => {
    const m = new Map([
      ["web", { node: "a", clip: "c1" }],
      ["web2", { node: "a", clip: "c2" }],
    ]);
    const next = followClip(m, "c1", "b");
    expect(next.get("web")).toEqual({ node: "b", clip: "c1" });
    expect(next.get("web2")).toEqual({ node: "a", clip: "c2" });
    expect(followClip(next, "c1", "b")).toBe(next);
    expect(followClip(m, "outro", "b")).toBe(m);
  });
});
