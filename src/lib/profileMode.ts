// Perfil na sessão (quadro PerfilNaSessao): só apresentação do modo que o core
// manda em `Session.profile_mode` e do perfil efetivo em `Session.profile`.
// Qual perfil a pasta pega, reabrir o shell, decidir se pergunta: tudo no core.

import type { ProfileColor, ProfileRef } from "./accountProfile";
import { leafSessions, paneSession, type ProfileMode, type Session, type Workspace } from "./ipc";

export const AUTO_MODE: ProfileMode = { mode: "auto" };

/** O que a aba, a lateral e o menu mostram de uma sessão:
 *  - `auto`: segue a pasta; `profile` é o efetivo (ou nenhum).
 *  - `pinned`: fixada num perfil que existe.
 *  - `default`: fixada no Padrão (sem perfil).
 *  - `gone`: fixada num perfil que foi removido; vale o Padrão. */
export type SessionProfileView =
  | { kind: "auto"; profile: ProfileRef | null }
  | { kind: "pinned"; profile: ProfileRef }
  | { kind: "default" }
  | { kind: "gone" };

/** `profiles` nulo: a lista ainda não chegou — sem ela não se diz "removido". */
export function sessionProfileView(
  session: Pick<Session, "profile" | "profile_mode">,
  profiles: readonly ProfileRef[] | null,
): SessionProfileView {
  const mode = session.profile_mode ?? AUTO_MODE;
  if (mode.mode === "auto") return { kind: "auto", profile: session.profile ?? null };
  if (mode.id === null) return { kind: "default" };
  const known = profiles?.find((p) => p.id === mode.id);
  if (known) return { kind: "pinned", profile: { id: known.id, name: known.name, color: known.color } };
  if (profiles === null && session.profile) return { kind: "pinned", profile: session.profile };
  return { kind: "gone" };
}

/** O item com o visto no menu: "auto", o id do perfil fixado, ou "none"
 *  (Padrão). Perfil removido: nenhum. */
export function checkedChoice(view: SessionProfileView): string | null {
  switch (view.kind) {
    case "auto":
      return "auto";
    case "pinned":
      return view.profile.id;
    case "default":
      return "none";
    default:
      return null;
  }
}

/** O modo que cada item do menu pede. */
export function choiceMode(choice: string): ProfileMode {
  if (choice === "auto") return AUTO_MODE;
  return { mode: "manual", id: choice === "none" ? null : choice };
}

export function sameMode(a: ProfileMode | undefined, b: ProfileMode): boolean {
  const x = a ?? AUTO_MODE;
  if (x.mode !== b.mode) return false;
  return x.mode === "auto" || (b.mode === "manual" && x.id === b.id);
}

/** A marca de uma pasta no ⌘T, dado o perfil escolhido no seletor:
 *  - Automático: o perfil da pasta como hoje; `none` só onde pede "sem perfil".
 *  - Um perfil fixado: ele, com o pino, em toda pasta (é onde a sessão nasce).
 *  - Padrão fixado: a etiqueta neutra "Padrão" com o pino. */
export type FolderMark =
  | { kind: "profile"; profile: ProfileRef; pinned: boolean }
  | { kind: "default" }
  | { kind: "none" }
  | null;

export function folderMark(
  pick: ProfileMode,
  folder: ProfileRef | null | undefined,
  profiles: readonly ProfileRef[],
  saysNone = false,
): FolderMark {
  if (pick.mode === "manual") {
    if (pick.id === null) return { kind: "default" };
    const p = profiles.find((x) => x.id === pick.id);
    return p ? { kind: "profile", profile: { id: p.id, name: p.name, color: p.color }, pinned: true } : null;
  }
  if (folder) return { kind: "profile", profile: folder, pinned: false };
  return saysNone && folder === null ? { kind: "none" } : null;
}

/** A sessão que o ponto da aba representa: a do pane em foco primeiro; entre
 *  as outras, a primeira com algo a mostrar (perfil ou modo fixo). */
export function tabProfileSession<S extends Pick<Session, "profile" | "profile_mode">>(
  ids: readonly string[],
  byId: { get(id: string): S | undefined },
): { id: string; session: S } | null {
  let first: { id: string; session: S } | null = null;
  for (const id of ids) {
    const session = byId.get(id);
    if (!session) continue;
    first ??= { id, session };
    if (session.profile || (session.profile_mode && session.profile_mode.mode !== "auto")) {
      return { id, session };
    }
  }
  return first;
}

/** A sessão cujo perfil o cartão da lateral mostra: o pane em foco da aba
 *  ativa — a mesma aba de onde vêm a pasta e a branch do cartão. Outra aba
 *  com perfil não empresta o dela; sem pane em foco, a primeira folha. */
export function workspaceProfileSession<S>(
  w: Pick<Workspace, "tabs" | "active_tab">,
  byId: { get(id: string): S | undefined },
): { id: string; session: S } | null {
  const tab = w.tabs.find((tb) => tb.id === w.active_tab) ?? w.tabs[0];
  if (!tab?.root) return null;
  const id = (tab.active_pane ? paneSession(tab.root, tab.active_pane) : null) ?? leafSessions(tab.root)[0];
  const session = id === undefined ? undefined : byId.get(id);
  return session ? { id: id!, session } : null;
}

/** A sessão cujo perfil o menu da aba troca: só o pane em foco (o primeiro
 *  de `ids`), e só se ele for shell local. Aba de agente, SSH, remota ou de
 *  container não tem menu: o core recusaria a troca. */
export function tabProfileMenuSession<S extends Pick<Session, "kind">>(
  ids: readonly string[],
  byId: { get(id: string): S | undefined },
): { id: string; session: S } | null {
  const id = ids[0];
  const session = id === undefined ? undefined : byId.get(id);
  return session && session.kind.type === "shell" ? { id: id!, session } : null;
}

/** Chave do "Dispensar" da faixa do shell sem integração: aquela pasta,
 *  naquele pane. Outra pasta mostra de novo. */
export function hintKey(sessionId: string, cwd: string | null | undefined): string {
  return `${sessionId}\u0000${cwd ?? ""}`;
}

const AGENT_HINT = "agent:";

/** Chave do "Dispensar" do aviso de conta diferente da pasta: aquele perfil,
 *  naquele pane. */
export function agentHintKey(sessionId: string, profileId: string): string {
  return hintKey(sessionId, `${AGENT_HINT}${profileId}`);
}

/** O que o cartão do aviso de conta mostra, se houver: os dois lados do
 *  `agent_profile_hint` do core (`runsIn` nulo = Padrão), com o perfil da
 *  pasta ainda na lista e não dispensado. */
export function agentAccountNotice(
  session: Pick<Session, "id" | "agent_profile_hint">,
  profiles: readonly ProfileRef[],
  dismissed: ReadonlySet<string>,
): { folderId: string; runsIn: { name: string; color: ProfileColor } | null; folderOf: { name: string; color: ProfileColor } } | null {
  const hint = session.agent_profile_hint;
  const folder = hint ? profiles.find((x) => x.id === hint.id) : null;
  if (!hint || !folder || dismissed.has(agentHintKey(session.id, folder.id))) return null;
  const own = hint.runs_in ? profiles.find((x) => x.id === hint.runs_in) : null;
  return {
    folderId: folder.id,
    runsIn: own ? { name: own.name, color: own.color } : null,
    folderOf: { name: folder.name, color: folder.color },
  };
}

/** O aviso de conta saiu no core (o agente saiu, ou saiu da pasta): a
 *  dispensa daquele pane cai, e outro agente ali mostra de novo. Devolve a
 *  MESMA referência quando nada muda. */
export function withoutStaleAgentDismissals(
  dismissed: ReadonlySet<string>,
  sessions: readonly Pick<Session, "id" | "agent_profile_hint">[],
): ReadonlySet<string> {
  if (dismissed.size === 0) return dismissed;
  const noticed = new Set(sessions.filter((s) => s.agent_profile_hint).map((s) => s.id));
  const kept = [...dismissed].filter((key) => {
    const [sessionId, rest] = key.split("\u0000");
    return !rest?.startsWith(AGENT_HINT) || noticed.has(sessionId);
  });
  return kept.length === dismissed.size ? dismissed : new Set(kept);
}

/** O perfil que a faixa oferece, se houver: o `profile_hint` do core, ainda
 *  na lista de perfis e não dispensado para esta pasta. */
export function profileHint(
  session: Pick<Session, "id" | "profile_hint">,
  cwd: string | null | undefined,
  profiles: readonly ProfileRef[],
  dismissed: ReadonlySet<string>,
): ProfileRef | null {
  // A dica do Padrão (pasta sem perfil) não tem faixa no quadro: só a de perfil.
  const hint = session.profile_hint;
  const id = hint && "id" in hint ? hint.id : null;
  if (!id || dismissed.has(hintKey(session.id, cwd))) return null;
  const p = profiles.find((x) => x.id === id);
  return p ? { id: p.id, name: p.name, color: p.color } : null;
}
