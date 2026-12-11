import { describe, expect, test } from "bun:test";

import type { NoteEvent, NoteState } from "./orbit";
import {
  adoptChanged,
  applyNoteEvent,
  changedLines,
  clearFlash,
  markCopied,
  noteDiff,
  notePath,
  notePill,
  noteReadOnly,
  reconcileNote,
  restoreBases,
  revealLabelKey,
  takeBases,
  unsavedOnReadOnly,
  viewsFromStates,
  type NoteView,
} from "./orbitNoteFile";

// Fixtures sintéticas: nomes e textos de exemplo.
const PATH = ".tyba/notas/plano.md";
const changed = (o: Partial<Extract<NoteEvent, { type: "changed" }>> = {}) =>
  ({
    type: "changed",
    graphId: "g",
    nodeId: "n",
    title: "plano",
    markdown: "## Plano\n- [x] a\n- [ ] b",
    path: PATH,
    hash: "h2",
    ...o,
  }) as Extract<NoteEvent, { type: "changed" }>;

describe("estados do core", () => {
  test("o estado vira a vista, e o caminho que o erro não traz fica", () => {
    const states: NoteState[] = [
      { nodeId: "a", hash: "ha", status: "disk", path: PATH },
      { nodeId: "b", hash: "hb", status: "local" },
      { nodeId: "c", hash: "hc", status: "error", message: "sem permissão" },
      { nodeId: "d", hash: "hd", status: "conflict", path: PATH, disk: "x", mine: "y" },
    ];
    const prev = new Map<string, NoteView>([["c", { status: "disk", path: "c.md" }]]);
    const views = viewsFromStates(states, prev);
    expect(views.get("a")).toEqual({ status: "disk", path: PATH });
    expect(views.get("b")).toEqual({ status: "local" });
    expect(views.get("c")).toEqual({ status: "error", path: "c.md", message: "sem permissão" });
    expect(views.get("d")).toEqual({ status: "conflict", path: PATH, disk: "x", mine: "y" });
  });

  test("reler o estado não apaga o sinal de N2 ainda à vista", () => {
    const prev = new Map<string, NoteView>([
      ["a", { status: "disk", path: PATH, flash: { at: 5, lines: [1] } }],
    ]);
    const views = viewsFromStates([{ nodeId: "a", hash: "h", status: "disk", path: PATH }], prev);
    expect(views.get("a")).toEqual({ status: "disk", path: PATH, flash: { at: 5, lines: [1] } });
  });
});

describe("eventos", () => {
  test("N2: mudou fora e foi adotada, com as linhas que mudaram", () => {
    const views = applyNoteEvent(new Map(), changed(), { before: "## Plano\n- [ ] a\n- [ ] b", at: 7 });
    expect(views.get("n")).toEqual({ status: "disk", path: PATH, flash: { at: 7, lines: [1] } });
    expect(clearFlash(views, "n", 7).get("n")).toEqual({ status: "disk", path: PATH });
    // Um sinal mais novo não é apagado pelo timer do velho.
    expect(clearFlash(views, "n", 3)).toBe(views);
  });

  test("mudou fora com o dono digitando: sem sinal, o conflito vem do core", () => {
    const views = applyNoteEvent(new Map(), changed({ path: "notas/plano-q3.md" }), {
      before: null,
      at: 7,
    });
    expect(views.get("n")).toEqual({ status: "disk", path: "notas/plano-q3.md" });
  });

  test("N3, N4, sensível e erro", () => {
    const start = new Map<string, NoteView>([["n", { status: "disk", path: PATH }]]);
    const opts = { before: null, at: 0 };
    const c = applyNoteEvent(start, { type: "conflict", graphId: "g", nodeId: "n", disk: "d", mine: "m" }, opts);
    expect(c.get("n")).toEqual({ status: "conflict", path: PATH, disk: "d", mine: "m" });
    const m = applyNoteEvent(start, { type: "missing", graphId: "g", nodeId: "n", path: PATH, mine: null }, opts);
    expect(m.get("n")).toEqual({ status: "missing", path: PATH, mine: null });
    const s = applyNoteEvent(start, { type: "sensitive", graphId: "g", nodeId: "n", path: PATH }, opts);
    expect(s.get("n")).toEqual({ status: "sensitive", path: PATH });
    const e = applyNoteEvent(start, { type: "error", graphId: "g", nodeId: "n", message: "link para fora" }, opts);
    expect(e.get("n")).toEqual({ status: "error", path: PATH, message: "link para fora" });
  });
});

describe("o que o nó mostra", () => {
  test("pílula, só leitura e caminho", () => {
    expect(notePill({ status: "conflict", path: PATH, disk: "", mine: "" })).toBe("outside");
    expect(notePill({ status: "missing", path: PATH, mine: null })).toBe("gone");
    expect(notePill({ status: "local" })).toBe("local");
    // Grafo com pasta, importado ou ainda sem `.md`: não é o N5.
    expect(notePill({ status: "unconsented" })).toBeNull();
    expect(notePill({ status: "unlinked" })).toBeNull();
    expect(notePath({ status: "unlinked" })).toBeNull();
    expect(notePill({ status: "disk", path: PATH })).toBeNull();
    expect(notePill(undefined)).toBeNull();
    expect(noteReadOnly({ status: "missing", path: PATH, mine: null })).toBe(true);
    expect(noteReadOnly({ status: "sensitive", path: PATH })).toBe(true);
    expect(noteReadOnly({ status: "conflict", path: PATH, disk: "", mine: "" })).toBe(false);
    expect(noteReadOnly({ status: "error", path: null, message: "x" })).toBe(false);
    expect(notePath({ status: "local" })).toBeNull();
    expect(notePath({ status: "missing", path: PATH, mine: null })).toBe(PATH);
  });

  test("linhas mudadas e a diferença do conflito", () => {
    expect(changedLines("a\nb\nc", "a\nB\nc\nd")).toEqual([1, 3]);
    expect(changedLines("a", "a")).toEqual([]);
    const rows = noteDiff("## Plano\n- [x] teste", "## Plano\n- [ ] teste com timeout");
    expect(rows.map((r) => r.kind)).toEqual(["equal", "removed", "added"]);
  });

  test("Finder no macOS, pasta no resto", () => {
    expect(revealLabelKey(true)).toBe("orbitNoteRevealMac");
    expect(revealLabelKey(false)).toBe("orbitNoteReveal");
  });
});

describe("base do salvar", () => {
  test("adota o disco quando a tela não tem edição que o core não viu", () => {
    expect(adoptChanged("v1", "v1", changed({ markdown: "v2", hash: "h2" }), false)).toEqual({
      title: "plano",
      markdown: "v2",
      base: "h2",
      defer: false,
    });
    expect(adoptChanged("v1", undefined, changed({ markdown: "v2" }), false).markdown).toBe("v2");
  });

  test("dono digitando: fica o texto dele e a base velha; o título do mv entra", () => {
    expect(adoptChanged("v1 e mais", "v1", changed({ title: "plano-q3", markdown: "v2" }), false)).toEqual({
      title: "plano-q3",
      markdown: null,
      base: null,
      defer: false,
    });
  });

  // Gate, item 1: S1 (T1) em voo, o disco muda; o texto do evento não entra
  // (a resposta de S1 pode ser um conflito com a versão do dono). Ao fim do
  // salvar a tela relê: com conflito, fica a do dono; sem, entra o disco.
  test("note-changed com salvar em voo espera a resposta do core", () => {
    const d = adoptChanged("T1", "T0", changed({ markdown: "do disco" }), true);
    expect(d).toEqual({ title: "plano", markdown: null, base: null, defer: true });
    // Mesmo sem edição à vista (o texto já foi mandado), não troca.
    expect(adoptChanged("T1", "T1", changed({ markdown: "do disco" }), true).markdown).toBeNull();
    // S1 abriu conflito: o editor fica com a versão do dono, sem base.
    const conflict: NoteState = { nodeId: "n", hash: "h0", status: "conflict", path: PATH, disk: "do disco", mine: "T1" };
    expect(reconcileNote(conflict, "T1", "T1", "T0", false)).toEqual({ markdown: "T1", base: null });
    // S1 gravou e o disco mudou depois: entra o disco, com a base dele.
    const disk: NoteState = { nodeId: "n", hash: "hd", status: "disk", path: PATH };
    expect(reconcileNote(disk, "T1", "T1", "do disco", false)).toEqual({ markdown: "do disco", base: "hd" });
    // O dono digitou T2 nesse meio-tempo: fica o dele (o core decide no salvar).
    expect(reconcileNote(disk, "T2", "T1", "do disco", false)).toBeNull();
  });

  test("base mandada sai; falhou o salvar, volta (a mais nova vence)", () => {
    const sent = takeBases(new Map([["a", "h1"], ["b", "h2"]]));
    expect(sent).toEqual({ a: "h1", b: "h2" });
    const back = restoreBases(new Map([["b", "h3"]]), sent);
    expect(Object.fromEntries(back)).toEqual({ a: "h1", b: "h3" });
  });
});

describe("releitura do core", () => {
  test("conflito pendente de antes de fechar: no editor vai a versão do dono", () => {
    const s: NoteState = { nodeId: "a", hash: "ha", status: "conflict", path: PATH, disk: "do disco", mine: "a minha" };
    expect(reconcileNote(s, "v1", "v1", "v1", false)).toEqual({ markdown: "a minha", base: null });
  });

  // Gate, item 3: arquivo apagado com conflito pendente.
  test("sem arquivo com conflito: nunca volta ao banco, fica a versão do dono", () => {
    const s: NoteState = { nodeId: "a", hash: "ha", status: "missing", path: PATH, mine: "a minha" };
    expect(reconcileNote(s, "a minha e mais", "a minha", "v1", true)).toEqual({ markdown: "a minha", base: null });
    // Sem conflito, só leitura: volta ao último texto visto.
    const plain: NoteState = { nodeId: "a", hash: "ha", status: "missing", path: PATH, mine: null };
    expect(reconcileNote(plain, "editado", "v1", "v1", true)).toEqual({ markdown: "v1", base: "ha" });
  });

  // Gate, item 6: note-changed perdido antes de o grafo estar à vista.
  test("ao abrir, o banco entra se o dono não mexeu", () => {
    const s: NoteState = { nodeId: "a", hash: "hn", status: "disk", path: PATH };
    expect(reconcileNote(s, "da lista", "da lista", "mudou fora", false)).toEqual({ markdown: "mudou fora", base: "hn" });
  });
});

describe("só leitura com texto no debounce", () => {
  test("o texto que o core não viu sai para copiar", () => {
    expect(unsavedOnReadOnly("a\nb e mais", "a\nb", "a\nb")).toBe("a\nb e mais");
  });

  test("sem edição nova, nada a copiar", () => {
    expect(unsavedOnReadOnly("a", "a", "[redigido]")).toBeNull();
    expect(unsavedOnReadOnly("a", undefined, "b")).toBeNull();
    expect(unsavedOnReadOnly("b", "a", "b")).toBeNull();
  });

  test("o aviso marca copiado e o estado relido do core não apaga", () => {
    const start = new Map<string, NoteView>([["n", { status: "sensitive", path: PATH }]]);
    const marked = markCopied(start, "n");
    expect(marked.get("n")).toEqual({ status: "sensitive", path: PATH, copied: true });
    expect(markCopied(marked, "n")).toBe(marked);
    const disk = new Map<string, NoteView>([["n", { status: "disk", path: PATH }]]);
    expect(markCopied(disk, "n")).toBe(disk);
    const again = viewsFromStates([{ nodeId: "n", status: "sensitive", path: PATH } as NoteState], marked);
    expect(again.get("n")).toEqual({ status: "sensitive", path: PATH, copied: true });
  });

  test("arquivo sumido também marca copiado, e o estado relido não apaga", () => {
    const start = new Map<string, NoteView>([["n", { status: "missing", path: PATH, mine: null }]]);
    const marked = markCopied(start, "n");
    expect(marked.get("n")).toEqual({ status: "missing", path: PATH, mine: null, copied: true });
    expect(markCopied(marked, "n")).toBe(marked);
    const again = viewsFromStates(
      [{ nodeId: "n", status: "missing", path: PATH, mine: null } as NoteState],
      marked,
    );
    expect(again.get("n")).toEqual({ status: "missing", path: PATH, mine: null, copied: true });
  });
});
