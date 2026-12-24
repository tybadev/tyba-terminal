import { describe, expect, it } from "bun:test";

import {
  DRAWER_MAX,
  DRAWER_MIN,
  FOOTER_STEP,
  FOOTER_TOP_STEP,
  drawerBox,
  remeasureAfterMotion,
  footerKeeps,
} from "./appFooter";
import { STRIP_HYSTERESIS, pickStripLevel } from "./orbitStrip";

// Largura que o rodapé pede em cada degrau (0..7), da mais larga à mais curta.
const NEEDS = [1100, 1040, 975, 905, 830, 760, 640, 600];

describe("escada do rodapé", () => {
  it("fica inteiro quando cabe", () => {
    expect(pickStripLevel(NEEDS, 1200, 0, FOOTER_TOP_STEP)).toBe(0);
  });

  it("tira um degrau por vez, o menor que cabe", () => {
    expect(pickStripLevel(NEEDS, 1099, 0, FOOTER_TOP_STEP)).toBe(1);
    expect(pickStripLevel(NEEDS, 900, 0, FOOTER_TOP_STEP)).toBe(4);
    expect(pickStripLevel(NEEDS, 700, 0, FOOTER_TOP_STEP)).toBe(6);
  });

  it("abaixo de tudo fica no degrau 8 (nome da sessão só no ícone)", () => {
    expect(pickStripLevel(NEEDS, 500, 3, FOOTER_TOP_STEP)).toBe(8);
  });

  it("degrau ainda não medido é devolvido para medir antes de decidir", () => {
    expect(pickStripLevel([1100, 1040], 900, 1, FOOTER_TOP_STEP)).toBe(2);
  });

  it("só volta um degrau com a folga (histerese)", () => {
    expect(pickStripLevel(NEEDS, 905, 4, FOOTER_TOP_STEP)).toBe(4);
    expect(pickStripLevel(NEEDS, 905 + STRIP_HYSTERESIS - 1, 4, FOOTER_TOP_STEP)).toBe(4);
    expect(pickStripLevel(NEEDS, 905 + STRIP_HYSTERESIS, 4, FOOTER_TOP_STEP)).toBe(3);
  });

  it("ordem do quadro: atalhos, snippets, histórico, comandos, Rich Input, pílula, hora, sessão", () => {
    expect([
      FOOTER_STEP.shortcutsLabel,
      FOOTER_STEP.snippetsLabel,
      FOOTER_STEP.historyLabel,
      FOOTER_STEP.commandsLabel,
      FOOTER_STEP.richInputLabel,
      FOOTER_STEP.pillCompact,
      FOOTER_STEP.clock,
      FOOTER_STEP.cwdLabel,
    ]).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
  });

  it("a peça sai no próprio degrau e não antes", () => {
    expect(footerKeeps(0, FOOTER_STEP.shortcutsLabel)).toBe(true);
    expect(footerKeeps(1, FOOTER_STEP.shortcutsLabel)).toBe(false);
    expect(footerKeeps(5, FOOTER_STEP.pillCompact)).toBe(true);
    expect(footerKeeps(6, FOOTER_STEP.pillCompact)).toBe(false);
    expect(footerKeeps(8, FOOTER_STEP.cwdLabel)).toBe(false);
  });
});

describe("drawerBox", () => {
  const base = { footerTop: 734, viewportHeight: 760 };

  it("R3: pane largo, 430 com a borda direita 18 dentro do pane e 16 acima do rodapé", () => {
    // janela 1000, lateral 224, pane 776
    const box = drawerBox({ ...base, paneLeft: 224, paneRight: 1000 });
    expect(box).toEqual({ left: 1000 - 18 - 430, width: 430, bottom: 26 + 16, compact: false });
  });

  it("R4: pane de 296 com detalhe: 360, compacta, cresce por cima da lateral", () => {
    // janela 900, lateral 224, pane 296, detalhe 380 à direita
    const box = drawerBox({ ...base, paneLeft: 224, paneRight: 520 });
    expect(box.width).toBe(DRAWER_MIN);
    expect(box.compact).toBe(true);
    expect(box.left + box.width).toBe(520 - 18); // não cobre o detalhe
    expect(box.left).toBeLessThan(224); // por cima da lateral
  });

  it("entre 360 e 430 segue o pane, e abaixo de 430 compacta", () => {
    const box = drawerBox({ ...base, paneLeft: 0, paneRight: 400 });
    expect(box.width).toBe(364);
    expect(box.compact).toBe(true);
    expect(drawerBox({ ...base, paneLeft: 0, paneRight: 2000 }).width).toBe(DRAWER_MAX);
  });

  it("nunca abaixo de 360; sem espaço encosta a 8 da borda esquerda da janela", () => {
    const box = drawerBox({ ...base, paneLeft: 0, paneRight: 300 });
    expect(box.width).toBe(DRAWER_MIN);
    expect(box.left).toBe(8);
  });

  it("split: ancora no pane ativo, o da direita", () => {
    const box = drawerBox({ ...base, paneLeft: 868, paneRight: 1512 });
    expect(box.left + box.width).toBe(1494);
  });
});

describe("remeasureAfterMotion", () => {
  // O pane do claude ocupa a janela depois que o zsh ao lado fecha: o FLIP
  // anima a imagem do lugar antigo. A gaveta mede de novo quando acaba.
  const motion = () => {
    let finish!: () => void;
    const finished = new Promise<Animation>((r) => (finish = () => r({} as Animation)));
    return { anim: { finished }, finish };
  };

  it("mede de novo quando a animação do pane termina", async () => {
    const m = motion();
    let measured = 0;
    remeasureAfterMotion({ getAnimations: () => [m.anim] }, () => measured++, new WeakSet(), () => true);
    expect(measured).toBe(0);
    m.finish();
    await m.anim.finished;
    await Promise.resolve();
    expect(measured).toBe(1);
  });

  it("cada animação conta uma vez, e cancelada também mede", async () => {
    let reject!: () => void;
    const finished = new Promise<Animation>((_, r) => (reject = () => r(new Error("cancel"))));
    const anim = { finished };
    const seen = new WeakSet<object>();
    let measured = 0;
    const host = { getAnimations: () => [anim] };
    remeasureAfterMotion(host, () => measured++, seen, () => true);
    remeasureAfterMotion(host, () => measured++, seen, () => true);
    reject();
    await finished.catch(() => {});
    await Promise.resolve();
    expect(measured).toBe(1);
  });

  it("desmontado, não mede; sem getAnimations, não quebra", async () => {
    const m = motion();
    let measured = 0;
    remeasureAfterMotion({ getAnimations: () => [m.anim] }, () => measured++, new WeakSet(), () => false);
    m.finish();
    await m.anim.finished;
    await Promise.resolve();
    expect(measured).toBe(0);
    remeasureAfterMotion({}, () => measured++, new WeakSet(), () => true);
  });
});
