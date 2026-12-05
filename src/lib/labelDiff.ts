import type { SessionId } from "./ipc";

/** Só o que mudou desde o último envio; esquece as sessões que saíram. */
export function changedLabels(
  next: Map<SessionId, string>,
  sent: Map<SessionId, string>,
): [SessionId, string][] {
  for (const id of [...sent.keys()]) if (!next.has(id)) sent.delete(id);
  const changed: [SessionId, string][] = [];
  for (const [id, label] of next) {
    if (sent.get(id) === label) continue;
    sent.set(id, label);
    changed.push([id, label]);
  }
  return changed;
}
