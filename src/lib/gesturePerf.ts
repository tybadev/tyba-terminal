// Tempo dos gestos de painel (Modo diagnóstico): do clique ao quadro na tela.
// Só mede e manda ao core (`diagnostic_gesture`) — nomes de lista fechada e
// números; nenhum id, pasta, título ou conteúdo. Desligado, `startGesture`
// devolve `null` e nada é alocado.
//
// Um gesto por vez: o seguinte toma o lugar do anterior. Quem já chegou ao
// primeiro quadro é enviado; quem não chegou (core recusou, guarda segurou)
// é descartado.

/** As listas do core (`gesture_perf.rs`), que recusa o que não estiver nelas. */
export const GESTURES = [
  "split_direita",
  "split_abaixo",
  "aba_nova",
  "pane_fechar",
  "aba_fechar",
  "barra_lateral",
  "git_abrir",
  "git_fechar",
  "arquivos_abrir",
  "arquivos_fechar",
  "docker_abrir",
  "docker_fechar",
  "inbox_abrir",
  "inbox_fechar",
  "config_abrir",
  "config_fechar",
  "subagente_abrir",
  "subagente_fechar",
  "orbit_abrir",
  "orbit_fechar",
] as const;
export const STEPS = [
  "gesto",
  "sessao_ok",
  "ipc_ok",
  "layout_recebido",
  "commit",
  "primeiro_quadro",
  "xterm_open",
  "fit_agendado",
  "fit",
  "anim_fim",
] as const;

export type GestureName = (typeof GESTURES)[number];
export type GestureStep = (typeof STEPS)[number];
/** Etapa e milissegundos desde o gesto, em ordem de tempo. */
export type GestureSteps = [GestureStep, number][];
type Send = (name: GestureName, panes: number, steps: GestureSteps) => void;

export interface Gesture {
  name: GestureName;
  start: number;
  /** Panes da aba ativa quando o gesto começou. */
  panes: number;
  at: Partial<Record<GestureStep, number>>;
  /** O pedido de layout já saiu: um `layout://changed` de antes não é dele. */
  asked: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
}

/** Depois do primeiro quadro, a espera por xterm, fit e fim de animação. */
export const SETTLE_MS = 600;
/** Gesto que não chegou à tela neste prazo é descartado. */
export const ABANDON_MS = 10_000;
/** Animação mais longa que isto é laço ou contagem, não a entrada do painel. */
const MAX_ANIM_MS = 1000;

let send: Send | null = null;
let current: Gesture | null = null;
let activePanes = 0;

/** Panes da aba ativa no layout em tela; o gesto guarda o valor ao começar. */
export function setGesturePanes(n: number) {
  activePanes = n;
}

/** Liga (com o envio ao core) ou desliga (`null`); desligar larga o gesto. */
export function setGesturePerf(next: Send | null) {
  send = next;
  if (!next) drop(current);
}

function drop(g: Gesture | null) {
  if (!g || current !== g) return;
  clearTimeout(g.timer);
  current = null;
}

function finish(g: Gesture) {
  if (current !== g) return;
  drop(g);
  const steps = Object.entries(g.at) as GestureSteps;
  send?.(
    g.name,
    g.panes,
    steps.sort((a, b) => a[1] - b[1]),
  );
}

export function startGesture(name: GestureName): Gesture | null {
  if (!send) return null;
  if (current?.at.primeiro_quadro !== undefined) finish(current);
  drop(current);
  const g: Gesture = {
    name,
    start: performance.now(),
    panes: activePanes,
    at: { gesto: 0 },
    asked: false,
    timer: undefined,
  };
  g.timer = setTimeout(() => drop(g), ABANDON_MS);
  current = g;
  return g;
}

/** O gesto de mesmo nome que ainda não chegou à tela (a animação de saída
 *  veio antes do pedido), senão um novo. */
export function resumeGesture(name: GestureName): Gesture | null {
  return current?.name === name && current.at.commit === undefined ? current : startGesture(name);
}

/** Abrir/fechar painel lateral, pelo tipo do `side_view` (`git` ou `git:…`);
 *  os que não se medem dão `null`. */
export function startPanelGesture(
  action: "abrir" | "fechar",
  view: string | null | undefined,
): Gesture | null {
  if (!send || !view) return null;
  switch (view.split(":", 1)[0]) {
    case "git":
      return startGesture(`git_${action}`);
    case "files":
      return startGesture(`arquivos_${action}`);
    case "docker":
      return startGesture(`docker_${action}`);
    case "agents":
      return startGesture(`subagente_${action}`);
    default:
      return null;
  }
}

/** Sem `g`, marca no gesto em curso. A primeira marca vale, menos no `fit`
 *  e no `fit_agendado` (o debounce de 80 ms do terminal, que se re-arma):
 *  neles vale a última, o fim da cascata. */
export function markGesture(step: GestureStep, g: Gesture | null = current) {
  if (!g || g !== current) return;
  if (g.at[step] !== undefined && step !== "fit" && step !== "fit_agendado") return;
  g.at[step] = Math.round(performance.now() - g.start);
}

/** O pedido que muda o layout: marca `ipc_ok`; recusado, larga o gesto.
 *  Devolve a própria promessa. */
export function gestureIpc<P extends Promise<unknown>>(g: Gesture | null, call: P): P {
  if (g) {
    g.asked = true;
    call.then(
      () => markGesture("ipc_ok", g),
      () => drop(g),
    );
  }
  return call;
}

export function gestureLayout() {
  if (current?.asked) markGesture("layout_recebido");
}

/** Depois do commit do React. Gesto que passa pelo core só conta o commit do
 *  layout novo, não um render qualquer no meio. */
export function gestureCommit() {
  const g = current;
  if (!g || g.at.commit !== undefined) return;
  if (!isLocal(g.name) && g.at.layout_recebido === undefined) return;
  markGesture("commit", g);
  requestAnimationFrame(() => requestAnimationFrame(() => firstFrame(g)));
}

/** Estado só da tela: não pede nada ao core. */
function isLocal(name: GestureName): boolean {
  return name === "barra_lateral" || name.startsWith("inbox_") || name.startsWith("orbit_");
}

function firstFrame(g: Gesture) {
  if (current !== g) return;
  markGesture("primeiro_quadro", g);
  clearTimeout(g.timer);
  g.timer = setTimeout(() => finish(g), SETTLE_MS);
  const running = document
    .getAnimations()
    .filter(
      (a) =>
        a.playState === "running" &&
        Number(a.effect?.getComputedTiming().endTime ?? Infinity) <= MAX_ANIM_MS,
    );
  if (running.length === 0) return;
  void Promise.allSettled(running.map((a) => a.finished)).then(() => markGesture("anim_fim", g));
}
