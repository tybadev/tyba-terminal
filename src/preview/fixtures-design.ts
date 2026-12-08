// Quadro DesignModeOrbit (B7): o nó Navegador "loja · checkout" no site
// inventado "pomar", o agente "front" que controla o navegador e a página
// desenhada num canvas (o print parado que o core devolveria). Tudo
// sintético: nomes, e-mail de exemplo e cartão de teste.

import type { Graph, NodeRun, Run } from "../lib/orbit";
import type { Mark, PageElement } from "../lib/orbitDesign";
import { REPO } from "./fixtures";

const NOW = Date.now();

export const DESIGN_URL = "http://localhost:3000/checkout";
/** A página à vista, em px CSS (o quadro: 686 × 414); o PNG sai em 2×. */
export const DESIGN_PAGE = { w: 686, h: 414 };
export const DESIGN_SESSION = "orbit-front";

export const DESIGN_GRAPH: Graph = {
  id: "graph-loja",
  name: "loja",
  dir: REPO.site,
  nodes: [
    {
      id: "d-web",
      title: "loja · checkout",
      kind: { type: "browser", url: DESIGN_URL },
      position: { x: 24, y: 64 },
      size: { w: 700, h: 520 },
    },
    {
      id: "d-front",
      title: "front",
      kind: { type: "agent", runner: "claude", role: "", prompt: "", dir: REPO.site },
      position: { x: 800, y: 420 },
      size: { w: 300, h: 150 },
    },
    {
      id: "d-back",
      title: "back",
      kind: { type: "agent", runner: "claude", role: "", prompt: "", dir: REPO.site },
      position: { x: 800, y: 640 },
      size: { w: 300, h: 150 },
    },
  ],
  edges: [{ id: "e-ctl", from: "d-front", to: "d-web", kind: "control" }],
  variables: {},
};

function node(over: Partial<NodeRun>): NodeRun {
  return {
    status: "waiting",
    sessionId: null,
    startedAt: null,
    finishedAt: null,
    exitCode: null,
    outputs: {},
    reason: null,
    ...over,
  };
}

/** O front rodando, à espera de instrução. */
export const DESIGN_RUN: Run = {
  id: "run-7",
  graphId: "graph-loja",
  number: 7,
  startedAt: NOW - 120_000,
  finishedAt: null,
  status: "running",
  waitingYou: [],
  liveAgents: [DESIGN_SESSION],
  nodes: {
    "d-web": node({ status: "running", startedAt: NOW - 120_000 }),
    "d-front": node({ status: "running", sessionId: DESIGN_SESSION, startedAt: NOW - 120_000 }),
  },
};

/** D4: o front esperando você no prompt nativo (Enviar apaga). */
export const DESIGN_RUN_WAITING: Run = {
  ...DESIGN_RUN,
  waitingYou: ["d-front"],
  nodes: {
    ...DESIGN_RUN.nodes,
    "d-front": node({
      status: "running",
      sessionId: DESIGN_SESSION,
      startedAt: NOW - 120_000,
      waitingYou: { reason: "permission", since: NOW - 15_000, hint: "Editar app/checkout/page.tsx?" },
    }),
  },
};

const el = (role: string, name: string, x: number, y: number, w: number, h: number, selector: string): PageElement => ({
  role,
  name,
  rect: { x, y, w, h },
  selector,
});

/** Os elementos da página, do menor ao maior (o "elemento no ponto"). */
export const DESIGN_ELEMENTS: PageElement[] = [
  el("button", "Pagar agora", 24, 296, 200, 40, "main > form > button.pay"),
  el("input", "Nome", 24, 118, 340, 32, "main > form > input#nome"),
  el("input", "E-mail", 24, 176, 340, 32, "main > form > input#email"),
  el("input", "Cartão", 24, 234, 340, 32, "main > form > input#cartao"),
  el("div", "Total R$ 101,90", 416, 292, 230, 24, "aside.card > div.total"),
  el("div", "Frete R$ 12,00", 416, 136, 230, 22, "aside.card > div.frete"),
  el("div", "Cesta média R$ 89,90", 416, 108, 230, 22, "aside.card > div.item"),
  el("h2", "Pagamento", 24, 62, 140, 26, "main > h2"),
  el("a", "pomar", 24, 10, 64, 24, "nav > a.logo"),
  el("aside", "Resumo do pedido", 400, 62, 262, 272, "aside.card"),
  el("nav", "", 0, 0, 686, 44, "nav"),
  el("main", "", 0, 44, 686, 370, "main"),
];

/** O elemento sob o ponto: o primeiro (o menor) que o contém. */
export function elementAt(x: number, y: number): PageElement {
  return (
    DESIGN_ELEMENTS.find(
      (e) => x >= e.rect.x && x <= e.rect.x + e.rect.w && y >= e.rect.y && y <= e.rect.y + e.rect.h,
    ) ?? DESIGN_ELEMENTS[DESIGN_ELEMENTS.length - 1]
  );
}

/** As três marcas do quadro (D2), para os cenários que já começam marcados. */
export const DESIGN_MARKS: Mark[] = [
  { n: 1, shape: { kind: "element", element: DESIGN_ELEMENTS[0] }, note: "cor primária e 48 px de altura" },
  { n: 2, shape: { kind: "box", rect: { x: 410, y: 164, w: 242, h: 122 } }, note: "espaço grande demais entre Frete e Total" },
  {
    n: 3,
    shape: { kind: "arrow", from: { x: 322, y: 356 }, to: { x: 424, y: 302 }, target: DESIGN_ELEMENTS[4] },
    note: "Total em negrito, um passo maior",
  },
];

const CYAN = "#2dd4bf";

/**
 * A página "pomar · Pagamento" num canvas 2×, como o print do core: o campo
 * de cartão sai coberto (decisão 6). Com `marks`, as marcas desenhadas por
 * cima (o recorte).
 */
export function paintPage(marks: readonly Mark[] = []): string {
  const k = 2;
  const canvas = document.createElement("canvas");
  canvas.width = DESIGN_PAGE.w * k;
  canvas.height = DESIGN_PAGE.h * k;
  const g = canvas.getContext("2d")!;
  g.scale(k, k);
  const font = (size: number, weight = 400) =>
    `${weight} ${size}px -apple-system, "Helvetica Neue", Arial, sans-serif`;
  g.fillStyle = "#fbfaf7";
  g.fillRect(0, 0, DESIGN_PAGE.w, DESIGN_PAGE.h);
  // Barra do site.
  g.fillStyle = "#ffffff";
  g.fillRect(0, 0, DESIGN_PAGE.w, 44);
  g.fillStyle = "#e7e4dc";
  g.fillRect(0, 44, DESIGN_PAGE.w, 1);
  g.fillStyle = "#2f6b3a";
  g.font = font(16, 700);
  g.fillText("pomar", 24, 28);
  g.fillStyle = "#5d665f";
  g.font = font(12.5);
  g.fillText("Loja      Pedidos      Conta", 486, 27);
  // Formulário.
  g.fillStyle = "#1f2622";
  g.font = font(20, 700);
  g.fillText("Pagamento", 24, 82);
  const field = (label: string, value: string, y: number, cover = false) => {
    g.fillStyle = "#5d665f";
    g.font = font(11.5);
    g.fillText(label, 24, y - 6);
    g.fillStyle = cover ? "#2d312f" : "#ffffff";
    g.strokeStyle = cover ? "#2d312f" : "#d9d5cb";
    g.beginPath();
    g.roundRect(24, y, 340, 32, 6);
    g.fill();
    g.stroke();
    if (cover) {
      g.save();
      g.clip();
      g.strokeStyle = "#3a3f3c";
      g.lineWidth = 6;
      for (let x = 0; x < 400; x += 12) {
        g.beginPath();
        g.moveTo(24 + x, y + 32);
        g.lineTo(24 + x + 32, y);
        g.stroke();
      }
      g.restore();
      return;
    }
    g.fillStyle = "#1f2622";
    g.font = font(12.5);
    g.fillText(value, 34, y + 20);
  };
  field("Nome", "Ana Exemplo", 118);
  field("E-mail", "ana@exemplo.test", 176);
  field("Cartão", "", 234, true);
  g.fillStyle = "#8aa58f";
  g.beginPath();
  g.roundRect(24, 296, 200, 40, 8);
  g.fill();
  g.fillStyle = "#ffffff";
  g.font = font(13, 600);
  g.fillText("Pagar agora", 88, 321);
  // Resumo.
  g.fillStyle = "#ffffff";
  g.strokeStyle = "#e7e4dc";
  g.beginPath();
  g.roundRect(400, 62, 262, 272, 10);
  g.fill();
  g.stroke();
  g.fillStyle = "#1f2622";
  g.font = font(14, 700);
  g.fillText("Resumo do pedido", 416, 92);
  const row = (a: string, b: string, y: number, strong = false) => {
    g.fillStyle = strong ? "#1f2622" : "#5d665f";
    g.font = font(strong ? 13 : 12.5);
    g.fillText(a, 416, y);
    g.fillText(b, 646 - g.measureText(b).width, y);
  };
  row("Cesta média", "R$ 89,90", 124);
  row("Frete", "R$ 12,00", 152);
  row("Total", "R$ 101,90", 310, true);
  // As marcas do recorte.
  g.strokeStyle = CYAN;
  g.lineWidth = 2.5;
  g.lineCap = "round";
  for (const m of marks) {
    const s = m.shape;
    let at = { x: 0, y: 0 };
    if (s.kind === "element" || s.kind === "box") {
      const r = s.kind === "element" ? s.element.rect : s.rect;
      g.setLineDash(s.kind === "box" ? [6, 4] : []);
      g.beginPath();
      g.roundRect(r.x, r.y, r.w, r.h, 5);
      g.stroke();
      at = { x: r.x, y: r.y };
    } else if (s.kind === "arrow") {
      g.setLineDash([]);
      g.beginPath();
      g.moveTo(s.from.x, s.from.y);
      g.lineTo(s.to.x, s.to.y);
      g.stroke();
      at = s.from;
    } else {
      at = s.at;
    }
    g.setLineDash([]);
    g.fillStyle = CYAN;
    g.beginPath();
    g.arc(at.x, at.y, 10, 0, Math.PI * 2);
    g.fill();
    g.fillStyle = "#050505";
    g.font = font(11, 700);
    g.fillText(String(m.n), at.x - 3.5, at.y + 4);
  }
  return canvas.toDataURL("image/png").replace(/^data:image\/png;base64,/, "");
}

/** As 14:32 de hoje: o selo "página parada às 14:32" do quadro. */
export function frozenAt(): number {
  const d = new Date();
  d.setHours(14, 32, 0, 0);
  return d.getTime();
}
