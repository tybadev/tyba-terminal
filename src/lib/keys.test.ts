import { describe, expect, it } from "bun:test";

import { IS_MAC } from "./platform";
import {
  DEFAULT_BINDINGS,
  TAB_BACK_EDITOR_COMBO,
  tabBackRoute,
  KEY_ACTION_CATEGORY,
  KEY_ACTIONS,
  MAC_BINDINGS,
  OPEN_LATEST_SESSION_COMBO,
  PANE_RESIZE_COMBO_PREFIX,
  PC_BINDINGS,
  comboKeys,
  comboOf,
  formatCombo,
  isBoundCombo,
  isPaneResizeChord,
  isTabDigitChord,
  keydownGoesToPty,
  optionBaseKey,
  paneZoomRoute,
  swapHintLabel,
  parseBindings,
  bindingOverrides,
  PTY_CTRL_ENTER,
  PTY_NEWLINE,
  ptyEnterFor,
  tabDigitCombo,
  isTextSelectionCombo,
  launchEditorRoute,
  GRID_PATHS,
  allowedUnderOrbit,
  type Bindings,
  type LaunchEditorPath,
} from "./keys";

const MODIFIERS = ["meta", "ctrl", "alt", "shift"];

const TABLES: [string, Bindings][] = [
  ["macOS", MAC_BINDINGS],
  ["Linux/Windows", PC_BINDINGS],
];

function chord(
  init: Partial<
    Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">
  >,
): KeyboardEvent {
  return {
    key: "a",
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    ...init,
  } as KeyboardEvent;
}

describe.each(TABLES)("tabela de %s", (_name, table) => {
  it("cobre toda ação sem deixar buraco", () => {
    for (const action of KEY_ACTIONS) {
      expect(typeof table[action]).toBe("string");
    }
  });

  it("não repete combo entre duas ações", () => {
    const seen = new Map<string, string>();
    for (const action of KEY_ACTIONS) {
      const combo = table[action];
      if (!combo) continue; // sem atalho de fábrica
      expect(seen.get(combo) ?? action).toBe(action);
      seen.set(combo, action);
    }
  });

  it("usa a ordem canônica de modificadores do comboOf", () => {
    for (const action of KEY_ACTIONS) {
      if (!table[action]) continue;
      const parts = table[action].split("+");
      const mods = parts.slice(0, -1);
      expect(mods).toEqual(MODIFIERS.filter((m) => mods.includes(m)));
    }
  });

  it("todo default tem pelo menos um modificador", () => {
    for (const action of KEY_ACTIONS) {
      if (!table[action]) continue;
      expect(table[action].split("+").length).toBeGreaterThan(1);
    }
  });
});

describe("tabela do Linux/Windows", () => {
  it("nunca usa meta: fora do macOS meta é a tecla Super", () => {
    for (const action of KEY_ACTIONS) {
      expect(PC_BINDINGS[action].split("+")).not.toContain("meta");
    }
  });

  it("não rouba Ctrl+letra do shell (Ctrl+B tmux, Ctrl+D EOF, Ctrl+W kill-word)", () => {
    for (const action of KEY_ACTIONS) {
      const parts = PC_BINDINGS[action].split("+");
      const key = parts[parts.length - 1];
      const mods = parts.slice(0, -1);
      const bareCtrlLetter =
        mods.length === 1 && mods[0] === "ctrl" && /^[a-z]$/.test(key);
      expect(bareCtrlLetter).toBe(false);
    }
  });
});

describe("tabela do macOS", () => {
  it("todo default passa por Cmd", () => {
    for (const action of KEY_ACTIONS) {
      expect(MAC_BINDINGS[action].split("+")).toContain("meta");
    }
  });
});

describe("DEFAULT_BINDINGS", () => {
  it("é a tabela da plataforma em que o app roda", () => {
    expect(DEFAULT_BINDINGS).toEqual(IS_MAC ? MAC_BINDINGS : PC_BINDINGS);
  });
});

describe("comboKeys", () => {
  it("desenha o modificador da plataforma certa", () => {
    expect(comboKeys("ctrl+shift+p")).toEqual(
      IS_MAC ? ["⌃", "⇧", "P"] : ["Ctrl", "Shift", "P"],
    );
  });

  it("mantém as setas legíveis nas duas plataformas", () => {
    expect(comboKeys("ctrl+alt+arrowleft").at(-1)).toBe("←");
  });
});

describe("formatCombo", () => {
  it("separa com + fora do macOS e cola no macOS", () => {
    expect(formatCombo("ctrl+shift+p")).toBe(IS_MAC ? "⌃⇧P" : "Ctrl+Shift+P");
  });
});

describe("isTabDigitChord", () => {
  it("aceita o modificador da plataforma", () => {
    const e = IS_MAC
      ? chord({ key: "1", metaKey: true })
      : chord({ key: "1", altKey: true });
    expect(isTabDigitChord(e)).toBe(true);
  });

  it("recusa o modificador da outra plataforma", () => {
    const e = IS_MAC
      ? chord({ key: "1", altKey: true })
      : chord({ key: "1", metaKey: true });
    expect(isTabDigitChord(e)).toBe(false);
  });

  it("recusa quando há modificador sobrando", () => {
    const e = IS_MAC
      ? chord({ key: "1", metaKey: true, shiftKey: true })
      : chord({ key: "1", altKey: true, shiftKey: true });
    expect(isTabDigitChord(e)).toBe(false);
  });
});

describe("isPaneResizeChord", () => {
  it("casa com o acorde da plataforma", () => {
    const e = IS_MAC
      ? chord({ key: "ArrowLeft", metaKey: true, ctrlKey: true })
      : chord({
          key: "ArrowLeft",
          ctrlKey: true,
          altKey: true,
          shiftKey: true,
        });
    expect(isPaneResizeChord(e)).toBe(true);
  });

  it("não engole o acorde de foco de pane", () => {
    const e = IS_MAC
      ? chord({ key: "ArrowLeft", metaKey: true, altKey: true })
      : chord({ key: "ArrowLeft", ctrlKey: true, altKey: true });
    expect(isPaneResizeChord(e)).toBe(false);
  });

  it("o prefixo de resize não é prefixo do default de foco de pane", () => {
    for (const [, table] of TABLES) {
      expect(table.paneLeft.startsWith(PANE_RESIZE_COMBO_PREFIX)).toBe(false);
    }
  });
});

describe("tabDigitCombo", () => {
  it("rende o rótulo da plataforma", () => {
    expect(formatCombo(tabDigitCombo(1))).toBe(IS_MAC ? "⌘1" : "Alt+1");
  });
});

describe("OPEN_LATEST_SESSION_COMBO", () => {
  it("não colide com nenhum atalho rebindável da plataforma", () => {
    for (const action of KEY_ACTIONS) {
      expect(DEFAULT_BINDINGS[action]).not.toBe(OPEN_LATEST_SESSION_COMBO);
    }
  });
});

describe("bindingOverrides", () => {
  it("padrão inteiro vira objeto vazio", () => {
    expect(bindingOverrides({ ...DEFAULT_BINDINGS })).toEqual({});
  });

  it("guarda só o que difere do padrão, e volta igual pelo parseBindings", () => {
    const changed = { ...DEFAULT_BINDINGS, copy: "ctrl+alt+c" };
    const out = bindingOverrides(changed);
    expect(out).toEqual({ copy: "ctrl+alt+c" });
    expect(parseBindings(JSON.stringify(out))).toEqual(changed);
  });

  it("compara com o padrão informado", () => {
    expect(bindingOverrides(MAC_BINDINGS, PC_BINDINGS)).not.toEqual({});
    expect(bindingOverrides(PC_BINDINGS, PC_BINDINGS)).toEqual({});
  });
});

describe("parseBindings", () => {
  it("cai no default quando não há nada salvo", () => {
    expect(parseBindings(null)).toEqual(DEFAULT_BINDINGS);
  });

  it("preserva o que o usuário gravou", () => {
    expect(parseBindings(JSON.stringify({ panel: "ctrl+alt+z" })).panel).toBe(
      "ctrl+alt+z",
    );
  });

  it("ignora lixo e mantém o resto", () => {
    const parsed = parseBindings(
      JSON.stringify({ panel: 42, newTab: "ctrl+shift+y" }),
    );
    expect(parsed.panel).toBe(DEFAULT_BINDINGS.panel);
    expect(parsed.newTab).toBe("ctrl+shift+y");
  });
});

describe("isBoundCombo", () => {
  // B2: TerminalView só engole Ctrl+Alt+Seta/Ctrl+Shift+Seta (pane-nav,
  // prevSession etc.) pro PTY quando NENHUM binding do app casa com o
  // combo — a checagem tem que valer pra QUALQUER atalho que use seta como
  // tecla-base, não só pane-nav (paneLeft/Right/Up/Down usam Ctrl+Alt+Seta
  // no PC/Meta+Alt+Seta no mac; prevSession/nextSession usam
  // Ctrl+Shift+Seta/Meta+Shift+Seta) — todos sofriam do mesmo bug.
  it("reconhece um combo que bate com algum binding da tabela ativa", () => {
    expect(isBoundCombo(DEFAULT_BINDINGS, DEFAULT_BINDINGS.paneDown)).toBe(
      true,
    );
  });

  it("não reconhece combo nenhum, nunca gravado na tabela", () => {
    expect(isBoundCombo(DEFAULT_BINDINGS, "ctrl+alt+shift+z")).toBe(false);
  });

  it("combo nulo (comboOf sem modificador) nunca é atalho do app", () => {
    expect(isBoundCombo(DEFAULT_BINDINGS, null)).toBe(false);
  });

  it("Ctrl+Alt+ArrowDown (pane-nav) é reconhecido via comboOf real", () => {
    const combo = comboOf(
      chord({ key: "ArrowDown", ctrlKey: true, altKey: true }),
    );
    expect(isBoundCombo(PC_BINDINGS, combo)).toBe(true);
  });

  it("seta pura, sem modificador, não é atalho do app (segue pro PTY)", () => {
    const combo = comboOf(chord({ key: "ArrowDown" }));
    expect(isBoundCombo(PC_BINDINGS, combo)).toBe(false);
  });
});

describe("keydownGoesToPty", () => {
  // Review r1 (v0.6.2), MINOR: pane-resize (Ctrl+Alt+Shift+Seta no PC,
  // Meta+Ctrl+Seta no mac) fica FORA do mapa Bindings -- isBoundCombo
  // sozinho não pegava esse caso, e sofria do mesmo bug do B2 (ia pro PTY,
  // o agente comia a tecla).
  //
  // `isPaneResizeChord` lê `IS_MAC` na hora, então o acorde tem que ser o da
  // plataforma que roda o teste — o do PC fixo passava no CI (Linux) e
  // falhava em todo Mac.
  it("resize de painel não vai pro PTY mesmo com agente rodando", () => {
    const event = IS_MAC
      ? chord({ key: "ArrowLeft", metaKey: true, ctrlKey: true })
      : chord({
          key: "ArrowLeft",
          ctrlKey: true,
          altKey: true,
          shiftKey: true,
        });
    expect(keydownGoesToPty(event, DEFAULT_BINDINGS, false)).toBe(false);
  });

  it("Ctrl+Alt+ArrowDown (pane-nav, via Bindings) não vai pro PTY", () => {
    const event = chord({ key: "ArrowDown", ctrlKey: true, altKey: true });
    expect(keydownGoesToPty(event, PC_BINDINGS, false)).toBe(false);
  });

  it("seta pura, sem modificador, segue a regra de swallowArrows", () => {
    const event = chord({ key: "ArrowDown" });
    expect(keydownGoesToPty(event, PC_BINDINGS, false)).toBe(true);
    expect(keydownGoesToPty(event, PC_BINDINGS, true)).toBe(false);
  });

  it("tecla que não é seta sempre vai pro PTY, mesmo com swallowArrows", () => {
    const event = chord({ key: "a", ctrlKey: true, altKey: true });
    expect(keydownGoesToPty(event, PC_BINDINGS, true)).toBe(true);
  });
});

describe("ptyEnterFor", () => {
  // O buraco original: no Mac não havia NENHUMA tecla que abrisse linha no
  // composer do agente. Enter com Shift, Ctrl ou Option chegava lá como `\r`
  // puro (o xterm manda o mesmo byte para os três) e o agente ENVIAVA.
  it.each([
    ["Shift", { shiftKey: true }],
    ["Option/Alt", { altKey: true }],
  ])("%s+Enter vira ESC+CR (quebra de linha) no Claude e no codex", (_nome, mods) => {
    const event = chord({ key: "Enter", ...mods });
    expect(ptyEnterFor(event, "claude_code")).toBe(PTY_NEWLINE);
    expect(ptyEnterFor(event, "codex")).toBe(PTY_NEWLINE);
    expect(PTY_NEWLINE).toBe("\x1b\r");
  });

  // O bug do dono: com mensagem na fila, o Claude manda apertar Ctrl+Enter
  // para enviá-la já. Como ESC+CR ele só via uma quebra de linha.
  it("Ctrl+Enter no Claude vira CSI u (o \"manda já\" da fila)", () => {
    const event = chord({ key: "Enter", ctrlKey: true });
    expect(ptyEnterFor(event, "claude_code")).toBe(PTY_CTRL_ENTER);
    expect(PTY_CTRL_ENTER).toBe("\x1b[13;5u");
  });

  // Sem evidência de outro sentido no codex: fica a quebra de linha de antes.
  it("Ctrl+Enter no codex continua quebra de linha", () => {
    expect(ptyEnterFor(chord({ key: "Enter", ctrlKey: true }), "codex")).toBe(
      PTY_NEWLINE,
    );
  });

  // Só Ctrl puro é o "manda já"; Ctrl com Shift ou Option segue quebra.
  it("Ctrl+Shift+Enter e Ctrl+Option+Enter no Claude seguem quebra de linha", () => {
    for (const mods of [{ shiftKey: true }, { altKey: true }]) {
      const event = chord({ key: "Enter", ctrlKey: true, ...mods });
      expect(ptyEnterFor(event, "claude_code")).toBe(PTY_NEWLINE);
    }
  });

  it("Enter pelado continua sendo ENVIAR", () => {
    expect(ptyEnterFor(chord({ key: "Enter" }), "claude_code")).toBeNull();
  });

  // ⌘+Enter é o SEND_PROMPT_COMBO do mac e a tecla do sistema no resto —
  // roubá-la trocaria "enviar" por outra coisa sem ninguém pedir.
  it("Meta+Enter fica fora, com ou sem outro modificador junto", () => {
    expect(
      ptyEnterFor(chord({ key: "Enter", metaKey: true }), "claude_code"),
    ).toBeNull();
    expect(
      ptyEnterFor(
        chord({ key: "Enter", metaKey: true, ctrlKey: true }),
        "claude_code",
      ),
    ).toBeNull();
  });

  // Fora de uma sessão com agente a regra não existe: num `vim`, ESC+CR sairia
  // do modo de inserção e desceria uma linha — o oposto do que se pediu.
  it("sem agente lendo o teclado, nenhum Enter troca de bytes", () => {
    for (const mods of [{ shiftKey: true }, { ctrlKey: true }, { altKey: true }]) {
      expect(ptyEnterFor(chord({ key: "Enter", ...mods }), null)).toBeNull();
    }
  });

  it("tecla que não é Enter nunca troca de bytes", () => {
    expect(ptyEnterFor(chord({ key: "j", ctrlKey: true }), "claude_code")).toBeNull();
  });
});

describe("tabBackRoute", () => {
  const b = { ...DEFAULT_BINDINGS };
  it("fora do editor, o atalho de voltar volta", () => {
    expect(tabBackRoute(b.tabBack, b, false)).toBe("back");
  });
  it("no editor de código, o atalho de voltar fica com o editor (desindentar)", () => {
    expect(tabBackRoute(b.tabBack, b, true)).toBe("native");
  });
  it("no editor, o acorde alternativo volta; fora dele não é voltar", () => {
    expect(tabBackRoute(TAB_BACK_EDITOR_COMBO, b, true)).toBe("back");
    expect(tabBackRoute(TAB_BACK_EDITOR_COMBO, b, false)).toBeNull();
    expect(tabBackRoute(null, b, true)).toBeNull();
    expect(tabBackRoute(b.newTab, b, true)).toBeNull();
  });
});

describe("com o editor de launch config aberto, o atalho age no rascunho, não na grade escondida", () => {
  const draft: LaunchEditorPath[] = ["splitRight", "splitDown", "newTab", "closePane", "prevTab", "nextTab", "nextPane", "goToTab"];

  it("dividir, abrir, fechar e trocar de aba ou pane vão ao rascunho", () => {
    const paths: LaunchEditorPath[] = [...KEY_ACTIONS, ...GRID_PATHS];
    const routed = paths.filter((a) => launchEditorRoute(a).to === "draft");
    expect([...routed].sort()).toEqual([...draft].sort());
  });

  it("o que só existe na grade fica bloqueado", () => {
    for (const a of ["paneLeft", "paneZoom", "nextSession", "clear", "search", "richInput", "promptLine"] as const) {
      expect(launchEditorRoute(a).to).toBe("blocked");
    }
  });

  it("voltar de aba, sessão nova e abrir pasta ou Arquivos ficam bloqueados", () => {
    for (const a of ["tabBack", "newSession", "newWorktreeSession", "openFolder", "files"] as const) {
      expect(launchEditorRoute(a).to).toBe("blocked");
    }
  });

  it("fora da tabela de atalhos, ⌘1…9 vai ao rascunho e o resto fica bloqueado", () => {
    expect(launchEditorRoute("goToTab")).toEqual({ to: "draft", action: "goToTab" });
    const blocked = GRID_PATHS.filter((p) => launchEditorRoute(p).to === "blocked");
    expect(blocked).toEqual(GRID_PATHS.filter((p) => p !== "goToTab"));
  });

  it("paleta, configurações, janela nova e a área de transferência seguem valendo", () => {
    for (const a of ["paletteActions", "settings", "newWindow", "copy", "paste", "selectAll"] as const) {
      expect(launchEditorRoute(a).to).toBe("app");
    }
  });

  it("nenhuma ação de abas, panes e navegação chega à grade", () => {
    for (const a of KEY_ACTIONS) {
      const category = KEY_ACTION_CATEGORY[a];
      if (category === "tabs" || category === "panes" || category === "navigation") {
        expect(launchEditorRoute(a).to).not.toBe("app");
      }
    }
  });

  it("⇧+seta é seleção de texto do campo; dividir, abrir e fechar não", () => {
    expect(isTextSelectionCombo(MAC_BINDINGS.prevTab)).toBe(true);
    expect(isTextSelectionCombo(MAC_BINDINGS.nextTab)).toBe(true);
    for (const a of ["splitRight", "splitDown", "newTab", "closePane", "nextPane", "paneLeft"] as const) {
      expect(isTextSelectionCombo(MAC_BINDINGS[a])).toBe(false);
    }
    expect(isTextSelectionCombo(PC_BINDINGS.nextTab)).toBe(false);
  });
});

describe("nos-2: com o Orbit aberto, o teclado é dele", () => {
  it("ações que mexem na grade escondida não valem (⌘L, ⌘T, abas, panes)", () => {
    for (const a of ["clear", "newTab", "nextTab", "splitRight", "paneLeft", "newSession"] as const) {
      expect(allowedUnderOrbit(a)).toBe(false);
    }
  });

  it("copiar, colar e selecionar ficam com o xterm do nó", () => {
    for (const a of ["copy", "paste", "selectAll", "search"] as const) {
      expect(allowedUnderOrbit(a)).toBe(false);
    }
  });

  it("⌘W vale: no Orbit fecha a janela, não o pane escondido", () => {
    expect(allowedUnderOrbit("closePane")).toBe(true);
  });

  it("nova janela segue valendo", () => {
    expect(allowedUnderOrbit("newWindow")).toBe(true);
  });

  it("alternar Terminal / Orbit vale dentro do Orbit, senão não se volta", () => {
    expect(allowedUnderOrbit("toggleOrbit")).toBe(true);
  });

  it("⌘⇧G vale: no Orbit abre o compositor (B2)", () => {
    expect(allowedUnderOrbit("richInput")).toBe(true);
  });

  it("⌘⇧D vale: no Orbit é o Design Mode do navegador (B7), não dividir o pane escondido", () => {
    expect(allowedUnderOrbit("splitDown")).toBe(true);
    expect(MAC_BINDINGS.splitDown).toBe("meta+shift+d");
  });
});

describe("atalhos de panes (quadro PanesZoomTroca, Z5)", () => {
  it("maximizar, trocar e voltar são da categoria Panes nas duas tabelas", () => {
    expect(MAC_BINDINGS.paneZoom).toBe("meta+shift+enter");
    expect(PC_BINDINGS.paneZoom).toBe("");
    expect(MAC_BINDINGS.paneSwapLeft).toBe("meta+alt+shift+arrowleft");
    expect(MAC_BINDINGS.paneBack).toBe("meta+alt+[");
  });

  it("trocar no PC não pisa no redimensionar (Ctrl+Alt+Shift+setas)", () => {
    for (const action of KEY_ACTIONS) {
      expect(PC_BINDINGS[action].startsWith("ctrl+alt+shift+arrow")).toBe(false);
      expect(MAC_BINDINGS[action].startsWith("meta+ctrl+arrow")).toBe(false);
    }
  });

  it("⌘⇧↩ chega como combo do app", () => {
    const combo = comboOf(chord({ key: "Enter", metaKey: true, shiftKey: true }));
    expect(combo).toBe("meta+shift+enter");
  });

  it("no PC os atalhos novos nascem sem tecla (AltGr+[, CodeMirror, quebra de linha)", () => {
    for (const action of [
      "paneZoom",
      "paneSwapLeft",
      "paneSwapRight",
      "paneSwapUp",
      "paneSwapDown",
      "paneBack",
    ] as const) {
      expect(PC_BINDINGS[action]).toBe("");
    }
    // AltGr+[ (Ctrl+Alt+[ no Windows) e Alt+Shift+seta seguem livres.
    expect(isBoundCombo(PC_BINDINGS, "ctrl+alt+[")).toBe(false);
    const e = chord({ key: "ArrowLeft", altKey: true, shiftKey: true });
    expect(keydownGoesToPty(e, PC_BINDINGS, false)).toBe(true);
  });

  it("ação sem atalho não mostra tecla nenhuma", () => {
    expect(comboKeys("")).toEqual([]);
    expect(swapHintLabel(PC_BINDINGS)).toBe("");
  });

  it("trocar no mac não vai para o PTY", () => {
    const e = chord({ key: "ArrowLeft", metaKey: true, altKey: true, shiftKey: true });
    expect(keydownGoesToPty(e, MAC_BINDINGS, false)).toBe(false);
  });

  it("⌘⇧↩ na caixa de prompt é dela; fora, maximiza", () => {
    expect(paneZoomRoute("meta+shift+enter", MAC_BINDINGS, true)).toBe("native");
    expect(paneZoomRoute("meta+shift+enter", MAC_BINDINGS, false)).toBe("zoom");
    expect(paneZoomRoute("meta+enter", MAC_BINDINGS, true)).toBeNull();
    expect(paneZoomRoute(null, MAC_BINDINGS, false)).toBeNull();
  });
});

describe("optionBaseKey", () => {
  it("devolve a tecla de baixo quando Option trocou o caractere", () => {
    expect(optionBaseKey("“", "BracketLeft")).toBe("[");
    expect(optionBaseKey("‘", "BracketRight")).toBe("]");
    expect(optionBaseKey("å", "KeyA")).toBe("a");
    expect(optionBaseKey("¡", "Digit1")).toBe("1");
  });

  it("deixa em paz o que já é ASCII ou tecla com nome", () => {
    expect(optionBaseKey("[", "BracketLeft")).toBe("[");
    expect(optionBaseKey("ArrowLeft", "ArrowLeft")).toBe("ArrowLeft");
    expect(optionBaseKey("ç", "Semicolon")).toBe("ç");
    expect(optionBaseKey("“", undefined)).toBe("“");
  });
});

describe("swapHintLabel", () => {
  it("junta as quatro trocas em modificadores + setas", () => {
    const label = swapHintLabel(MAC_BINDINGS);
    expect(label).toBe(IS_MAC ? "⌘⌥⇧ ←→↑↓" : "Super+Alt+Shift ←→↑↓");
  });

  it("com acordes diferentes, mostra cada um", () => {
    const custom = { ...MAC_BINDINGS, paneSwapLeft: "meta+j" };
    expect(swapHintLabel(custom).split(" ")).toHaveLength(4);
  });
});
