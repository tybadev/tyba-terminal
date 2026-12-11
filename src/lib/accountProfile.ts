// Perfis (contas separadas): espelho tipado do contrato core ↔ tela da
// tech-spec (`features/perfis/tech-spec.md`, "Contrato core ↔ tela"). O core
// (`src-tauri/src/account_profile/`) é dono de tudo: resolução por pasta, env,
// estado das contas. Aqui só tipos, comandos e o evento.
//
// Não confundir com `profile` do build de dev (`src-tauri/src/profile.rs`).

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type { Session } from "./ipc";

/** As seis cores do quadro (`ProfileColor` no core, em minúsculas). */
export type ProfileColor = "blue" | "green" | "amber" | "red" | "violet" | "cyan";

/** Como o git do perfil fala com o GitHub (`GitAccess::HttpsGh | Ssh`). */
export type GitAccess = "https_gh" | "ssh";

/** As contas que têm Entrar/Sair. A identidade do git é lida do perfil. */
export type ProfileAccount = "claude" | "codex" | "gh";

/** O perfil como a tela o vê: sem o valor das variáveis, nunca. */
export interface AccountProfileView {
  id: string;
  name: string;
  color: ProfileColor;
  /** Os padrões como o dono digitou: "~/acme/*", "~/clients/acme-*". */
  folders: string[];
  git_access: GitAccess;
  git_name: string | null;
  git_email: string | null;
  vars: { name: string; has_value: boolean }[];
  /** A pasta do perfil, com `~` ("~/.tyba/profiles/acme"). */
  dir: string;
}

/**
 * O que a tela manda gravar. Sem `id` cria; com `id` atualiza.
 *
 * `vars`: a tela nunca conhece o valor de uma variável gravada. `value: null`
 * mantém o valor que o core já tem; ausente da lista = removida.
 */
export interface AccountProfileInput {
  id?: string;
  name: string;
  color: ProfileColor;
  folders: string[];
  git_access: GitAccess;
  git_name: string | null;
  git_email: string | null;
  vars: { name: string; value: string | null }[];
}

/** `unknown`: o core não conseguiu conferir (offline, passou do teto). */
export type AccountState = "in" | "out" | "missing" | "unknown";

export interface AccountStateView {
  state: AccountState;
  who: string | null;
}

export interface AccountStatus {
  claude: AccountStateView;
  codex: AccountStateView;
  gh: AccountStateView;
  git: AccountStateView;
}

/** O perfil numa sessão ou numa pasta do ⌘T. */
export interface ProfileRef {
  id: string;
  name: string;
  color: ProfileColor;
}

export const listAccountProfiles = () => invoke<AccountProfileView[]>("list_account_profiles");

export const saveAccountProfile = (input: AccountProfileInput) =>
  invoke<AccountProfileView>("save_account_profile", { input });

export const deleteAccountProfile = (id: string) => invoke<void>("delete_account_profile", { id });

export const accountProfileStatus = (id: string) =>
  invoke<AccountStatus>("account_profile_status", { id });

export const accountProfileLogin = (id: string, account: ProfileAccount) =>
  invoke<Session>("account_profile_login", { id, account });

export const accountProfileLogout = (id: string, account: ProfileAccount) =>
  invoke<void>("account_profile_logout", { id, account });

export const accountProfilePublicKey = (id: string) =>
  invoke<string | null>("account_profile_public_key", { id });

/** O perfil que cada pasta pega, na mesma ordem (`null`: nenhum). */
export const resolveAccountProfiles = (paths: string[]) =>
  invoke<(ProfileRef | null)[]>("resolve_account_profiles", { paths });

/** A lista de perfis mudou. Sem payload: quem escuta relê. */
export const EVENT_ACCOUNT_PROFILES_CHANGED = "account_profiles_changed";

export const onAccountProfilesChanged = (handler: () => void): Promise<UnlistenFn> =>
  listen(EVENT_ACCOUNT_PROFILES_CHANGED, () => handler());
