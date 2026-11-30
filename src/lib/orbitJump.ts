// Atalhos de navegação do canvas do Orbit (B1). Puro: a tecla e o grafo
// entram, o nó de destino sai. Valem só com o teclado no canvas (o mesmo
// `keyOwnedElsewhere` dos outros atalhos), nunca dentro do xterm de um nó.
//
// - ⌘1–⌘9 (Ctrl fora do mac): o 1º–9º nó na ordem de leitura do canvas.
// - ⌃⇧A: o próximo nó que precisa de você, dando a volta. É o par do
//   "Próximo agente esperando" (⌘⇧A) da grade, que não vale com o Orbit aberto.
// - ⌃⇧L: segue o fio — o nó na outra ponta da ligação do nó selecionado.

export type JumpKey =
  | { kind: "node"; index: number }
  | { kind: "nextWaiting" }
  | { kind: "followWire" };

type KeyLike = Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey"> & {
  code?: string;
};

export function jumpKey(e: KeyLike, isMac: boolean): JumpKey | null {
  if (e.altKey) return null;
  if (e.ctrlKey && e.shiftKey && !e.metaKey) {
    const k = e.key.toLowerCase();
    if (k === "a") return { kind: "nextWaiting" };
    if (k === "l") return { kind: "followWire" };
    return null;
  }
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (!mod || e.shiftKey) return null;
  // Pelo código físico quando houver: no AZERTY a tecla do 1 dá "&".
  const digit = e.code?.startsWith("Digit") ? e.code.slice(5) : e.key;
  if (digit.length !== 1 || digit < "1" || digit > "9") return null;
  return { kind: "node", index: Number(digit) - 1 };
}

/** Nós com o topo a menos disto um do outro estão na mesma linha. */
const ROW_SNAP = 40;

/**
 * A ordem estável dos nós: de leitura, de cima para baixo e, na mesma linha,
 * da esquerda para a direita. Empate exato desempata pelo id.
 */
export function canvasOrder(
  nodes: readonly { id: string; position: { x: number; y: number } }[],
): string[] {
  const byId = (a: { id: string }, b: { id: string }) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
  // Linhas a partir do topo: um nó abre linha nova quando passa ROW_SNAP do
  // primeiro da linha atual (agrupar antes de ordenar mantém a ordem total).
  const rows: (typeof nodes)[number][][] = [];
  for (const n of [...nodes].sort((a, b) => a.position.y - b.position.y || byId(a, b))) {
    const row = rows[rows.length - 1];
    if (row && n.position.y - row[0].position.y < ROW_SNAP) row.push(n);
    else rows.push([n]);
  }
  return rows.flatMap((row) =>
    row
      .sort((a, b) => a.position.x - b.position.x || a.position.y - b.position.y || byId(a, b))
      .map((n) => n.id),
  );
}

/**
 * O próximo nó que precisa de você depois de `current`, dando a volta na
 * ordem do canvas. Sem `current` (ou fora da ordem), o primeiro. Nenhum
 * esperando: `null`.
 */
export function nextWaiting(
  order: readonly string[],
  waiting: (id: string) => boolean,
  current: string | null,
): string | null {
  const start = current === null ? -1 : order.indexOf(current);
  for (let i = 1; i <= order.length; i++) {
    const id = order[(start + i + order.length) % order.length];
    if (waiting(id)) return id;
  }
  return null;
}

/**
 * Seguir o fio: o nó na outra ponta de uma ligação de `from`. Para a frente
 * (as saídas) antes de para trás (as entradas), cada lado na ordem do canvas.
 * `cameFrom` é o nó de onde o atalho anterior trouxe: só volta para ele se
 * não houver outro caminho, para que apertar de novo ande pela cadeia.
 */
export function followWire(
  edges: readonly { source: string; target: string }[],
  order: readonly string[],
  from: string,
  cameFrom: string | null,
): string | null {
  const rank = (id: string) => {
    const i = order.indexOf(id);
    return i < 0 ? order.length : i;
  };
  const side = (ids: string[]) =>
    [...new Set(ids)].filter((id) => id !== from).sort((a, b) => rank(a) - rank(b));
  const out = side(edges.filter((e) => e.source === from).map((e) => e.target));
  const inc = side(edges.filter((e) => e.target === from).map((e) => e.source));
  const all = [...out, ...inc.filter((id) => !out.includes(id))];
  return all.find((id) => id !== cameFrom) ?? all[0] ?? null;
}
