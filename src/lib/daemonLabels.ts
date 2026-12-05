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

/** O nome da aba de cada sessão de terminal (aba de conteúdo fica de fora). */
export function sessionLabels(
  workspaces: { tabs: Tab[] }[],
  sessions: Map<SessionId, Session>,
  cwds: Record<string, SessionCwd>,
): Map<SessionId, string> {
  const labels = new Map<SessionId, string>();
  for (const workspace of workspaces) {
    for (const tab of workspace.tabs) {
      if (!tab.root || tab.view) continue;
      const label = tabLabel(tab, sessions, cwds);
      for (const id of leafSessions(tab.root)) labels.set(id, label);
    }
  }
  return labels;
}

export function useDaemonLabels(
  workspaces: { tabs: Tab[] }[],
  sessions: Session[],
  cwds: Record<string, SessionCwd>,
): void {
  const sent = useRef(new Map<SessionId, string>());
  useEffect(() => {
    const byId = new Map(sessions.map((s) => [s.id, s] as const));
    for (const [id, label] of changedLabels(sessionLabels(workspaces, byId, cwds), sent.current)) {
      // O nome é enfeite: falhar não avisa ninguém.
      void sessionSetLabel(id, label).catch(() => {});
    }
  }, [workspaces, sessions, cwds]);
}
