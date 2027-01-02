import { afterEach, beforeEach, describe, expect, jest, test } from "bun:test";
import { readFileSync } from "node:fs";

import {
  ABANDON_MS,
  GESTURES,
  SETTLE_MS,
  STEPS,
  gestureCommit,
  gestureIpc,
  gestureLayout,
  markGesture,
  resumeGesture,
  setGesturePanes,
  setGesturePerf,
  startGesture,
  startPanelGesture,
  type GestureSteps,
} from "./gesturePerf";

let sent: [string, GestureSteps][];
let panes: number[];
let now: number;
let frames: (() => void)[];
let animations: unknown[];
const on = () =>
  setGesturePerf((name, n, steps) => {
    sent.push([name, steps]);
    panes.push(n);
  });
const names = () => sent.map(([name]) => name);

/** Os dois `requestAnimationFrame` até o primeiro quadro. */
function paint() {
  for (let i = 0; i < 2; i++) for (const f of frames.splice(0)) f();
}

const real = {
  now: performance.now,
  raf: globalThis.requestAnimationFrame,
  document: globalThis.document,
};

beforeEach(() => {
  sent = [];
  panes = [];
  setGesturePanes(0);
  now = 100;
  frames = [];
  animations = [];
  jest.useFakeTimers();
  performance.now = () => now;
  globalThis.requestAnimationFrame = ((f: () => void) => frames.push(f)) as never;
  globalThis.document = { getAnimations: () => animations } as never;
});

afterEach(() => {
  setGesturePerf(null);
  jest.useRealTimers();
  performance.now = real.now;
  globalThis.requestAnimationFrame = real.raf;
  globalThis.document = real.document;
});

describe("tempo de gesto", () => {
  test("desligado não faz nada", () => {
    const call = Promise.resolve(1);
    expect(startGesture("pane_fechar")).toBeNull();
    expect(startPanelGesture("abrir", "git")).toBeNull();
    expect(gestureIpc(null, call)).toBe(call);
    markGesture("fit");
    gestureLayout();
    gestureCommit();
    expect(frames).toEqual([]);
    expect(jest.getTimerCount()).toBe(0);
    expect(sent).toEqual([]);
  });

  test("etapas em ordem, numa linha só", async () => {
    on();
    const g = startGesture("split_direita");
    now = 120;
    // Layout de antes do pedido e render qualquer: não são deste gesto.
    gestureLayout();
    gestureCommit();
    markGesture("sessao_ok", g);
    const call = gestureIpc(g, Promise.resolve());
    now = 130;
    gestureLayout();
    await call;
    now = 135;
    markGesture("ipc_ok", g);
    gestureCommit();
    gestureCommit();
    now = 140;
    markGesture("xterm_open");
    markGesture("fit");
    now = 150;
    paint();
    now = 145;
    markGesture("fit_agendado");
    now = 155;
    markGesture("fit_agendado");
    now = 235;
    markGesture("fit");
    jest.advanceTimersByTime(SETTLE_MS);
    jest.advanceTimersByTime(ABANDON_MS);
    expect(sent).toEqual([
      [
        "split_direita",
        [
          ["gesto", 0],
          ["sessao_ok", 20],
          ["layout_recebido", 30],
          ["ipc_ok", 30],
          ["commit", 35],
          ["xterm_open", 40],
          ["primeiro_quadro", 50],
          ["fit_agendado", 55],
          ["fit", 135],
        ],
      ],
    ]);
    markGesture("fit");
    expect(jest.getTimerCount()).toBe(0);
  });

  test("gesto só da tela não espera o core", () => {
    on();
    startGesture("barra_lateral");
    gestureCommit();
    paint();
    jest.advanceTimersByTime(SETTLE_MS);
    expect(names()).toEqual(["barra_lateral"]);
  });

  test("anim_fim espera as animações finitas em curso, não os laços", async () => {
    on();
    const anim = (endTime: number, finished: Promise<unknown>) => ({
      playState: "running",
      effect: { getComputedTiming: () => ({ endTime }) },
      finished,
    });
    let end = () => {};
    animations = [
      anim(280, new Promise<void>((r) => (end = r))),
      anim(Infinity, new Promise(() => {})),
    ];
    startGesture("inbox_abrir");
    gestureCommit();
    paint();
    now = 380;
    end();
    for (let i = 0; i < 5; i++) await Promise.resolve();
    jest.advanceTimersByTime(SETTLE_MS);
    expect(Object.fromEntries(sent[0][1]).anim_fim).toBe(280);
  });

  test("abandonado, recusado ou atropelado antes do quadro: sem linha e sem timer", async () => {
    on();
    startGesture("git_abrir");
    jest.advanceTimersByTime(ABANDON_MS);
    expect(jest.getTimerCount()).toBe(0);

    await gestureIpc(startGesture("git_abrir"), Promise.reject(new Error("x"))).catch(() => {});
    await Promise.resolve();
    expect(jest.getTimerCount()).toBe(0);

    const old = startGesture("git_abrir");
    startGesture("orbit_abrir");
    markGesture("ipc_ok", old);
    gestureCommit();
    paint();
    jest.advanceTimersByTime(SETTLE_MS);
    expect(names()).toEqual(["orbit_abrir"]);
    expect(sent[0][1].map(([step]) => step)).toEqual(["gesto", "commit", "primeiro_quadro"]);

    startGesture("orbit_fechar");
    setGesturePerf(null);
    expect(jest.getTimerCount()).toBe(0);
    expect(sent).toHaveLength(1);
  });

  test("panes é a contagem de quando o gesto começou, não a do layout novo", () => {
    on();
    setGesturePanes(3);
    startGesture("barra_lateral");
    setGesturePanes(2);
    gestureCommit();
    paint();
    jest.advanceTimersByTime(SETTLE_MS);
    expect(panes).toEqual([3]);
  });

  test("gesto seguinte fecha o que já chegou à tela", () => {
    on();
    startGesture("barra_lateral");
    gestureCommit();
    paint();
    startGesture("barra_lateral");
    expect(names()).toEqual(["barra_lateral"]);
  });

  test("a saída animada e o pedido são o mesmo gesto", () => {
    on();
    const g = startGesture("config_fechar");
    expect(resumeGesture("config_fechar")).toBe(g);
    expect(resumeGesture("aba_fechar")).not.toBe(g);
  });

  test("painel lateral: o tipo escolhe o nome, a sessão não entra", () => {
    on();
    expect(startPanelGesture("fechar", "files:abc")?.name).toBe("arquivos_fechar");
    expect(startPanelGesture("abrir", "docker")?.name).toBe("docker_abrir");
    expect(startPanelGesture("abrir", "history")).toBeNull();
    expect(startPanelGesture("fechar", null)).toBeNull();
  });

  test("as listas são as mesmas do core", () => {
    const core = readFileSync(
      new URL("../../src-tauri/src/gesture_perf.rs", import.meta.url),
      "utf8",
    );
    const list = (name: string) =>
      [...core.split(`const ${name}: &[&str] = &[`)[1].split("];")[0].matchAll(/"(\w+)"/g)].map(
        (m) => m[1],
      );
    expect(list("GESTURES")).toEqual([...GESTURES]);
    expect(list("STEPS")).toEqual([...STEPS]);
  });
});
