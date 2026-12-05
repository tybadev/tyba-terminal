/**
 * A consulta `hello_list` de cada Host (gate C3 do R2): o ⌘T e a paleta
 * abrem muitas vezes, e cada abertura pedia a lista de novo, por rede. Aqui
 * só se junta o pedido em voo e se reusa a resposta — inclusive a falha —
 * por `ttlMs`. Nenhum estado de sessão: a lista é a do core, como veio.
 */
export function createHelloCache<T>(
  fetch: (hostId: string) => Promise<T>,
  ttlMs: number,
  now: () => number = Date.now,
): (hostId: string) => Promise<T> {
  const entries = new Map<string, { at: number; value: Promise<T> }>();
  return (hostId) => {
    const hit = entries.get(hostId);
    if (hit && now() - hit.at < ttlMs) return hit.value;
    const value = fetch(hostId);
    const entry = { at: now(), value };
    entries.set(hostId, entry);
    // O prazo conta de quando a resposta chega: um pedido lento não sai
    // vencido.
    const settle = () => {
      if (entries.get(hostId) === entry) entry.at = now();
    };
    value.then(settle, settle);
    return value;
  };
}
