// Perfis: só apresentação (rótulo, tom, contagem). Regra de perfil — qual
// pasta pega qual perfil, env — mora no core; nada disso aqui.

import type {
  AccountProfileInput,
  AccountProfileView,
  AccountStateView,
  AccountStatus,
  ProfileAccount,
  ProfileColor,
  ProfileRef,
} from "./accountProfile";

/** As seis cores do quadro, na ordem do seletor do Novo perfil. */
export const PROFILE_COLORS: ProfileColor[] = ["blue", "green", "amber", "red", "violet", "cyan"];

/** O preenchimento da cor: o `-fill` do tema quando existe (verde, âmbar,
 *  vermelho), senão a cor pura. */
export function profileFill(color: ProfileColor): string {
  return `var(--tyba-${color}-fill, var(--tyba-${color}))`;
}

export type AccountRowKind = ProfileAccount | "git";

export interface AccountRow {
  labelKey: string;
  tone: "green" | "amber" | "faint";
  hollow: boolean;
  /** O botão da direita: Entrar, Sair, Editar (identidade do git), Conferir
   *  de novo (estado desconhecido) ou nenhum. */
  action: "login" | "logout" | "edit" | "recheck" | null;
}

/** A linha de uma conta na tabela do perfil (quadro P1). */
export function accountRow(kind: AccountRowKind, view: AccountStateView): AccountRow {
  // Não conferido: nunca "Entrar" — a pessoa pode já estar logada.
  if (view.state === "unknown") {
    return { labelKey: "profileAccountUnknown", tone: "amber", hollow: true, action: "recheck" };
  }
  if (kind === "git") {
    return view.state === "in"
      ? { labelKey: "profileGitSet", tone: "green", hollow: false, action: "edit" }
      : { labelKey: "profileGitUnset", tone: "amber", hollow: true, action: "edit" };
  }
  switch (view.state) {
    case "in":
      return { labelKey: "profileAccountIn", tone: "green", hollow: false, action: "logout" };
    case "out":
      return { labelKey: "profileAccountOut", tone: "amber", hollow: true, action: "login" };
    default:
      return { labelKey: "profileAccountMissing", tone: "faint", hollow: true, action: null };
  }
}

/** "3 de 4 contas" na linha do perfil: quantas entraram, das quatro. */
export function accountsSummary(status: AccountStatus): {
  count: number;
  total: number;
  tone: "green" | "amber";
  hollow: boolean;
} {
  const all = [status.claude, status.codex, status.gh, status.git];
  const count = all.filter((a) => a.state === "in").length;
  return count === 0
    ? { count, total: all.length, tone: "amber", hollow: true }
    : { count, total: all.length, tone: "green", hollow: false };
}

/** Quem, na coluna "Quem": o que o core leu, ou "Nome · e-mail" do git. */
export function accountWho(
  kind: AccountRowKind,
  view: AccountStateView,
  git: { name: string | null; email: string | null },
): string {
  if (view.who) return view.who;
  if (kind === "git") {
    const parts = [git.name, git.email].filter(Boolean);
    if (parts.length) return parts.join(" · ");
  }
  return "—";
}

/** A pasta onde "Nova sessão neste perfil" abre: a primeira do perfil, sem o
 *  curinga ("~/acme/*" → "~/acme"; "~/clients/acme-*" → "~/clients"). Sem
 *  pasta, `null` (a pasta pessoal). Quem decide o perfil da sessão é o core. */
export function profileStartDir(folders: string[]): string | null {
  const first = folders.find((f) => f.trim());
  if (!first) return null;
  const parts = first.trim().replace(/\/+$/, "").split("/");
  if (parts.length > 1 && parts[parts.length - 1].includes("*")) parts.pop();
  return parts.join("/") || "/";
}

/** O perfil de um conjunto de sessões (aba, workspace): o da primeira que
 *  tem, na ordem dada — o pane em foco primeiro, quando o chamador sabe. */
export function firstProfile(
  ids: Iterable<string>,
  byId: { get(id: string): { profile?: ProfileRef | null } | undefined },
): ProfileRef | null {
  for (const id of ids) {
    const p = byId.get(id)?.profile;
    if (p) return p;
  }
  return null;
}

/** O que gravar a partir do perfil como a tela o vê, com a mudança por cima.
 *  As variáveis vão só pelo nome (`value: null` mantém o valor que o core
 *  tem); `setVar` grava uma com valor, `dropVar` tira uma. */
export function profileInput(
  view: AccountProfileView,
  patch: Partial<Omit<AccountProfileInput, "id" | "vars">> = {},
  vars: { setVar?: { name: string; value: string }; dropVar?: string } = {},
): AccountProfileInput {
  const kept = view.vars
    .filter((v) => v.name !== vars.dropVar && v.name !== vars.setVar?.name)
    .map((v) => ({ name: v.name, value: null as string | null }));
  return {
    id: view.id,
    name: view.name,
    color: view.color,
    folders: view.folders,
    git_access: view.git_access,
    git_name: view.git_name,
    git_email: view.git_email,
    ...patch,
    vars: vars.setVar ? [...kept, vars.setVar] : kept,
  };
}

/** O nome curto da conta na aba de login ("Entrar · Claude"). */
export function loginAccountKey(account: string): string {
  return account === "claude" ? "profileLoginClaude" : account === "codex" ? "profileLoginCodex" : "profileLoginGh";
}
