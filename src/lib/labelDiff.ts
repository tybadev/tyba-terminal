import type { SessionId } from "./ipc";

/** Só o que mudou desde o último envio; esquece as sessões que saíram. */
export function changedLabels<K = SessionId>(
  next: Map<K, string>,
  sent: Map<K, string>,
): [K, string][] {
  for (const id of [...sent.keys()]) if (!next.has(id)) sent.delete(id);
  const changed: [K, string][] = [];
  for (const [id, label] of next) {
    if (sent.get(id) === label) continue;
    sent.set(id, label);
    changed.push([id, label]);
  }
  return changed;
}
