// O nome que cada aba mostra vai ao daemon que segura as sessões dela (v7,
// decisão 13 do R2): é por ele que um TYBA de outro computador lista as
// sessões de um host. Quem redige e confere o formato é o core.
import { useEffect, useRef } from "react";
import { tabLabel } from "../components/TabBar";
import {
  leafSessions,
  sessionSetLabel,
  type Session,
  type SessionCwd,
  type SessionId,
  type Tab,
} from "./ipc";
import { changedLabels } from "./labelDiff";

/** O nome de cada sessão de terminal como a aba o mostraria só com ela
 * (aba de conteúdo fica de fora). */
export function sessionLabels(
  workspaces: { tabs: Tab[] }[],
  sessions: Map<SessionId, Session>,
  cwds: Record<string, SessionCwd>,
): Map<SessionId, string> {
  const labels = new Map<SessionId, string>();
  for (const workspace of workspaces) {
    for (const tab of workspace.tabs) {
      if (!tab.root || tab.view) continue;
      // A pasta de cada sessão é a dela: numa aba dividida entre um painel
      // local e um do servidor, o nome da pasta local não vai para lá. O
      // título dado à aba (`tyba rename -t`, config de lançamento) vai a
      // todos os painéis dela: é nome escolhido pelo dono, não pasta local,
      // e o core o redige antes de entregar ao daemon.
      for (const id of leafSessions(tab.root)) {
        const own = cwds[id];
        labels.set(id, tabLabel(tab, sessions, own ? { [id]: own } : {}));
      }
    }
  }
  return labels;
}

export function useDaemonLabels(
  workspaces: { tabs: Tab[] }[],
  sessions: Session[],
  cwds: Record<string, SessionCwd>,
  epochs: Map<SessionId, number>,
): void {
  const sent = useRef(new Map<string, string>());
  useEffect(() => {
    const byId = new Map(sessions.map((s) => [s.id, s] as const));
    // A época do pane entra na chave: o PTY novo no mesmo id (retomar o
    // agente) nasce com o título da sessão, e o nome da aba vai de novo.
    const keyed = new Map<string, string>();
    for (const [id, label] of sessionLabels(workspaces, byId, cwds)) {
      keyed.set(`${id}\u0000${epochs.get(id) ?? 0}`, label);
    }
    for (const [key, label] of changedLabels(keyed, sent.current)) {
      // O nome é enfeite: falhar não avisa ninguém.
      void sessionSetLabel(key.split("\u0000")[0], label).catch(() => {});
    }
  }, [workspaces, sessions, cwds, epochs]);
}
