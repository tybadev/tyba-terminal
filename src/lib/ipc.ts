// Camada IPC: espelho tipado dos commands do core Rust.
// Princípio #1 do CLAUDE.md: nenhuma lógica de sessão aqui —
// só serialização de intenções e subscrição de eventos.

import { invoke as rawInvoke } from "@tauri-apps/api/core";
import type { ShellBoot } from "./loading";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";

import type { MenuSpec } from "./appMenu";
import type { QueueState } from "./promptQueue";
import type { ProfileRef } from "./accountProfile";
import { errorCode, errorDetailLength } from "./errors";

// Modo diagnóstico: com ele ligado, o command que falha vai também ao log do
// core (`diagnostic_ipc_error`) — só o nome, o `code` do erro e o tamanho do
// detalhe, nunca o texto. Desligado, o `invoke` é o de sempre.
let reportIpcErrors = false;

function invoke<T>(...args: Parameters<typeof rawInvoke>): Promise<T> {
  const call = rawInvoke<T>(...args);
  if (!reportIpcErrors) return call;
  return call.catch((e: unknown) => {
    void rawInvoke("diagnostic_ipc_error", {
      command: args[0],
      code: errorCode(e),
      detailLen: errorDetailLength(e),
    }).catch(() => {});
    throw e;
  });
}

export type SessionId = string;

export type SessionKind =
  | { type: "shell" }
  | { type: "agent"; runner: AgentRunner }
  | { type: "ssh"; host_id: string }
  /** Sessão no daemon do TYBA de um host SSH (R2): o PTY mora lá. */
  | { type: "remote"; host_id: string }
  | { type: "container"; host_id: string | null; container_id: string };

export type AwaitingReason = "approval" | "reply" | "native_prompt";

export type SessionStatus =
  | { state: "running" }
  | { state: "awaiting_input"; hint: string | null; reason: AwaitingReason }
  | { state: "idle"; summary: string | null }
  | { state: "exited"; code: number }
  | { state: "failed"; reason: string };

export interface Worktree {
  path: string;
  branch: string;
  base_ref: string;
}

/** Fase do Cano (o `ssh` local) de uma SSH Session. Espelha `ConnectionState`. */
export type ConnectionState =
  | "live"
  | "connecting"
  | "reconnecting"
  | "dropped"
  | "failed";

/** Por que o Cano terminou antes do login. Espelha `ssh::classify::FailureReason`. */
export type FailureReason =
  | "auth_refused"
  | "host_key_changed"
  | "host_key_rejected"
  | "host_unresolved"
  | "no_route"
  | "unknown"
  /** Não é do `ssh`: o dono do aparelho do tailnet derrubou lá (gate do T7b). */
  | "dropped_by_owner";

/** `detail` é a última linha que o `ssh` deixou antes de morrer. */
export interface CanoFailure {
  reason: FailureReason;
  detail: string;
}

/**
 * A instalação do agente do TYBA que o connect de uma aba de host faz quando
 * ele falta (quadro S5). Espelha `RemoteInstall` do core; `detail` já
 * redigido, vazio quando não há texto do host.
 */
export type RemoteInstall =
  | { state: "installing" }
  | { state: "failed"; detail: string };

/** O que a tela sugere. Espelha `ObservedState` do core. */
export type ObservedState = "running" | "awaiting_input" | "idle";

/**
 * Agente deduzido da tela, em sessão que o TYBA não lançou — logo, sem gate,
 * sem inbox e sem jaula.
 *
 * Campo à parte de `status` de propósito: aquele carrega o que o agente disse
 * por hook, este o que o TYBA achou. `state: null` é **presença sem estado** —
 * há um agente ali e o sinal não diz o que ele faz.
 */
export interface ObservedAgent {
  agent: string;
  state: ObservedState | null;
  /**
   * Do que está esperando, quando o próprio programa diz (OSC 7501 `kind=`).
   * Ausente no palpite de tela. Espelha `ObservedWait` do core.
   */
  kind?: ObservedWait;
}

export type ObservedWait = "permission" | "question" | "auth";

/**
 * O agente de uma aba de host, pelo hook do servidor (SSH fase 2). Espelha
 * `RemoteAgent` do core: fato de hook, à parte do palpite de tela
 * (`observed`) e do status do processo (`status`). Só memória no core.
 */
export interface RemoteAgent {
  /** Os mesmos estados e motivos do local. */
  status: SessionStatus;
  /** A ferramenta do pedido de permissão aberto; só o nome. */
  tool_name: string | null;
  subagents_working: boolean;
  note: string | null;
  /** O turno acabou e o dono ainda não viu a aba ("concluído"). */
  unseen: boolean;
}

export interface Session {
  id: SessionId;
  kind: SessionKind;
  title: string;
  repo_root: string | null;
  worktree: Worktree | null;
  status: SessionStatus;
  attention: boolean;
  created_at: string;
  connection?: ConnectionState;
  /** Presente só com `connection === "failed"`. */
  connection_failure?: CanoFailure | null;
  /** Id da conversa nativa do agente, lido pelo core do transcript/rollout da
   * CLI. Presente = existe conversa a retomar; ausente = não há convite. */
  agent_conversation_id?: string | null;
  /** Nunca vem do banco: é derivado da tela de agora. */
  observed?: ObservedAgent | null;
  /** Só na aba de host com o claude aberto pelo TYBA: o estado que o hook
   * do servidor mandou. Nunca vem do banco. */
  remote_agent?: RemoteAgent | null;
  /** S5: só na aba de host, enquanto o connect instala o agente ou depois
   * de falhar. Nunca vem do banco. */
  remote_install?: RemoteInstall | null;
  /** Modelo ativo que o agente declarou no último hook do fio principal.
   * Só em memória no core: ausente depois de reiniciar o app. */
  agent_model?: string | null;
  /** Nota curta do que o agente faz além do status (ex.: "compactando
   * contexto"). Só em memória no core. */
  status_note?: string | null;
  /** A sessão está rodando só porque há subagente trabalhando (o turno do
   * orquestrador acabou). Decidido pelo core; só em memória. */
  subagents_working?: boolean;
  /** O que o `statusLine` do Claude reportou. Só memória no core. */
  agent_usage?: AgentUsage | null;
  /** Resumo do último turno que terminou. Continua enquanto o turno seguinte
   * roda; o core troca quando ele acaba. Só memória no core. */
  last_turn?: TurnDigest | null;
  /** Há um turno aberto: o prompt chegou e o resumo dele ainda não. Só
   * memória no core. */
  turn_open?: boolean;
  /** Quando o turno aberto começou (ms desde a época). Anda com
   * `turn_open`; o front só conta o tempo a partir dele. Só memória no core. */
  turn_started_at_ms?: number | null;
  /** O prompt do turno aberto, redigido e cortado pelo core. */
  turn_prompt?: string | null;
  /** O dono pausou o agente (SIGSTOP no core): desde quando. */
  paused_at_ms?: number | null;
  /** Quanto do turno aberto já ficou pausado, sem a pausa de agora. */
  paused_ms?: number;
  /** Desde quando a sessão espera o dono; ausente fora disso. */
  waiting_since_ms?: number | null;
  /** Shell restaurado com uma conversa do Claude que ainda dá para retomar.
   * Decidido pelo core no boot; só em memória. */
  shell_resume_offer?: boolean;
  /** Sobe quando o core reabre uma sessão encerrada no mesmo id (o "Abrir"
   * de uma de host desanexada). Só ela deixa a tela trocar o "encerrada"
   * pelo vivo. */
  epoch?: number;
  /** Perfis: o perfil efetivo da sessão (o que o env do processo tem agora).
   * Gravado no store. */
  profile?: ProfileRef | null;
  /** Perfis: como a sessão escolhe o perfil (Automático ou fixo). Gravado no
   * store; o split, o restore e o reabrir herdam o modo. */
  profile_mode?: ProfileMode;
  /** Perfis: o perfil que a pasta pediria quando difere do efetivo e a
   * sessão não troca sozinha (Automático sem o gancho do shell, como o fish).
   * `{ id }` para um perfil, `{ default: true }` para o Padrão, `null` sem
   * dica. Só em memória no core. */
  profile_hint?: { id: string } | { default: true } | null;
  /** Perfis: a conta que esta aba de login entra ("claude", "codex", "gh"). */
  login_for?: string | null;
}

/** Espelha `session::ProfileMode`. `manual` com `id: null` é o "Padrão":
 * fixo em nenhum perfil. */
export type ProfileMode = { mode: "auto" } | { mode: "manual"; id: string | null };

export interface RateWindow {
  pct: number;
  /** Epoch em segundos. */
  resets_at?: number | null;
}

/** Espelha `agent::usage::AgentUsage`: só números e o nome do modelo. */
export interface AgentUsage {
  model?: string | null;
  context_pct?: number | null;
  context_window_size?: number | null;
  tokens_in?: number | null;
  tokens_out?: number | null;
  cost_usd?: number | null;
  duration_ms?: number | null;
  lines_added?: number | null;
  lines_removed?: number | null;
  rate_5h?: RateWindow | null;
  rate_7d?: RateWindow | null;
}

export interface CreateSessionOpts {
  kind: SessionKind;
  title?: string;
  cwd?: string;
  cols: number;
  rows: number;
  worktree_task?: string;
  /** Agente na pasta de `cwd`, que já existe (review, conflitos), em vez de num
   * worktree novo. O claude sobe como o digitado: a permissão é do prompt
   * dele, e o TYBA só observa. */
  attach_existing?: boolean;
  /** Id do shell escolhido no picker (ver `listShells`). Ausente = default do OS. */
  shell?: string;
  /** Split de shell: o core abre no cwd vivo desta sessão (lido do kernel). */
  inherit_cwd_from?: SessionId;
  /** "Comando do agente" das Configurações, cru: o core divide em argv (sem
   * shell) e valida os argumentos. */
  agent_command?: string;
  /** Modo de perfil da sessão nova. Ausente: o da sessão de origem no split,
   * senão Automático. Perfil fixo que não existe: erro
   * `account_profile.not_found`. */
  profile_mode?: ProfileMode;
}

/** Um shell disponível para abrir uma sessão (ver `listShells`). */
export interface ShellOption {
  id: string;
  label: string;
  program: string;
  args: string[];
}

/** Pausa (SIGSTOP) ou retoma o agente da sessão. Só Unix. */
export const agentPause = (id: SessionId, paused: boolean) =>
  invoke<void>("agent_pause", { id, paused });

/** Encerra o turno do agente como o dono faria (Esc), sem matar a sessão. */
export const agentStopTurn = (id: SessionId) => invoke<void>("agent_stop_turn", { id });

export const listShells = () => invoke<ShellOption[]>("list_shells");

export interface SetupScriptInfo {
  path: string;
  content: string;
  hash: string;
  consent: boolean | null;
}

export interface WorktreeStatus {
  path: string;
  branch: string | null;
  dirty: boolean;
  ahead_of_head: number;
  managed: boolean;
  session_id: SessionId | null;
}

export interface WorktreeListing {
  root: string;
  worktrees: WorktreeStatus[];
}

export const worktreeList = (repoRoot: string) =>
  invoke<WorktreeListing>("worktree_list", { repoRoot });

export const worktreeRemove = (
  path: string,
  deleteBranch: boolean,
  force: boolean,
) => invoke<void>("worktree_remove", { path, deleteBranch, force });

export type FileStatus =
  | "added"
  | "modified"
  | "deleted"
  | "renamed"
  | "copied"
  | "type_changed"
  | "unmerged"
  | "other";

export interface FileDiff {
  path: string;
  old_path: string | null;
  status: FileStatus;
  insertions: number | null;
  deletions: number | null;
}

/** Espelha `agent::turn::TurnCounts`: o que do resumo do turno vai para o
 * histórico de notificações. Só números. */
export interface TurnCounts {
  seq: number;
  /** `null`: o turno não foi medido (sem git, ou o snapshot falhou). */
  files: number | null;
  insertions: number;
  deletions: number;
  duration_ms: number;
  cost_usd: number | null;
}

/** Espelha `agent::turn::TurnDigest`: o que mudou na pasta entre o prompt e o
 * fim do turno. Só caminhos e contagens, nunca conteúdo. */
export interface TurnDigest {
  /** Ordem dos turnos da sessão; o core nunca troca um resumo por outro de
   * `seq` menor. */
  seq: number;
  outcome: "completed" | "failed" | "interrupted";
  /** Motivo da falha, só com `outcome === "failed"`. */
  failure: string | null;
  started_at_ms: number;
  ended_at_ms: number;
  duration_ms: number;
  /** Redigido e cortado pelo core. */
  prompt: string | null;
  /** `no_repo`: a pasta não é um repositório git. `unavailable`: é, mas o
   * snapshot falhou ou estourou o teto. Nos dois só há duração e custo. */
  diff: "ok" | "no_repo" | "unavailable";
  /** Ordenada por caminho e cortada pelo core (200); `files_total` é o
   * número real. */
  files: FileDiff[];
  files_total: number;
  /** Totais de todos os arquivos, não só dos listados. */
  insertions: number;
  deletions: number;
  commits: number;
  /** Custo e tokens do turno; `null` quando o agente não reporta uso. O core
   * reemite o resumo quando o custo do fim do turno chega. */
  cost_usd: number | null;
  tokens: number | null;
}

export interface CommitInfo {
  sha: string;
  subject: string;
  authored_at: string;
}

export interface SessionDiff {
  root: string;
  base_ref: string;
  commits: CommitInfo[];
  files: FileDiff[];
  staged_files: FileDiff[];
  unstaged_files: FileDiff[];
  /** Quais de `unstaged_files` são untracked (`ls-files --others`). */
  untracked: string[];
  /** `commits` parou no teto do core: o range tem mais. */
  commits_truncated: boolean;
}

export type DiffScope = "committed" | "staged" | "unstaged";

export type ConflictOperation = "merge" | "rebase" | "cherry_pick";

export interface ConflictFile {
  path: string;
  kind: string;
}

export interface ConflictState {
  root: string;
  operation: ConflictOperation;
  ours: string | null;
  theirs: string | null;
  files: ConflictFile[];
}

export const sessionConflicts = (id: SessionId) =>
  invoke<ConflictState | null>("session_conflicts", { id });

export const sessionConflictChoose = (
  id: SessionId,
  path: string,
  side: "ours" | "theirs",
) => invoke<void>("session_conflict_choose", { id, path, side });

export const sessionConflictMarkResolved = (id: SessionId, path: string) =>
  invoke<void>("session_conflict_mark_resolved", { id, path });

export const sessionCheckout = (
  id: SessionId,
  branch: string,
  isRemote: boolean,
) => invoke<void>("session_checkout", { id, branch, isRemote });

export const suggestCommitMessage = (
  id: SessionId,
  agent: string,
  lang: string,
) => invoke<string>("suggest_commit_message", { id, agent, lang });

export interface DiffLine {
  kind: "context" | "add" | "del";
  text: string;
}

export interface Hunk {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  header: string;
  lines: DiffLine[];
}

export interface FileHunks {
  binary: boolean;
  hunks: Hunk[];
}

export const openDiffTab = (id: SessionId) =>
  invoke<void>("open_diff_tab", { id });

/** Painel Git da sessão no slot lateral único (`side_view = "git:<id>"`). */
export const openGitPanel = (id: SessionId) =>
  invoke<void>("open_git_panel", { id });

/** Painel Histórico da sessão no slot lateral único (`side_view = "history:<id>"`). */
export const openHistoryPanel = (id: SessionId) =>
  invoke<void>("open_history_panel", { id });

/** Uma execução gravada (espelha `history::HistoryRun`). */
export interface HistoryRun {
  command: string;
  cwd: string | null;
  exit_code: number | null;
  started_at_ms: number;
  duration_ms: number | null;
}

/** Execuções mais recentes primeiro; `repo` amplia da sessão para o repo dela. */
export const historyRuns = (
  sessionId: SessionId,
  repo: boolean,
  query: string,
  limit: number,
) => invoke<HistoryRun[]>("history_runs", { sessionId, repo, query, limit });

/** Painel Docker da sessão no slot lateral único (`side_view = "docker:<id>"`). */
export const openDockerPanel = (id: SessionId) =>
  invoke<void>("open_docker_panel", { id });

export interface SessionGitStatus {
  root: string;
  branch: string | null;
  dirty: boolean;
}

export const sessionGitStatus = (id: SessionId) =>
  invoke<SessionGitStatus | null>("session_git_status", { id });

export const worktreeStage = (id: SessionId, paths: string[]) =>
  invoke<void>("worktree_stage", { id, paths });

export const worktreeUnstage = (id: SessionId, paths: string[]) =>
  invoke<void>("worktree_unstage", { id, paths });

export const worktreeDiscard = (id: SessionId, paths: string[]) =>
  invoke<void>("worktree_discard", { id, paths });

export const worktreeCommit = (id: SessionId, message: string) =>
  invoke<void>("worktree_commit", { id, message });

/** Amend do último commit. O core recusa se o HEAD já está no upstream
 *  (reescrever história publicada). */
export const worktreeCommitAmend = (id: SessionId, message: string) =>
  invoke<void>("worktree_commit_amend", { id, message });

/** `git pull --ff-only`; devolve quantos commits entraram (0 = já em dia). */
export const worktreePull = (id: SessionId) =>
  invoke<number>("worktree_pull", { id });

export type HunkAction = "stage" | "unstage" | "discard";

/**
 * Age num trecho só. `hunkIndex` e `header` vêm do `sessionDiffHunks` do
 * mesmo `scope`; o core recalcula o diff e recusa se o trecho mudou
 * (`header` diferente). stage/discard valem para "unstaged"; unstage para "staged".
 */
export const worktreeHunkAction = (
  id: SessionId,
  path: string,
  scope: DiffScope,
  hunkIndex: number,
  header: string,
  action: HunkAction,
) => invoke<void>("worktree_hunk_action", { id, path, scope, hunkIndex, header, action });

/** Cria branch apontando para `at` (sha); não troca de branch. */
export const repoBranchCreate = (id: SessionId, name: string, at: string) =>
  invoke<void>("repo_branch_create", { id, name, at });

export const worktreePush = (id: SessionId) =>
  invoke<string>("worktree_push", { id });

export const openWorktreeFile = (
  id: SessionId,
  path: string,
  editor?: string,
) => invoke<void>("open_worktree_file", { id, path, editor: editor ?? null });

export const sessionDiff = (id: SessionId) =>
  invoke<SessionDiff>("session_diff", { id });

export const sessionDiffHunks = (
  id: SessionId,
  path: string,
  scope: DiffScope,
  oldPath?: string | null,
) =>
  invoke<FileHunks>("session_diff_hunks", {
    id,
    path,
    scope,
    oldPath: oldPath ?? null,
  });

export interface BranchInfo {
  name: string;
  is_current: boolean;
  is_remote: boolean;
  subject: string;
  committed_at: string;
}

export interface BranchList {
  branches: BranchInfo[];
  truncated: number;
}

export const sessionBranches = (id: SessionId) =>
  invoke<BranchList>("session_branches", { id });

export const sessionFetch = (id: SessionId) =>
  invoke<void>("session_fetch", { id });

export const sessionBranchDiff = (id: SessionId, branch: string) =>
  invoke<SessionDiff>("session_branch_diff", { id, branch });

/** "Ver diff do turno": todos os arquivos do turno `seq`, só enquanto ele for
 * o último que fechou. */
export const sessionTurnDiff = (id: SessionId, seq: number) =>
  invoke<FileDiff[]>("session_turn_diff", { id, seq });

export const sessionTurnHunks = (
  id: SessionId,
  seq: number,
  path: string,
  oldPath?: string | null,
) =>
  invoke<FileHunks>("session_turn_hunks", { id, seq, path, oldPath: oldPath ?? null });

export const sessionBranchHunks = (
  id: SessionId,
  branch: string,
  path: string,
  oldPath?: string | null,
) =>
  invoke<FileHunks>("session_branch_hunks", {
    id,
    branch,
    path,
    oldPath: oldPath ?? null,
  });

export type MergeStrategy = "squash" | "merge_commit";

export interface MergePreview {
  base_branch: string;
  source_branch: string;
  commits: number;
  files_changed: number;
  conflicts: string[];
  base_dirty: boolean;
}

export const worktreeMergePreview = (id: SessionId) =>
  invoke<MergePreview>("worktree_merge_preview", { id });

export const worktreeMergeMaterialize = (id: SessionId) =>
  invoke<void>("worktree_merge_materialize", { id });

export const worktreeMergeIntoBase = (
  id: SessionId,
  strategy: MergeStrategy,
  message?: string,
) =>
  invoke<string>("worktree_merge_into_base", {
    id,
    strategy,
    message: message?.trim() ? message.trim() : null,
  });

export type ForgeKind = "github" | "gitlab";

export interface ForgeStatus {
  kind: ForgeKind;
  cli: string;
  installed: boolean;
  authenticated: boolean;
  web_create_url: string | null;
}

export interface CheckRun {
  name: string;
  status: string;
  conclusion: string | null;
}

export interface PullRequest {
  number: number;
  title: string;
  url: string;
  state: string;
  checks: CheckRun[];
}

export interface ForgeReviewComment {
  id: string;
  author: string;
  body: string;
  path: string | null;
  line: number | null;
  url: string | null;
}

export const forgeStatus = (id: SessionId) =>
  invoke<ForgeStatus | null>("forge_status", { id });

export const forgePrForSession = (id: SessionId) =>
  invoke<PullRequest | null>("forge_pr_for_session", { id });

export const forgePrList = (id: SessionId) =>
  invoke<PullRequest[]>("forge_pr_list", { id });

// --- PRs ricos (git completo, fatias 3–4: só leitura) ----------------------
// Todo texto que vem da forja (título, corpo, comentário, nome) é entrada não
// confiável: a UI renderiza como texto, nunca como HTML.

export type PrFilter = "open" | "mine" | "review" | "closed";
export type PrState = "open" | "draft" | "merged" | "closed";
export type PrReviewDecision = "approved" | "changes_requested" | "review_required";
export type PrCheckStatus = "success" | "failure" | "pending" | "skipped";

export interface PrCiSummary {
  passed: number;
  failed: number;
  pending: number;
  total: number;
}

/** Sessão do TYBA que trabalha na branch do PR (worktree com a mesma branch). */
export interface PrSessionLink {
  session: SessionId;
  title: string;
  /** "claude" | "codex" quando a sessão é de agente; `null` se é shell. */
  agent: string | null;
}

export interface PrListItem {
  number: number;
  title: string;
  url: string;
  state: PrState;
  author: string;
  author_name: string | null;
  head: string;
  base: string;
  updated_at: string;
  merged_at: string | null;
  merged_by: string | null;
  ci: PrCiSummary;
  review: PrReviewDecision | null;
  approvals: number;
  /** Alguém pediu revisão do usuário logado no `gh`. */
  review_requested: boolean;
  comments: number;
  additions: number;
  deletions: number;
  /** PR vindo de fork (`isCrossRepository`): nunca ligado a sessão. */
  cross_repo: boolean;
  session: PrSessionLink | null;
}

export interface PrPage {
  /** Itens do filtro pedido; em "open", rascunhos inclusos. */
  items: PrListItem[];
  /** Mesclados recentemente (até 5); só vem no filtro "open". */
  recent_merged: PrListItem[];
  counts: { open: number; mine: number; review: number; draft: number };
  /** A lista bateu no `limit` pedido: há mais PRs (a UI oferece "carregar mais"
   *  e mostra as contagens como "N+"). */
  capped: boolean;
  /** `owner/repo`. */
  repo: string;
  forge: ForgeKind;
  /** ISO; quando o core buscou (o cache pode devolver algo de antes). */
  fetched_at: string;
  /** Limite da API baixo: a revalidação automática parou até `reset_at`. */
  rate_limit: ForgeRateLimit | null;
}

/** Balde de limite da API do GitHub (`core` = REST, `graphql`). */
export interface ForgeRateLimit {
  resource: string;
  /** `0` = limite desconhecido (erro de limite sem os cabeçalhos). */
  limit: number;
  remaining: number;
  /** ISO (UTC). */
  reset_at: string;
}

/**
 * Revalidação em segundo plano (stale-while-revalidate) achou dado novo:
 * quem mostra `repo` relê pelo cache (`fresh: false`). `number` nulo é a
 * lista; com número, o detalhe daquele PR.
 */
export interface ForgeChange {
  repo: string;
  number: number | null;
}

export const EVENT_FORGE_CHANGED = "forge://changed";

export const onForgeChanged = (handler: (change: ForgeChange) => void): Promise<UnlistenFn> =>
  listen<ForgeChange>(EVENT_FORGE_CHANGED, (e) => handler(e.payload));

export interface PrCommit {
  sha: string;
  subject: string;
  author: string;
  authored_at: string;
}

export interface PrFile {
  path: string;
  additions: number;
  deletions: number;
}

export interface PrCheck {
  name: string;
  /** Nome do workflow (GitHub Actions) quando houver. */
  workflow: string | null;
  status: PrCheckStatus;
  started_at: string | null;
  completed_at: string | null;
  url: string | null;
}

export interface PrReview {
  author: string;
  /** Nome do perfil (só usuário tem): as iniciais do avatar. */
  author_name: string | null;
  state: "approved" | "changes_requested" | "commented" | "dismissed" | "pending";
  submitted_at: string | null;
  body: string;
  commit: string | null;
}

export interface PrThreadComment {
  author: string;
  body: string;
  created_at: string;
}

/** Comentário em linha (thread de revisão), com o trecho do diff. */
export interface PrThread {
  path: string;
  line: number | null;
  diff_hunk: string;
  comments: PrThreadComment[];
}

export interface PrDetail {
  number: number;
  title: string;
  url: string;
  state: PrState;
  author: string;
  /** Nome do perfil do autor (só usuário tem): as iniciais do avatar. */
  author_name: string | null;
  head: string;
  base: string;
  /** SHA do head quando o core buscou: o merge e a revisão só valem para ele. */
  head_sha: string;
  created_at: string;
  body: string;
  additions: number;
  deletions: number;
  changed_files: number;
  /** Total de commits do PR; `commits` pode trazer só os 100 últimos. */
  commits_total: number;
  commits: PrCommit[];
  files: PrFile[];
  checks: PrCheck[];
  reviews: PrReview[];
  /** Revisores pedidos que ainda não revisaram. */
  pending_reviewers: string[];
  threads: PrThread[];
  /** Comentários gerais da conversa (não em linha). */
  comments: PrThreadComment[];
  review: PrReviewDecision | null;
  mergeable: "mergeable" | "conflicting" | "unknown";
  /** `mergeStateStatus` do GitHub em minúsculas: clean, behind, blocked, dirty… */
  merge_state: string;
  /** PR vindo de fork (`isCrossRepository`): código de terceiros. */
  cross_repo: boolean;
  session: PrSessionLink | null;
  /**
   * O core trouxe no máximo 100 commits/checks/threads/comentários/revisões/
   * arquivos e o PR tem mais.
   */
  truncated: boolean;
  /** Ver `PrPage.rate_limit`. */
  rate_limit: ForgeRateLimit | null;
}

/** `null` = a forja da sessão não tem lista rica (GitLab por enquanto). */
/** `limit`: 100 por padrão; "carregar mais" pede 200, 300… (teto 1000). */
export const forgePrPage = (id: SessionId, filter: PrFilter, fresh: boolean, limit?: number) =>
  invoke<PrPage | null>("forge_pr_page", { id, filter, fresh, limit: limit ?? null });

export const forgePrDetail = (id: SessionId, number: number, fresh: boolean) =>
  invoke<PrDetail | null>("forge_pr_detail", { id, number, fresh });

// --- revisar e mergear PR (fatias 5–6): VERMELHO ---------------------------
// Só a UI dispara, sempre depois de confirmação que mostra o PR alvo e o texto.
// Nunca por agente. `head_sha` amarra a ação ao que o usuário viu: se o PR
// andou, o core recusa (`--match-head-commit` no merge).

export type PrReviewEvent = "comment" | "approve" | "request_changes";
export type PrMergeStrategy = "squash" | "merge" | "rebase";

export const forgePrReview = (
  id: SessionId,
  number: number,
  event: PrReviewEvent,
  body: string,
  headSha: string,
) => invoke<void>("forge_pr_review", { id, number, event, body, headSha });

export const forgePrMerge = (
  id: SessionId,
  number: number,
  strategy: PrMergeStrategy,
  headSha: string,
) => invoke<void>("forge_pr_merge", { id, number, strategy, headSha });

// --- PR sem sessão: "Abrir no TYBA" e "Checkout" ---------------------------
// Só pela UI, sempre depois de confirmação. O core busca `refs/pull/<n>/head`,
// confere contra `headSha` (o que o usuário viu) e nunca empurra nada.

/** Sessão de shell num worktree NOVO no head do PR (branch `tyba/pr/<n>-…`);
 *  o checkout do usuário não muda. Se uma sessão já abriu o PR, devolve ela. */
export const forgePrOpenSession = (
  id: SessionId,
  number: number,
  headSha: string,
  cols: number,
  rows: number,
) => invoke<Session>("forge_pr_open_session", { id, number, headSha, cols, rows });

/** Checkout do head do PR no repo da sessão, em HEAD destacado. Recusa árvore
 *  suja e sessão com worktree. */
export const forgePrCheckout = (id: SessionId, number: number, headSha: string) =>
  invoke<void>("forge_pr_checkout", { id, number, headSha });

/** Aba "git · pull requests" do repo da sessão. */
export const openPrListTab = (id: SessionId) =>
  invoke<void>("open_pr_list_tab", { id });

/** Aba "PR #N". */
export const openPrTab = (id: SessionId, number: number) =>
  invoke<void>("open_pr_tab", { id, number });

export interface WorkflowRun {
  id: number;
  name: string;
  status: string;
  conclusion: string | null;
  url: string;
  head_branch: string;
  event: string;
  created_at: string;
}

export interface WorkflowStep {
  name: string;
  status: string;
  conclusion: string | null;
}

export interface WorkflowJob {
  /** id do job no GitHub (para buscar o log). */
  id: number;
  name: string;
  status: string;
  conclusion: string | null;
  url: string | null;
  started_at: string | null;
  completed_at: string | null;
  steps: WorkflowStep[];
}

export interface RunLog {
  /** Texto do log, já com segredos mascarados pelo core. */
  text: string;
  /** O core cortou o começo para caber no teto. */
  truncated: boolean;
  /** Nome do primeiro passo que falhou, quando o job falhou. */
  failed_step: string | null;
  /** Índice (0-based, em `text` já cortado) da primeira linha `##[error]`. */
  error_line: number | null;
}

/** Log de um job (`gh run view --job <id> --log`, com teto e redação). */
export const forgeRunLog = (id: SessionId, jobId: number) =>
  invoke<RunLog>("forge_run_log", { id, jobId });

/** VERMELHO: só pela UI, depois de confirmação. `failedOnly` = só os jobs que falharam. */
export const forgeRunRerun = (id: SessionId, runId: number, failedOnly: boolean) =>
  invoke<void>("forge_run_rerun", { id, runId, failedOnly });

/**
 * `null` = a forja não sabe olhar CI (GitLab hoje). `[]` = não há run.
 * `fresh: false` aceita o cache do core — é o que faz o painel abrir instantâneo
 * sem gastar um processo `gh` por troca de sessão.
 */
export const forgeWorkflowRuns = (id: SessionId, fresh: boolean) =>
  invoke<WorkflowRun[] | null>("forge_workflow_runs", { id, fresh });

export const forgeWorkflowJobs = (id: SessionId, runId: number) =>
  invoke<WorkflowJob[]>("forge_workflow_jobs", { id, runId });

export const forgePrComments = (id: SessionId, number: number) =>
  invoke<ForgeReviewComment[]>("forge_pr_comments", { id, number });

export const forgeCreatePr = (id: SessionId, title: string, body: string) =>
  invoke<PullRequest>("forge_create_pr", { id, title, body });

export const worktreeSetupScript = (repoRoot: string) =>
  invoke<SetupScriptInfo | null>("worktree_setup_script", { repoRoot });

export const worktreeSetSetupConsent = (
  repoRoot: string,
  hash: string,
  allow: boolean,
) => invoke<void>("worktree_set_setup_consent", { repoRoot, hash, allow });

/** Espelha `SetupResultPayload` do core: `log` já vem redigido e, na falha,
 * é só o fim da saída. */
export interface WorktreeSetupResult {
  session_id: SessionId;
  branch: string;
  ok: boolean;
  code: number | null;
  log: string;
}

export const onWorktreeSetup = (
  handler: (result: WorktreeSetupResult) => void,
): Promise<UnlistenFn> =>
  listen<WorktreeSetupResult>("worktree://setup", (e) => handler(e.payload));

export interface AgentRepoConfig {
  hash: string;
  default_agent: string | null;
  env_allow: string[];
  /** `nome — comando` de cada snippet do repo. */
  snippets: string[];
  consent: boolean | null;
}

export const agentRepoConfig = (repoRoot: string) =>
  invoke<AgentRepoConfig | null>("agent_repo_config", { repoRoot });

export const agentBinaryAvailable = (runner: "claude_code" | "codex") =>
  invoke<boolean>("agent_binary_available", { runner });

export const setAgentConfigConsent = (
  repoRoot: string,
  hash: string,
  allowed: boolean,
) => invoke<void>("set_agent_config_consent", { repoRoot, hash, allowed });

export const onAnyAgentReady = (
  handler: (id: SessionId) => void,
): Promise<UnlistenFn> =>
  listen<{ session_id: SessionId }>("agent://ready", (e) =>
    handler(e.payload.session_id),
  );

/** Entrega B (§1.2) -- espelha `OpenUrlPayload` do core. `host` já vem
 * extraído do core (o webview é burro, princípio 1): exibir o host em
 * destaque é decisão de segurança, não pode depender de parsing do lado
 * fraco. */
export interface AgentOpenUrlPayload {
  session_id: SessionId;
  url: string;
  host: string;
  known_login: boolean;
}

export const onAgentOpenUrl = (
  handler: (payload: AgentOpenUrlPayload) => void,
): Promise<UnlistenFn> =>
  listen<AgentOpenUrlPayload>("agent://open-url", (e) => handler(e.payload));

/** Espelha `SandboxWarningKind` do core (`agent/credentials.rs`) -- aviso sem
 * ação, ao contrário do `AgentOpenUrlPayload` acima. */
export type SandboxWarningKind =
  | "CredencialPaiNaoEhRw"
  | "CredencialSombreadaDepois"
  | "CredencialHostNaoGrava"
  | "HomeRoClaudeJsonNaoPersiste"
  | "FilhoDesconhecidoEmClaude"
  | "HooksGitIndisponiveis";

export interface AgentSandboxWarningPayload {
  session_id: SessionId;
  kind: SandboxWarningKind;
  detail: string | null;
  /** Só populado para `FilhoDesconhecidoEmClaude` (review r1, v0.6.2) --
   * devolver exatamente isto pra `ackDriftWarning` quando o toast é
   * dispensado é o que marca o nome como durável visto. */
  names: string[] | null;
}

export const onAgentSandboxWarning = (
  handler: (payload: AgentSandboxWarningPayload) => void,
): Promise<UnlistenFn> =>
  listen<AgentSandboxWarningPayload>("agent://sandbox-warning", (e) =>
    handler(e.payload),
  );

/** Entrega C -- espelha `AuthAlertKind` do core (`agent/auth_alert.rs`). */
export type AuthAlertKind =
  | "NotLoggedIn"
  | "TokenExpiredOrRevoked"
  | "CreditBalanceLow"
  | "InvalidApiKey";

/** Espelha `AuthPhase`: preflight roda ANTES do agente falar (silêncio puro,
 * sem prompt na tela); runtime vem do stream depois que o turno já começou.
 * O front roteia por isto -- ver `authAlert.ts`. */
export type AuthPhase = "preflight" | "runtime";

/** Só `kind` e `phase` viajam pro webview (princípio #10 do CLAUDE.md) --
 * nunca a string crua do stdout/stderr do `claude`, que pode carregar dado
 * de conta. Quem monta a frase em pt-BR é o front (`authAlert.ts`). */
export interface AgentAuthAlertPayload {
  session_id: SessionId;
  phase: AuthPhase;
  kind: AuthAlertKind;
}

export const onAgentAuthAlert = (
  handler: (payload: AgentAuthAlertPayload) => void,
): Promise<UnlistenFn> =>
  listen<AgentAuthAlertPayload>("agent://auth-alert", (e) => handler(e.payload));

/** `agent://alert`: falha de turno (`StopFailure`) ou limite de uso ≥ 85%.
 * `reason` é o motivo fixo em pt-BR do core, nunca texto da API. */
export type AgentAlertPayload =
  | {
      kind: "stop_failure";
      session_id: SessionId;
      error: string;
      reason: string;
    }
  | {
      kind: "usage_limit";
      session_id: SessionId;
      window: "five_hour" | "seven_day";
      pct: number;
      resets_at: number | null;
    };

export const onAgentAlert = (
  handler: (payload: AgentAlertPayload) => void,
): Promise<UnlistenFn> =>
  listen<AgentAlertPayload>("agent://alert", (e) => handler(e.payload));

/** Agente livre, fatia 5: um pedido de permissão em aberto no prompt do
 * agente. O core guarda um por sessão e manda a lista inteira, mais antigo
 * primeiro, com os campos; o texto é montado aqui, com i18n. Nada aqui
 * aprova. */
export interface AgentAsk {
  session_id: SessionId;
  /** "Claude", "Codex". */
  agent: string;
  project: string | null;
  branch: string | null;
}

export const onAgentAsks = (
  handler: (asks: AgentAsk[]) => void,
): Promise<UnlistenFn> =>
  listen<AgentAsk[]>("agent://asks", (e) => handler(e.payload));

export const agentAsks = () => invoke<AgentAsk[]>("agent_asks");

/** Só o card some; o pedido segue aberto no prompt do agente. */
export const dismissAsk = (id: SessionId) => invoke<void>("dismiss_ask", { id });

/** Fila de prompts da sessão (quadros 4A/4B). O core guarda e manda o
 * estado inteiro a cada mudança; daqui só saem intenções. */
export const onPromptQueueChanged = (
  handler: (state: QueueState) => void,
): Promise<UnlistenFn> =>
  listen<QueueState>("prompt-queue://changed", (e) => handler(e.payload));

export const promptQueueList = (id: SessionId) =>
  invoke<QueueState>("prompt_queue_list", { id });
export const promptQueueEnqueue = (id: SessionId, text: string) =>
  invoke<void>("prompt_queue_enqueue", { id, text });
export const promptQueueRemove = (id: SessionId, promptId: string) =>
  invoke<void>("prompt_queue_remove", { id, promptId });
/** `order`: todos os ids da fila, na ordem nova. */
export const promptQueueReorder = (id: SessionId, order: string[]) =>
  invoke<void>("prompt_queue_reorder", { id, order });
export const promptQueuePause = (id: SessionId) =>
  invoke<void>("prompt_queue_pause", { id });
export const promptQueueResume = (id: SessionId) =>
  invoke<void>("prompt_queue_resume", { id });
export const promptQueueClear = (id: SessionId) =>
  invoke<void>("prompt_queue_clear", { id });

/** Workspace, aba e pane da sessão — só pelo clique no "Ir". */
export const focusSession = (id: SessionId) =>
  invoke<void>("focus_session", { id });

export type AgentRunner = "claude_code" | "codex" | "opencode" | { custom: string };

export interface DetectedAgent {
  pid: number;
  start_ms: number;
  kind: AgentRunner;
}

/**
 * Shim v2, Track C (tech-spec §7): `hosting`/`jailed` derivados de
 * `/proc/<pid>/environ` a cada mudança — nunca persistidos (spec.md decisão
 * 5), então `false`/`false` quando `detected` é `null`. A MESMA forma sai do
 * evento (`onAgentDetected`) e da leitura sob demanda (`detectedAgent`), de
 * propósito: o front nunca precisa reconciliar dois formatos para a mesma
 * pergunta.
 */
export interface AgentDetectedPayload {
  session_id: SessionId;
  detected: DetectedAgent | null;
  hosting: boolean;
  jailed: boolean;
  /** Agente livre, fatia 4: claude no pane sem o plugin do TYBA — o chip de
   * instalar aparece. Decidido no core. */
  suggest_plugin: boolean;
}

/** M6-B: a integração com o Claude Code (plugin do TYBA). */
export interface ClaudePluginStatus {
  available: boolean;
  installed: boolean;
  blocked: "disable_all_hooks" | "managed_hooks_only" | null;
}

export const claudePluginStatus = () =>
  invoke<ClaudePluginStatus>("claude_plugin_status");

/** Mexe na config global do Claude: só por clique do usuário. */
export const installClaudePlugin = (sessionId?: SessionId) =>
  invoke<ClaudePluginStatus>("install_claude_plugin", {
    sessionId: sessionId ?? null,
  });

export const uninstallClaudePlugin = () =>
  invoke<ClaudePluginStatus>("uninstall_claude_plugin");

export const detectedAgent = (sessionId: SessionId) =>
  invoke<AgentDetectedPayload | null>("detected_agent", { sessionId });

/** Se o core consegue retomar a conversa nativa desta sessão morta — id
 * capturado, binário do runner no PATH e pasta ainda no lugar. A decisão é do
 * core: convite que abre em erro é pior que convite nenhum. */
export const canResumeAgentSession = (id: SessionId) =>
  invoke<boolean>("can_resume_agent_session", { id });

/** Sobe o agente de novo na conversa que ele deixou em disco, com o comando de
 * resume da CLI dele. Só por clique do usuário — nunca no boot. */
export const resumeAgentSession = (id: SessionId, cols = 100, rows = 30) =>
  invoke<Session>("resume_agent_session", { id, cols, rows });

/** Retoma, no shell restaurado, a conversa do Claude de antes do restart: o
 * core digita `claude --resume <id>` no próprio shell, que passa pelo TYBA
 * como qualquer `claude` digitado (sem jaula, hooks que só observam e o
 * guarda-corpo). Só por clique. */
export const resumeShellConversation = (id: SessionId) =>
  invoke<void>("resume_shell_conversation", { id });

export const dismissShellResumeOffer = (id: SessionId) =>
  invoke<void>("dismiss_shell_resume_offer", { id });

/** Abas cuja sessão segue rodando num daemon de versão anterior do TYBA
 * (D6): o core as deixa mortas e marcadas em vez de abrir shell novo. */
export const previousVersionSessions = () =>
  invoke<SessionId[]>("previous_version_sessions");

/** Abas cuja sessão segue aberta em outro TYBA (D7 (c)): ligada a outro app
 * no mesmo daemon, ou viva no daemon de outra versão sem ser oferecida. */
export const otherInstanceSessions = () =>
  invoke<SessionId[]>("other_instance_sessions");

/** Abre um shell novo na aba de shell que acabou sem fechar (o "Encerrar
 * todas as sessões" a deixa mostrando o fim). */
export const reopenShellTab = (id: SessionId) =>
  invoke<void>("reopen_shell_tab", { id });

/** O que `setSessionProfile` devolve: a aba reabriu num shell novo; há algo
 * rodando (`running`, já redigido) e é preciso confirmar com `force`; ou o
 * perfil efetivo não mudou e só o modo foi gravado. */
export type SetProfileOutcome =
  | { outcome: "reopened"; session_id: SessionId }
  | { outcome: "needs_confirm"; running: string }
  | { outcome: "unchanged" };

/** Troca o modo de perfil de uma aba de shell. Aba de agente: erro
 * `session.profile_agent`. */
export const setSessionProfile = (id: SessionId, mode: ProfileMode, force = false) =>
  invoke<SetProfileOutcome>("set_session_profile", { id, mode, force });

/** Encerra a sessão da aba no daemon antigo e reabre um shell novo nela. */
export const endPreviousSession = (id: SessionId) =>
  invoke<void>("end_previous_session", { id });

export const onPreviousVersionChanged = (
  handler: (ids: SessionId[]) => void,
): Promise<UnlistenFn> =>
  listen<SessionId[]>("daemon://previous-changed", (e) => handler(e.payload));

export const onAgentDetected = (
  handler: (p: AgentDetectedPayload) => void,
): Promise<UnlistenFn> =>
  listen<AgentDetectedPayload>("agent-detected://changed", (e) =>
    handler(e.payload),
  );

// --- base64 <-> bytes (chunks de PTY podem quebrar UTF-8 no meio) ---

const decodeBase64 = (data: string): Uint8Array =>
  Uint8Array.from(atob(data), (c) => c.charCodeAt(0));

const encodeBase64 = (data: string): string => {
  const bytes = new TextEncoder().encode(data);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
};

/** Toca o som de notificação uma vez (macOS). */
export const previewNotifySound = (name: string) =>
  invoke<void>("preview_notify_sound", { name });

/** Ajustes do Sistema → Notificações (macOS). */
export const openNotificationSettings = () => invoke<void>("open_notification_settings");
/** Se o sistema deixa o TYBA avisar; `null` fora do macOS. */
export type NotifyPermission = "granted" | "denied" | "not_determined";
export const notificationPermission = () =>
  invoke<NotifyPermission | null>("notification_permission");

/** Configurações › Permissões do Mac: as permissões que a seção lista. */
export type PermissionId =
  | "full_disk_access"
  | "notifications"
  | "app_data"
  | "screen_capture"
  | "microphone"
  | "local_network"
  | "developer_tools";
/** `unknown`: o macOS não tem API de leitura para ela ("O macOS não informa"). */
export type PermissionState = "granted" | "denied" | "not_asked" | "unknown";
export interface PermissionsReport {
  items: { id: PermissionId; state: PermissionState }[];
  /** Build com assinatura local: a liberação de Dados de outros apps some no próximo. */
  local_signature: boolean;
  /** O 1Password está instalado: a linha de Dados de outros apps explica o `op`. */
  onepassword: boolean;
  /** Panes abertos antes do acesso total ao disco, que ainda rodam sem. */
  stale_panes: SessionId[];
}
/** O estado de cada permissão, lido do sistema agora (macOS). */
export const permissionsStatus = () => invoke<PermissionsReport>("permissions_status");
/** Abre o painel certo dos Ajustes do Sistema para a permissão. */
export const permissionsOpen = (id: PermissionId) => invoke<void>("permissions_open", { id });
/** Mostra o pedido do próprio macOS (só microfone e notificações). */
export const permissionsRequest = (id: PermissionId) =>
  invoke<PermissionState>("permissions_request", { id });
/** Reabre os panes que abriram antes do acesso total ao disco; pane com
 * agente rodando fica de fora e é contado. */
export interface ReopenReport {
  reopened: number;
  skipped_agents: number;
}
export const permissionsReopenStale = () => invoke<ReopenReport>("permissions_reopen_stale");

/** Espelha `cli_install::CommandState`: o `~/.local/bin/tyba` visto por este app. */
export type CliCommandState =
  | { kind: "unsupported" }
  | { kind: "not_installed" }
  | { kind: "installed" }
  | { kind: "other_app"; target: string }
  | { kind: "broken"; target: string }
  | { kind: "foreign" }
  | { kind: "move_app_first" };
export type CliSkillState = "no_agent" | "not_installed" | "installed";
export interface CliInstallReport {
  command: CliCommandState;
  /** `~/.local/bin` está no PATH do shell de login. */
  on_path: boolean;
  path_hint: { shell: string | null; line: string; rc_file: string | null };
  skill: CliSkillState;
}
/** Configurações › CLI: o comando, o PATH e a skill (lê o shell de login, até
 *  3 s, uma leitura por vez). `fresh` depois de uma ação; por foco, no máximo
 *  uma releitura a cada 10 s (o core decide). */
export const cliInstallStatus = (fresh = false) => invoke<CliInstallReport>("cli_install_status", { fresh });
/** Grava `~/.local/bin/tyba`; recusa por cima de um `tyba` de outro. */
export const cliInstallCommand = () => invoke<void>("cli_install_command");
/** Apaga `~/.local/bin/tyba` só se foi o TYBA que pôs. */
export const cliUninstallCommand = () => invoke<void>("cli_uninstall_command");
/** O mesmo que `tyba skill install`. */
export const cliInstallSkill = () => invoke<void>("cli_install_skill");
/** Convite da primeira abertura no Mac: o relatório se ele aparece agora,
 * `null` nas outras vezes (o core decide e grava que já apareceu). */
export const permissionsInvite = () => invoke<PermissionsReport | null>("permissions_invite");

/** A janelinha encostada nos Ajustes (quadro PermissoesMac, M2a e M2b): o
 * estado vem pronto do core, a cada segundo. */
export interface PermissionHelperView {
  id: PermissionId;
  /** O macOS informa o estado; senão o botão é "Pronto, liguei". */
  readable: boolean;
  /** O macOS confirmou (M2b). */
  granted: boolean;
  /** Segundos até voltar ao TYBA sozinho; `null`: não volta. */
  return_in: number | null;
  /** Panes abertos que ainda rodam sem (só o disco). */
  stale_panes: number;
}
/** "cancel" fecha sem trazer o TYBA (Cancelar, Ficar e Pronto, liguei);
 *  "return" fecha e traz o TYBA na seção de permissões (só Voltar agora). */
export type PermissionHelperAction = "cancel" | "return";
export const permissionHelperView = () => invoke<PermissionHelperView | null>("permission_helper_view");
export const onPermissionHelperView = (
  handler: (view: PermissionHelperView) => void,
): Promise<UnlistenFn> =>
  listen<PermissionHelperView>("permission-helper://view", (e) => handler(e.payload));
export const permissionHelperAct = (action: PermissionHelperAction) =>
  invoke<void>("permission_helper_act", { action });
export const permissionHelperFit = (height: number) =>
  invoke<void>("permission_helper_fit", { height });
/** Começa o arraste nativo do TYBA.app; chamar com o botão do mouse apertado. */
export const permissionHelperDrag = () => invoke<void>("permission_helper_drag");

/** Um `.tyba/config.toml` aprovado (Segurança → "Ver aprovados"). */
export interface ApprovedRepoConfig {
  repo_root: string;
  decided_at: string;
  /** O arquivo de hoje é o aprovado. */
  current: boolean;
}
export const listApprovedConfigs = () => invoke<ApprovedRepoConfig[]>("list_approved_configs");

/** Um aviso do sistema de teste (Configurações → Notificações). */
export const testNotification = (title: string, body: string) =>
  invoke<void>("test_notification", { title, body });

/** O rótulo do botão "Negar" do aviso do prompt nativo (só macOS). */
export const setNotificationDenyLabel = (label: string) =>
  invoke<void>("set_notification_deny_label", { label });


/** Onde mora o `config.toml` do usuário; `null` se a pasta foi recusada. */
export const userConfigPath = () => invoke<string | null>("user_config_path");

export const createSession = (opts: CreateSessionOpts) =>
  invoke<Session>("create_session", { opts });

/** Handoff entre agentes: para quem a sessão pode passar o trabalho. */
export type HandoffAgent = "claude" | "codex" | "gemini";

export interface HandoffTarget {
  agent: HandoffAgent;
  label: string;
  available: boolean;
  /** Por que não dá (ex.: "sem suporte ainda"); `null` quando dá. */
  reason: string | null;
}

/** O texto exato que vai como primeiro prompt, montado e redigido no core. */
export interface HandoffPreview {
  /** Tudo, exatamente como vai. */
  text: string;
  /** O texto sem o bloco da nota: o que a folha desenha. */
  body: string;
  /** A nota exatamente como vai (redigida, cortada, sem invisíveis); "" se vazia. */
  note: string;
  /** Quantos trechos o core redigiu. */
  redacted: number;
  folder: string;
  target_label: string;
}

export const handoffTargets = (id: SessionId) =>
  invoke<HandoffTarget[]>("handoff_targets", { id });

/** Só o agente e a nota saem daqui; o texto é sempre do core. */
export const sessionHandoffPreview = (id: SessionId, target: HandoffAgent, note: string) =>
  invoke<HandoffPreview>("session_handoff_preview", { id, target, note });

/** O core remonta e redige o texto de novo e abre a sessão nova. */
export const sessionHandoffOpen = (id: SessionId, target: HandoffAgent, note: string) =>
  invoke<Session>("session_handoff_open", { id, target, note });

export const writeToSession = (id: SessionId, data: string) =>
  invoke<void>("write_to_session", { id, data: encodeBase64(data) });

export const attachSession = (id: SessionId) =>
  invoke<{ cols: number; rows: number }>("attach_session", { id });

export const detachSession = (id: SessionId) =>
  invoke<void>("detach_session", { id });

// --- SSH: gestor de conexões (Host / Host Group) ---

export type AuthMethod = "auto" | "agent" | "file" | "password";

/** Só a parte pública da chave; a privada nunca sai do agente. */
export interface AgentKey {
  public_key: string;
  name: string;
  fingerprint: string;
}

export interface Host {
  id: string;
  alias: string;
  hostname: string;
  port: number | null;
  username: string | null;
  identity_file: string | null;
  proxy_jump: string | null;
  group_id: string | null;
  color: string | null;
  notes: string | null;
  position: number;
  tunnels: Tunnel[];
  /** O core sempre envia; opcional só para quem monta `Host` à mão (ausente = `auto`). */
  auth_method?: AuthMethod;
  agent_key?: AgentKey | null;
  /**
   * A integração do TYBA no shell do servidor (regra 11), ligada por padrão.
   *
   * Opcional aqui pelo mesmo motivo de `auth_method`: o core sempre envia, mas
   * quem monta um `Host` à mão não precisa saber do campo — ausente vale o
   * mesmo `true` que o `serde(default)` do Rust dá.
   */
  integration_enabled?: boolean;
  created_at: string;
  last_connected_at: string | null;
}

export type TunnelKind = "local" | "remote" | "dynamic";

export interface Tunnel {
  kind: TunnelKind;
  listen_port: number;
  listen_host: string | null;
  target_host: string | null;
  target_port: number | null;
}

export type TunnelState =
  | { state: "opening" }
  | { state: "live" }
  | { state: "error"; detail: string };

export interface SessionTunnel extends Tunnel {
  id: string;
  session_id: SessionId;
  state: TunnelState;
  created_at: string;
}

export const listSessionTunnels = (sessionId: SessionId) =>
  invoke<SessionTunnel[]>("list_session_tunnels", { sessionId });

export const openSessionTunnel = (
  sessionId: SessionId,
  tunnel: Tunnel,
  confirmed: boolean,
) =>
  invoke<SessionTunnel>("open_session_tunnel", { sessionId, tunnel, confirmed });

export const closeSessionTunnel = (sessionId: SessionId, tunnelId: string) =>
  invoke<void>("close_session_tunnel", { sessionId, tunnelId });

/** A tela de Serviços na seção Túneis (o core redireciona o painel antigo). */
export const openTunnelsPanel = (id: SessionId) =>
  invoke<void>("open_tunnels_panel", { id });

/** Tela de Serviços e portas da sessão (`side_view = "services:<id>"`). */
export const openServicesPanel = (id: SessionId) =>
  invoke<void>("open_services_panel", { id });

export const onSessionTunnels = (
  handler: (p: { session_id: SessionId; tunnels: SessionTunnel[] }) => void,
): Promise<UnlistenFn> =>
  listen<{ session_id: SessionId; tunnels: SessionTunnel[] }>(
    "session-tunnels",
    (e) => handler(e.payload),
  );

export interface HostGroup {
  id: string;
  name: string;
  color: string | null;
  notes: string | null;
  position: number;
  created_at: string;
}

export interface HostInput {
  alias: string;
  hostname: string;
  port?: number | null;
  username?: string | null;
  identity_file?: string | null;
  proxy_jump?: string | null;
  group_id?: string | null;
  color?: string | null;
  notes?: string | null;
  tunnels?: Tunnel[];
  auth_method?: AuthMethod;
  agent_key?: AgentKey | null;
  integration_enabled?: boolean;
}

export interface HostGroupInput {
  name: string;
  color?: string | null;
  notes?: string | null;
}

export const listHosts = () => invoke<Host[]>("list_hosts");

/** Uma pasta aberta numa sessão local, a mais recente primeiro (core). */
export interface RecentFolder {
  path: string;
  last_opened_at_ms: number;
}

export function listRecentFolders(): Promise<RecentFolder[]> {
  return invoke<RecentFolder[]>("list_recent_folders");
}
export const listHostGroups = () => invoke<HostGroup[]>("list_host_groups");

/** Configurações › SSH › Integração — espelho de `ssh::typed_prefs` no core. */
export type TypedSshMode = "ask" | "open" | "never";
export interface TypedSshTarget {
  user: string | null;
  host: string;
  port: number;
}
export interface TypedSshDenied extends TypedSshTarget {
  since_ms: number;
}
export interface TypedSshPrefs {
  detect: boolean;
  mode: TypedSshMode;
  denied: TypedSshDenied[];
}
/** O Host cadastrado em que o shell está enquanto roda este `ssh` digitado; o core decide. */
export const sshTypedHost = (command: string) =>
  invoke<string | null>("ssh_typed_host", { command });
export const sshTypedPrefs = () => invoke<TypedSshPrefs>("ssh_typed_prefs");
export const sshTypedSet = (change: { detect?: boolean; mode?: TypedSshMode }) =>
  invoke<TypedSshPrefs>("ssh_typed_set", change);
/** `target` em `user@host:porta`; o core valida. */
export const sshTypedDeny = (target: string) => invoke<TypedSshPrefs>("ssh_typed_deny", { target });
export const sshTypedAllow = (target: string) => invoke<TypedSshPrefs>("ssh_typed_allow", { target });

/** Remoto (R1.6) — espelho de `remote::locate::Located` no core. */
export type RemoteTarget = "linux_x86_64" | "linux_aarch64" | "macos_x86_64" | "macos_aarch64";
export type RemoteLocated =
  | { state: "ready"; target: RemoteTarget; path: string }
  | { state: "missing"; target: RemoteTarget }
  | { state: "mismatch"; target: RemoteTarget; path: string }
  | {
      state: "unsafe";
      target: RemoteTarget;
      path: string;
      component: "home" | "tyba_dir" | "install_dir" | "binary";
      reason: "symlink" | "not_directory" | "not_regular_file" | "not_owned" | "writable";
    }
  | { state: "unsupported"; os: string; arch: string }
  | { state: "no_hash_tool"; target: RemoteTarget; path: string };
/** Uma sessão do daemon remoto, sem pid nem meta. */
export interface RemoteSession {
  id: string;
  cols: number;
  rows: number;
  alive: boolean;
  exit_code: number | null;
  attached: boolean;
  /** Nome que o TYBA que a criou gravou, já conferido e redigido no core. Texto puro. */
  label?: string | null;
  /** Do Orbit do TYBA de lá: aparece, mas não abre. */
  orbit?: boolean;
}
/** Espelho de `remote::hello_list::HelloList`. */
export type RemoteHelloList =
  | { state: "not_ready"; located: RemoteLocated }
  | { state: "listed"; v: number; app: string; socket: string; via: "forward" | "bridge"; sessions: RemoteSession[] };
/**
 * As sessões do daemon do TYBA no Host, só leitura. Erros: `ssh.*` (Host
 * desconhecido, host de senha sem sessão aberta) ou `remote.*`
 * (`remote.stream_local_refused`: o servidor recusa encaminhar o socket e
 * a ponte por stdio também falhou);
 * no Windows, sempre `remote.unsupported_platform`.
 */
export const remoteDaemonHelloList = (hostId: string) =>
  invoke<RemoteHelloList>("remote_daemon_hello_list", { hostId });

/** O nome que a aba mostra, para a lista do daemon (v7, decisão 13 do R2). */
export const sessionSetLabel = (id: SessionId, label: string) =>
  invoke<void>("session_set_label", { id, label });

/** R2: uma sessão nova no daemon do TYBA do host (fora da main thread). */
export const remoteSessionCreate = (hostId: string, cols: number, rows: number) =>
  invoke<Session>("remote_session_create", { hostId, cols, rows });
/** Abre aqui uma sessão que já vive no daemon do host; `elsewhere`: outro app está nela. */
export const remoteSessionOpen = (hostId: string, id: string) =>
  invoke<{ session: Session; elsewhere: boolean }>("remote_session_open", { hostId, id });
/** "Desanexar" (decisão 5 do R2): a aba fecha e a sessão segue viva lá. */
export const remoteSessionDetach = (id: SessionId) =>
  invoke<void>("remote_session_detach", { id });
/** As abas de host que, ao abrir, já tinham outro TYBA nelas (decisão 3). */
export const remoteElsewhereSessions = () =>
  invoke<SessionId[]>("remote_elsewhere_sessions");

// --- Tailscale embutido (T6b core; T7 a tela) ------------------------------
// Tudo atrás de `[experimental] tailnet`: com a flag desligada, `tailnetStatus`
// responde `enabled: false` e o resto falha com `tailnet.disabled`. Outros
// erros: `tailnet.failed` com `params.reason` (código). Só macOS e Linux.

/** Espelho de `tailnet::state::SelfInfo` (texto já limpo no core). */
export interface TailnetSelf {
  login: string | null;
  userId: number;
  stableNodeId: string | null;
  dnsName: string | null;
  ips: string[];
  /** RFC 3339; `null` = a chave não expira. */
  keyExpiry: string | null;
}
/** Espelho de `tailnet::state::NodeState`. `url` já validada (https, coordenador oficial). */
export type TailnetNodeState =
  | { state: "off" }
  | { state: "starting" }
  | { state: "needsLogin"; url: string | null }
  | { state: "needsApproval" }
  | { state: "running"; me: TailnetSelf }
  | { state: "failed"; reason: string };
/** Espelho de `tailnet::state::Serving`: o nó pode estar `running` só discando. */
export type TailnetServing =
  | { serving: "no" }
  | { serving: "listening" }
  | { serving: "failed"; reason: string };
/** Espelho de `tailnet::service::Status`. */
export type TailnetStatus = TailnetServing & {
  enabled: boolean;
  node: TailnetNodeState;
  /** O nome deste aparelho no tailnet (o que o outro digita para parear). */
  hostname: string | null;
  /** Em `needsLogin`: já esteve no tailnet com este nó ("login expirado"). */
  relogin: boolean;
  /** A lista de aparelhos não abriu (`pairings_*`): T2c com o código. */
  pairingsError: string | null;
};
/** Espelho de `tailnet::service::DeviceView`. */
export interface TailnetDevice {
  /** `tailnet:<chave>`: o `hostId` de `remoteSessionCreate`/`remoteSessionOpen`. */
  id: string;
  /** O nome do nó no tailnet (o cliente disca por ele). */
  name: string | null;
  /** O nome que o dono deu ao aparelho lá, vindo no pareamento (T7b); mostrar este primeiro. */
  label: string | null;
  stableNodeId: string;
  login: string;
  /** Segundos Unix. */
  createdAt: number;
  lastUsedAt: number | null;
  /** Este nó voltou com outro StableNodeID: parear de novo. */
  needsRepair: boolean;
  /** Conexões que ele tem abertas neste aparelho agora. */
  connectedHere: number;
  /**
   * Para que lado o pareamento vale, daqui: `outgoing` ("este acessa": este
   * pediu e abre sessões nele), `incoming` ("acessa este": este deixou e ele
   * abre sessões aqui) ou `both` ("os dois"). `tailnetRevoke` tira o
   * pareamento em qualquer direção ("Revogar"/"Remover").
   */
  access: TailnetAccess;
}
/** Espelho de `tailnet::pairing::Access`. */
export type TailnetAccess = "outgoing" | "incoming" | "both";
/**
 * Espelho de `tailnet::service::HereView`: uma sessão deste aparelho e um
 * aparelho de fora nela — aberta por ele (`opened`, morre na revogação), com
 * ele ligado agora (`here`, "aparelho X nesta sessão"), ou os dois.
 */
export interface TailnetHere {
  sessionId: string;
  device: string;
  /** O nome do aparelho (o do dono lá, o do nó, ou o StableNodeID); nunca a chave. */
  name: string | null;
  /** A conta do aparelho. */
  login: string | null;
  /** O nome da sessão no daemon, limpo e redigido no core. */
  label: string | null;
  opened: boolean;
  here: boolean;
  /** Segundos Unix, com `here`. */
  since: number | null;
}
/** Espelho de `tailnet::service::Entered`: o aviso do SO já saiu do core. */
export interface TailnetEntered {
  sessionId: string;
  device: string;
  label: string | null;
}
/** Espelho de `tailnet::service::PairingEvent`. Uma tentativa por vez. */
export type TailnetPairingEvent = { attempt: number; side: "respond" | "initiate" } & (
  | { phase: "waiting"; expiresInMs: number }
  | {
      phase: "sas";
      code: string;
      /** O nome do nó do par (WhoIs). */
      peerName: string | null;
      /** O nome que o dono deu ao aparelho lá (T7b). */
      peerLabel: string | null;
      peerLogin: string | null;
    }
  /** O outro lado já confirmou; este ainda não. */
  | { phase: "peerConfirmed" }
  | { phase: "paired"; device: TailnetDevice }
  | { phase: "failed"; code: string }
  /** Uma conexão a mais na mesma janela foi recusada; a tentativa segue. */
  | { phase: "refused"; code: string }
);

export const EVENT_TAILNET_STATE = "tailnet://state";
export const EVENT_TAILNET_PAIRING = "tailnet://pairing";
/** A lista de aparelhos mudou: reler `tailnetDevices`. */
export const EVENT_TAILNET_DEVICES = "tailnet://devices";
/** As sessões abertas por aparelhos mudaram: reler `tailnetHere`. */
export const EVENT_TAILNET_HERE = "tailnet://here";
/** Um aparelho entrou numa sessão deste lado (o aviso do SO já saiu). */
export const EVENT_TAILNET_ENTERED = "tailnet://entered";

export const onTailnetState = (handler: (s: TailnetStatus) => void): Promise<UnlistenFn> =>
  listen<TailnetStatus>(EVENT_TAILNET_STATE, (e) => handler(e.payload));
export const onTailnetPairing = (handler: (e: TailnetPairingEvent) => void): Promise<UnlistenFn> =>
  listen<TailnetPairingEvent>(EVENT_TAILNET_PAIRING, (e) => handler(e.payload));
export const onTailnetDevices = (handler: () => void): Promise<UnlistenFn> =>
  listen(EVENT_TAILNET_DEVICES, () => handler());
export const onTailnetHere = (handler: () => void): Promise<UnlistenFn> =>
  listen(EVENT_TAILNET_HERE, () => handler());

export const tailnetStatus = () => invoke<TailnetStatus>("tailnet_status");
/** Sobe o nó (o boot já sobe com a flag ligada). */
export const tailnetStart = () => invoke<TailnetStatus>("tailnet_start");
export const tailnetStop = () => invoke<TailnetStatus>("tailnet_stop");
export const tailnetDevices = () => invoke<TailnetDevice[]>("tailnet_devices");
/** Revoga pelo portão: a ponte cai e as sessões que o aparelho abriu aqui morrem. */
export const tailnetRevoke = (device: string) => invoke<boolean>("tailnet_revoke", { device });
/** "Derrubar": as sessões que o aparelho abriu aqui morrem; ele segue pareado. */
export const tailnetDropDevice = (device: string) => invoke<void>("tailnet_drop_device", { device });
export const tailnetHere = () => invoke<TailnetHere[]>("tailnet_here");
/** Abre a janela de pareamento deste lado; devolve o `attempt`. */
export const tailnetPairOpen = () => invoke<number>("tailnet_pair_open");
/** Disca o aparelho `host` (o `hostname` que a outra tela mostra) para parear. */
export const tailnetPairDial = (host: string) => invoke<number>("tailnet_pair_dial", { host });
/** Só depois do SAS (`phase: "sas"`). */
export const tailnetPairConfirm = (attempt: number) =>
  invoke<void>("tailnet_pair_confirm", { attempt });
export const tailnetPairCancel = (attempt: number) =>
  invoke<void>("tailnet_pair_cancel", { attempt });
/** As sessões do daemon do aparelho pareado (a lista para "Abrir"). */
export const tailnetDeviceSessions = (device: string) =>
  invoke<RemoteSession[]>("tailnet_device_sessions", { device });
/** "Sair do tailnet" (T7): logout, todos viram "parear de novo", o interruptor desliga. */
export const tailnetLogout = () => invoke<TailnetStatus>("tailnet_logout");
/** "Recomeçar lista" (T7), só depois de um `pairings_*`. */
export const tailnetResetPairings = () => invoke<void>("tailnet_reset_pairings");
/** O nome deste aparelho na tela; `null` = o do nó. */
export const tailnetLabel = () => invoke<string | null>("tailnet_label");
/** "Renomear": vazio apaga. Erro `tailnet.failed{reason: bad_label}`. */
export const tailnetSetLabel = (label: string) =>
  invoke<string | null>("tailnet_set_label", { label });

/** Espelho de `remote::state` (tela do R1): consentimento e última conferência por Host. */
export type RemoteConsent =
  | { kind: "ask" }
  | { kind: "version"; version: string }
  | { kind: "always" }
  | { kind: "never" };
export type RemoteDaemon =
  | {
      state: "installed";
      version: string;
      path: string;
      socket_dir: string | null;
      /** `false`: socket na `/tmp`, o host não tem linger para o usuário. */
      linger: boolean | null;
      link: "forwarded" | "bridged" | null;
      sessions: RemoteSession[] | null;
      /** Um daemon anterior (protocolo v7) vivo no host (SSH fase 2,
       * decisão 7): `alive` são as sessões que o "Encerrar" encerra; `held`,
       * as ligadas a outro TYBA, que ficam; `ids`, as vivas que o "Encerrar"
       * confirma. */
      previous?: { socket: string; alive: number; held: number; ids: string[] };
    }
  | { state: "missing" }
  | {
      state: "unsafe";
      component: "home" | "tyba_dir" | "install_dir" | "binary";
      reason: "symlink" | "not_directory" | "not_regular_file" | "not_owned" | "writable";
    }
  | { state: "unsupported"; os: string; arch: string }
  | { state: "no_hash_tool" }
  | {
      state: "failed";
      detail: string;
      /** Só a pasta de hooks falhou, com o binário conferido e o daemon de
       * pé: a linha mostra "Remover do servidor", e estas são as sessões
       * que a confirmação conta. */
      remove?: RemoteSession[] | null;
    };
export interface RemoteHostDaemon {
  consent: RemoteConsent;
  quiet_installed: boolean;
  checked: { at_ms: number; daemon: RemoteDaemon } | null;
}
/** Por id de Host; Host nunca conferido nem respondido não aparece. Vazio no Windows. */
export const remoteDaemonStates = () =>
  invoke<Record<string, RemoteHostDaemon>>("remote_daemon_states");
/** "Conferir de novo". Erro `remote.busy` com outra ação em curso no Host. */
export const remoteDaemonCheck = (hostId: string) =>
  invoke<RemoteHostDaemon>("remote_daemon_check", { hostId });
/** "Instalar" (`once`, só esta versão) ou "Sempre neste host" (`always`). */
export const remoteDaemonInstall = (hostId: string, choice: "once" | "always") =>
  invoke<RemoteHostDaemon>("remote_daemon_install", { hostId, choice });
/** "Remover do servidor": encerra as sessões, apaga a pasta, volta a perguntar.
 * `sessionIds` são as vivas que a confirmação mostrou; se as vivas agora
 * forem outras, nada para e o erro é `remote.sessions_changed` (o estado
 * novo chega por `remote-daemon://changed`). */
export const remoteDaemonRemove = (hostId: string, sessionIds: string[]) =>
  invoke<RemoteHostDaemon>("remote_daemon_remove", { hostId, sessionIds });
/** "Encerrar daemon anterior" (SSH fase 2, decisão 7), depois da confirmação:
 * as sessões do daemon v7 do host, pelo protocolo dele; o estado novo volta. */
export const remoteDaemonEndPrevious = (hostId: string) =>
  invoke<RemoteHostDaemon>("remote_daemon_end_previous", { hostId });
/** "Nunca neste host" (`never`) ou "Permitir" (`ask`). */
export const remoteDaemonConsent = (hostId: string, consent: "ask" | "never") =>
  invoke<RemoteHostDaemon>("remote_daemon_consent", { hostId, consent });
/** "Não avisar de novo em <host>". */
export const remoteDaemonQuiet = (hostId: string) =>
  invoke<RemoteHostDaemon>("remote_daemon_quiet", { hostId });

/** `remote-daemon://offer`: sessão integrada logou num host sem o daemon desta versão. */
export interface RemoteDaemonOffer {
  session_id: SessionId;
  host_id: string;
  target: RemoteTarget;
}
export const onRemoteDaemonOffer = (handler: (e: RemoteDaemonOffer) => void): Promise<UnlistenFn> =>
  listen<RemoteDaemonOffer>("remote-daemon://offer", (e) => handler(e.payload));
/** `remote-daemon://changed`; `installed_in`: a sessão onde o "Sempre" instalou sozinho. */
export interface RemoteDaemonChanged {
  host_id: string;
  daemon: RemoteHostDaemon;
  installed_in: SessionId | null;
}
export const onRemoteDaemonChanged = (
  handler: (e: RemoteDaemonChanged) => void,
): Promise<UnlistenFn> =>
  listen<RemoteDaemonChanged>("remote-daemon://changed", (e) => handler(e.payload));

/** `ssh-typed://detected`: um `ssh` digitado logou (espelho de `DetectedEvent`). */
export interface TypedSshDetected {
  session_id: SessionId;
  /** O bloco vivo, pelo `started_at_ms` do `SessionCommand`. */
  block_started_at_ms: number | null;
  destination: {
    host: string;
    user: string | null;
    port: number | null;
    identity_file: string | null;
    proxy_jump: string | null;
  };
  host_id: string | null;
  target: TypedSshTarget;
  /** "Sempre abrir integrado" com host cadastrado: abre direto, sem aviso. */
  open: boolean;
}
export const onTypedSshDetected = (handler: (e: TypedSshDetected) => void): Promise<UnlistenFn> =>
  listen<TypedSshDetected>("ssh-typed://detected", (e) => handler(e.payload));

/** Host ou grupo gravado com sucesso. Sem payload: quem escuta relê as listas. */
export const EVENT_HOSTS_CHANGED = "ssh://hosts-changed";

export const onHostsChanged = (handler: () => void): Promise<UnlistenFn> =>
  listen(EVENT_HOSTS_CHANGED, () => handler());
export const createHost = (input: HostInput, confirmed = false) =>
  invoke<Host>("create_host", { input, confirmed });
export const updateHost = (host: Host, confirmed = false) =>
  invoke<Host>("update_host", { host, confirmed });
/** `socket: null` = nenhum agente configurado nem no login shell. */
export interface AgentKeyListing {
  socket: string | null;
  keys: AgentKey[];
}

/** Chaves que o `ssh` usaria para o alias (ou para um Host ainda sem alias). */
export const listAgentKeys = (alias: string | null) =>
  invoke<AgentKeyListing>("list_agent_keys", { alias });

export type ConnectionTest =
  | { outcome: "ok"; user: string; elapsed_ms: number }
  | { outcome: "host_unknown"; key_type: string; fingerprint: string }
  | { outcome: "passphrase_required" }
  | { outcome: "password_accepted"; elapsed_ms: number }
  | { outcome: "password_not_offered"; methods: string[] }
  | { outcome: "failed"; reason: FailureReason; detail: string }
  | { outcome: "timed_out" };

/** Testa os valores do formulário sem gravar nada (até 30 s). */
export const testHostConnection = (input: HostInput) =>
  invoke<ConnectionTest>("test_host_connection", { input });

// --- SSH Session integrada: o plano da sessão, os chips do servidor ---

/**
 * Por onde a sessão fala (`pty::TransportKind`).
 *
 * `tmux_control` muda o que a TELA pode fazer: num transporte de controle o
 * tmux remoto já responde às consultas do programa (DA, DSR, DECRQM…) e ainda
 * encaminha os bytes crus da consulta ao cliente de controle. A resposta do
 * xterm.js seria a SEGUNDA, e só pode voltar como `send-keys` — digitação no
 * pane.
 */
export type SessionTransport = "raw" | "tmux_control";

export interface SessionTransportEvent {
  /**
   * `string` de propósito, como `IntegrationReason`: um transporte que o core
   * aprender depois desta versão chega sem quebrar o build, e `nextTransport`
   * mantém o estado atual em vez de adivinhar.
   */
  transport: SessionTransport | (string & {});
}

/**
 * O transporte da sessão, anunciado pelo core.
 *
 * Sai duas vezes por sessão no máximo: o estado inicial no spawn e a transição
 * para o protocolo de controle. Não há comando de consulta equivalente ao
 * `session_integration` — quem assinar depois do spawn só vê a transição.
 */
export const onSessionTransport = (
  id: SessionId,
  handler: (transport: string) => void,
): Promise<UnlistenFn> =>
  listen<SessionTransportEvent>(`session://transport/${id}`, (e) =>
    handler(e.payload.transport),
  );

/** `integrated` = o shell remoto subiu com o rc do TYBA; `plain` = terminal cru. */
export type IntegrationState = "integrated" | "plain";

/**
 * Por que a sessão é o que é — o código vem do core (`ssh::IntegrationReason`),
 * a frase é da tela.
 *
 * Tipado como `string` de propósito: um motivo que o core aprender depois desta
 * versão chega aqui sem quebrar o build, e `integrationNotice` tem a linha
 * genérica para ele. Fechar a união trocaria "o app não sabe explicar" por "o
 * app não compila".
 */
export type IntegrationReason =
  | "ok"
  | "host-switch-off"
  | "unsupported-shell"
  | "undetected"
  | "unreachable"
  | "from-before";

/**
 * A SSH Session sobrevive à queda do Cano? (`ssh::Persistence`, regra 13)
 *
 * `unknown` é "o core não conseguiu perguntar" — sem canal, Host de senha sem
 * master, chave desligada. A tela não afirma nada nesse caso: dizer "sem
 * persistência" por falta de resposta seria inventar um fato sobre o servidor.
 */
export type Persistence = "persistent" | "ephemeral" | "unknown";

export interface Integration {
  state: IntegrationState;
  reason: IntegrationReason | (string & {});
  /**
   * Ortogonal ao estado: uma sessão INTEGRADA pode ser efêmera (servidor sem
   * tmux). Opcional porque o evento gravado antes desta versão não o traz — ali
   * vale `unknown`.
   */
  persistence?: Persistence | (string & {});
  /** O shell recusado, quando há um: é o que faz a linha dizer "fish". */
  detail?: string | null;
}

/** O plano da sessão, para quem chega depois do evento (primeira pintura). */
export const sessionIntegration = (id: SessionId) =>
  invoke<Integration | null>("session_integration", { id });

export const onSessionIntegration = (
  id: SessionId,
  handler: (integration: Integration) => void,
): Promise<UnlistenFn> =>
  listen<Integration>(`ssh://integration/${id}`, (e) => handler(e.payload));

/** Os chips vindos do SERVIDOR (regra 23) — nunca os da máquina local. */
export interface RemoteChips {
  cwd: string | null;
  git: { branch: string | null; changed: number };
}

/**
 * O puxão dos chips remotos. `null` é "não agora": sessão que não é SSH, sem
 * canal (regra 25) ou recusada pelo teto de frequência.
 */
export const sessionRemoteChips = (id: SessionId) =>
  invoke<RemoteChips | null>("session_remote_chips", { id });

export const onSessionRemoteChips = (
  id: SessionId,
  handler: (chips: RemoteChips) => void,
): Promise<UnlistenFn> =>
  listen<RemoteChips>(`session://chips/${id}`, (e) => handler(e.payload));

/**
 * Regra 26: o comando que subiu no servidor é um agente?
 *
 * Quem decide é o core, com o mesmo matcher do resto do app — a tela só desenha
 * a faixa.
 */
export const remoteAgentWithoutJail = (id: SessionId, command: string) =>
  invoke<boolean>("remote_agent_without_jail", { id, command });

export const deleteHost = (id: string) => invoke<void>("delete_host", { id });
export const createHostGroup = (input: HostGroupInput) =>
  invoke<HostGroup>("create_host_group", { input });
export const updateHostGroup = (group: HostGroup) =>
  invoke<HostGroup>("update_host_group", { group });
export const deleteHostGroup = (id: string) =>
  invoke<void>("delete_host_group", { id });

// --- Broadcast: uma rajada para N SSH Sessions vivas ---

export type BroadcastVerdict =
  | { outcome: "sent"; targets: number }
  | {
      outcome: "needs_confirmation";
      risk: "green" | "yellow" | "red";
      command: string;
      targets: number;
      line_known: boolean;
    };

/** Tecla crua espelhada: nada executa sem Enter. */
export const broadcastWrite = (ids: SessionId[], data: string) =>
  invoke<void>("broadcast_write", { ids, data: encodeBase64(data) });

/** Enter da rajada. O core recusa vermelho sem `confirmed` — a regra não vive
 * aqui, o webview não consegue burlar. */
export const broadcastSubmit = (
  ids: SessionId[],
  command: string,
  confirmed: boolean,
  lineKnown: boolean,
) =>
  invoke<BroadcastVerdict>("broadcast_submit", {
    ids,
    command,
    confirmed,
    lineKnown,
  });

/** Abre o grupo inteiro como panes de um workspace só — é o que dá sentido
 * visual ao broadcast (digitar uma vez, conferir as N saídas lado a lado). */
export const connectHostGroup = (
  hostIds: string[],
  name: string,
  color: string | null,
  group: string | null,
) =>
  invoke<Session[]>("connect_host_group", { hostIds, name, color, group });

/** A troca no mesmo pane: espelho de `typed_swap::Replaced` no core. */
export interface ReplacedShell {
  at_ms: number;
  /** Veio do "Sempre abrir integrado". */
  auto: boolean;
}

/** O que o "Conectar" fez. Espelha `ConnectHostResult` do core. */
export type ConnectHostResult =
  /** `replaced`: a sessão entrou no pane do shell do `ssh` digitado. */
  | { type: "opened"; session: Session; replaced: ReplacedShell | null }
  /** Já havia conexão a este Host conectando; o core focou o pane dela. */
  | { type: "existing"; session: Session }
  /** O pedido anterior ainda não tem sessão; nada foi aberto. */
  | { type: "already_connecting" };

/** "Conectar" de um Host salvo: sessão + workspace. Idempotente por Host
 * enquanto a conexão está em voo — quem garante é o core. */
export const connectHost = (hostId: string, replace: SessionId | null = null) =>
  invoke<ConnectHostResult>("connect_host", { hostId, replace });

export const reconnectSsh = (id: SessionId) =>
  invoke<void>("reconnect_ssh", { id });

export const resizeSession = (id: SessionId, cols: number, rows: number) =>
  invoke<void>("resize_session", { id, cols, rows });

/**
 * Resposta que separa "carregou e está vazio" de "ainda não carregou".
 *
 * O boot do core roda numa thread, e comando que chega antes dela terminar
 * devolve `ready: false`. Sem essa distinção a UI leria a lista vazia do meio
 * do boot como estado final e desenharia "nenhuma sessão" por cima de vinte
 * sessões que estão voltando.
 */
export interface Loaded<T> {
  ready: boolean;
  value: T;
}

/** O core terminou de carregar. Quem leu `ready: false` reconsulta aqui. */
export const EVENT_APP_READY = "app://ready";

export const listSessions = () =>
  invoke<Loaded<Session[]>>("list_sessions");

export const sessionMarkSeen = (id: SessionId) =>
  invoke<void>("session_mark_seen", { id });

export const disposeSession = (id: SessionId) =>
  invoke<void>("dispose_session", { id });

export type RiskLevel = "green" | "yellow" | "red";
export type ApprovalDecision = "approved" | "denied" | "approved_always";

/** Chave estável (i18n) do motivo de um pedido ser vermelho — `RedReason::key`
 *  no core. A tradução é da interface; o core não manda texto. */
export type RedReasonKey =
  | "sudo"
  | "network"
  | "pipe_to_shell"
  | "recursive_force_remove"
  | "permissions"
  | "git_push"
  | "pr_create"
  | "forge_write"
  | "outside_worktree"
  | "web_access"
  | "claude_config_write";

/** Por que o pedido é vermelho: chave + argumento opcional (o caminho, em
 *  `outside_worktree`; a ação, em `forge_write`). */
export interface RiskReason {
  key: RedReasonKey;
  arg?: string;
}

export interface ApprovalRequest {
  id: number;
  session_id: SessionId;
  /** Texto inteiro até 64 KiB; acima disso termina em `\n…[+N bytes]`. */
  command: string;
  cwd: string | null;
  risk: RiskLevel;
  /** Só no vermelho; `null` nos demais. */
  risk_reason: RiskReason | null;
  context: string | null;
  requested_at_ms: number;
  /** Subagente que pediu; `null` é o agente principal. */
  agent_id?: string | null;
}

export const requestApproval = (
  sessionId: SessionId,
  command: string,
  cwd?: string,
  context?: string,
) =>
  invoke<ApprovalRequest>("request_approval", {
    sessionId,
    command,
    cwd: cwd ?? null,
    context: context ?? null,
  });

export const listApprovals = () =>
  invoke<ApprovalRequest[]>("list_approvals");

export const resolveApproval = (
  id: number,
  decision: ApprovalDecision,
  feedback?: string,
) =>
  invoke<void>("resolve_approval", {
    id,
    decision,
    feedback: feedback?.trim() ? feedback.trim() : null,
  });

export const onApprovalRequested = (
  handler: (request: ApprovalRequest) => void,
): Promise<UnlistenFn> =>
  listen<ApprovalRequest>("approvals://requested", (e) => handler(e.payload));

// --- histórico de notificações (painel Notificações) -----------------------
// O core grava cada evento que merece atenção (pedido, erro, conclusão, limite)
// no SQLite, com segredos mascarados ANTES de gravar, e guarda o lido/não lido.
// A UI monta o texto a partir de `kind` + campos (i18n); nada de frase pronta.

export type NotificationKind =
  /** Pedido de aprovação; `pending` diz se ainda espera decisão. */
  | "approval"
  /** Amarelo do Claude decidido no prompt NATIVO (fora do TYBA). O core só
   *  observa os hooks; a decisão é deduzida (a chamada rodou = aprovado; o
   *  turno seguiu sem ela = negado). Nunca se decide pelo painel. */
  | "native_approval"
  /** Agente parou de trabalhar e voltou ao prompt (running → idle). */
  | "agent_finished"
  /** Turno falhou (`StopFailure`) ou sessão `failed`. Não vem de `exited`:
   *  o core ignora o código de saída (-1 quando foi morto). */
  | "agent_failed"
  /** Limite de uso ≥ 85% (`pct` < 100) ou atingido (`pct` ≥ 100). */
  | "usage_limit"
  /** O agente de uma aba de host (SSH), pelo hook do servidor. Só aviso: o
   *  card tem só "Ir", nunca "Negar". `remote` diz o host e o evento. */
  | "remote_agent";

export interface NotificationRemote {
  host_id: string;
  /** `question`: espera com resumo; `needs_input`: sem (decidido no core). */
  event: "permission" | "question" | "needs_input" | "turn_ended" | "turn_failed";
  /** Só o nome da ferramenta; nunca comando nem caminho. */
  tool_name: string | null;
}

export type NotificationCategory = "request" | "error" | "done" | "info";

export interface NotificationEntry {
  id: number;
  at_ms: number;
  session_id: SessionId;
  /** Título da sessão quando o evento aconteceu (a sessão pode ter morrido). */
  session_title: string;
  /** "claude" | "codex" | nome do agente custom; `null` em shell. */
  agent: string | null;
  kind: NotificationKind;
  /** request = approval pendente; error = agent_failed ou limite atingido;
   *  done = agent_finished ou approval resolvida; info = aviso de limite. */
  category: NotificationCategory;
  /** approval: id do pedido no ApprovalsManager. native_approval: id da
   *  linha deduzida em `approval_history` (outro espaço de ids). */
  approval_id: number | null;
  /** approval: ainda sem decisão. Pedido encerrado sem decisão (o app
   *  reiniciou com ele aberto) fica `pending=false, decision=null`. */
  pending: boolean;
  /** approval: decisão tomada ("approved" | "denied" | "approved_always");
   *  `null` se pendente ou encerrado sem decisão. */
  decision: ApprovalDecision | null;
  risk: RiskLevel | null;
  /** approval: o comando pedido (mascarado, até 2 KiB). */
  command: string | null;
  /** agent_finished: resumo do status idle; agent_failed: motivo (mascarado). */
  detail: string | null;
  usage: { window: "five_hour" | "seven_day"; pct: number; resets_at: number | null } | null;
  /** agent_finished/agent_failed: contagens do turno que a linha fechou.
   *  `null` em linha sem resumo de turno. */
  turn?: TurnCounts | null;
  /** remote_agent: host, evento e ferramenta. */
  remote?: NotificationRemote | null;
  /** Resolver um pedido grava `read=true` (quem decidiu já viu). */
  read: boolean;
}

/** Mais nova primeiro; até 500, dos últimos 7 dias. */
export const notificationsList = () => invoke<NotificationEntry[]>("notifications_list");

/** `ids` = esses; `null` = todas. */
export const notificationsMarkRead = (ids: number[] | null) =>
  invoke<void>("notifications_mark_read", { ids });

/** Mudou algo no histórico (entrou, resolveu, leu): a UI relê a lista. */
export const onNotificationsChanged = (handler: () => void): Promise<UnlistenFn> =>
  listen<null>("notifications://changed", () => handler());

export const onApprovalResolved = (
  handler: (resolved: { id: number; decision: ApprovalDecision }) => void,
): Promise<UnlistenFn> =>
  listen<{ id: number; decision: ApprovalDecision }>(
    "approvals://resolved",
    (e) => handler(e.payload),
  );

export type TabId = string;
export type PaneId = string;
export type SplitKind = "h" | "v";

export type PaneNode =
  | { type: "leaf"; id: PaneId; session_id: SessionId }
  | {
      type: "split";
      id: PaneId;
      split: SplitKind;
      ratio: number;
      first: PaneNode;
      second: PaneNode;
    };

export interface Tab {
  id: TabId;
  title: string | null;
  view: string | null;
  active_pane: PaneId | null;
  root: PaneNode | null;
  /** O pane maximizado na aba (quadro PanesZoomTroca Z2); as regras de
   * quando o zoom cai são do core. */
  zoomed?: PaneId | null;
  created_at: string;
}

export type WorkspaceId = string;
export type WorkspaceKind = "user" | "docker";

export interface Workspace {
  id: WorkspaceId;
  name: string;
  name_locked: boolean;
  repo_root: string | null;
  color: string | null;
  group: string | null;
  kind: WorkspaceKind;
  launch_config_id: LaunchConfigId | null;
  active_tab: TabId | null;
  tabs: Tab[];
  side_view: string | null;
  side_ratio: number;
  side_expanded: boolean;
  /** Telas cheias de Arquivos e Docker (estado do core, não persiste). */
  screens: Screens;
  created_at: string;
}

export type FilesSection = "files" | "search" | "recent";

export interface FileScreenTab {
  /** `editor:<sessão>:<rel>` */
  view: string;
  /** Pré-visualização (itálico): o próximo arquivo aberto assim a substitui. */
  preview: boolean;
}

export interface FilesScreenState {
  section: FilesSection;
  tabs: FileScreenTab[];
  active: string | null;
  recent: string[];
}

export type DockerSection = "containers" | "compose" | "images" | "volumes";
export type ContainerPane = "logs" | "shell" | "files" | "details";

export interface DockerScreenState {
  section: DockerSection;
  container: string | null;
  pane: ContainerPane;
  /** Projeto escolhido na seção Compose. */
  project: string | null;
  /** "Ocultar parados" da seção Compose. */
  hide_stopped: boolean;
}

export type ServicesSection = "ports" | "processes" | "tunnels";

export interface ServicesScreenState {
  section: ServicesSection;
  /** "Só das minhas sessões" (ligado por padrão). */
  only_mine: boolean;
  /** Linha escolhida (o detalhe): porta e pid. */
  selected: { port: number; pid: number } | null;
}

export interface Screens {
  files: FilesScreenState;
  docker: DockerScreenState;
  services: ServicesScreenState;
}

export const filesScreenActivate = (workspace: WorkspaceId, view: string) =>
  invoke<void>("files_screen_activate", { workspace, view });

export const filesScreenPin = (workspace: WorkspaceId, view: string) =>
  invoke<void>("files_screen_pin", { workspace, view });

export const filesScreenClose = (workspace: WorkspaceId, view: string) =>
  invoke<void>("files_screen_close", { workspace, view });

export const filesScreenSection = (workspace: WorkspaceId, section: FilesSection) =>
  invoke<void>("files_screen_section", { workspace, section });

export interface GrepHit {
  path: string;
  /** 1-based */
  line: number;
  /** Já redigido no core. */
  text: string;
}

export interface GrepOutcome {
  hits: GrepHit[];
  truncated: boolean;
}

/** "Buscar no projeto": texto nos arquivos rastreados (`git grep`), só local. */
export const filesGrep = (id: SessionId, query: string, limit?: number) =>
  invoke<GrepOutcome>("files_grep", { id, query, limit: limit ?? null });

export const dockerScreenSection = (workspace: WorkspaceId, section: DockerSection) =>
  invoke<void>("docker_screen_section", { workspace, section });

export const dockerScreenSelect = (workspace: WorkspaceId, container: string | null) =>
  invoke<void>("docker_screen_select", { workspace, container });

export const dockerScreenPane = (workspace: WorkspaceId, pane: ContainerPane) =>
  invoke<void>("docker_screen_pane", { workspace, pane });

export const dockerScreenProject = (workspace: WorkspaceId, project: string | null) =>
  invoke<void>("docker_screen_project", { workspace, project });

export const dockerScreenHideStopped = (workspace: WorkspaceId, hide: boolean) =>
  invoke<void>("docker_screen_hide_stopped", { workspace, hide });

/** Logs/Shell de um serviço do Compose: o container na seção Containers. */
export const dockerScreenShow = (workspace: WorkspaceId, container: string, pane: ContainerPane) =>
  invoke<void>("docker_screen_show", { workspace, container, pane });

/** O shell (`docker exec`) que mora na tela de Docker: devolve a sessão dele. */
export const dockerScreenShell = (containerId: string, host?: string | null) =>
  invoke<SessionId>("docker_screen_shell", { containerId, host: host ?? null });

export interface ImageInfo {
  id: string;
  repository: string;
  tag: string;
  size: string;
  created_since: string;
}

export interface VolumeInfo {
  name: string;
  driver: string;
  mountpoint: string;
}

export const dockerListImages = (host?: string | null) =>
  invoke<ImageInfo[]>("docker_list_images", { host: host ?? null });

export const dockerListVolumes = (host?: string | null) =>
  invoke<VolumeInfo[]>("docker_list_volumes", { host: host ?? null });

export interface LayoutState {
  workspaces: Workspace[];
  active_workspace: WorkspaceId | null;
}

export const layoutState = () => invoke<Loaded<LayoutState>>("layout_state");

/**
 * Tudo que a primeira pintura precisa, numa chamada.
 *
 * Eram 18 `invoke` no mount, 16 deles `get_pref`. Cada comando síncrono do
 * Tauri roda na main thread do macOS — a mesma que desenha o webview —, então
 * "paralelo" no JS vira fila ali. Um comando só tira 18 travessias do caminho
 * crítico da abertura.
 */
export interface BootSnapshot {
  ready: boolean;
  /**
   * Alguma coisa do arranque falhou. O `kind` diz o quê; a `message`, os
   * detalhes.
   *
   * Não-nulo significa que o que veio ao lado pode estar incompleto **por
   * falha**, e não por ausência de dado. Uma vez preenchido, nunca muda.
   *
   * > [!warning] Tem **duas** origens, e elas dizem coisas diferentes:
   * >
   * > 1. `bootThreadDied` — **a thread de boot morreu**: a mensagem é a string
   * >    crua do pânico, e sessões e layout estão vazios. Chega com
   * >    `ready: true`, porque o portão abre mesmo em pânico (senão todo
   * >    comando de escrita pagaria o timeout e a falha viraria lentidão).
   * > 2. `storeDegraded` — **o banco não abriu por inteiro**: ou um passo da
   * >    migração não pegou, ou o arquivo não abriu e esta janela caiu para um
   * >    banco em memória, onde nada do que o usuário fizer será salvo. A
   * >    mensagem é texto em pt-BR para pessoa ler, o boot termina normal, e
   * >    isto é sabido já no `.setup()`, antes da thread de boot: chega com
   * >    **`ready: false`**.
   * >
   * > Ou seja: `bootFailure` pode vir com `ready` em qualquer valor. Quem ler
   * > só um dos dois perde metade dos casos.
   * >
   * > Com as DUAS ao mesmo tempo — banco degradado e thread morta depois —, a
   * > `message` é a primeira (a causa) e o `kind` é o pior (o que se perdeu).
   *
   * Existe porque o evento `app://boot-failed` sofre a mesma corrida de entrega
   * que o `app://ready` — e ao contrário dele, não tinha segunda via.
   */
  bootFailure: BootFailure | null;
  prefs: Record<string, string>;
  sessions: Session[];
  layout: LayoutState;
}

/**
 * De qual das duas origens a falha de arranque veio.
 *
 * > [!warning] O `kind` decide o TÍTULO do aviso, e não é enfeite: as duas
 * > origens pedem frases opostas. Em `bootThreadDied` o app está vazio e o
 * > certo é dizer que sessões e layout podem estar faltando. Em
 * > `storeDegraded` o arranque terminou inteiro — essa mesma frase seria
 * > mentira, e o que pode faltar é o histórico que o banco não tinha para dar.
 *
 * Antes daqui as duas chegavam como uma string só e o front escolhia o mesmo
 * título para ambas. Pela mensagem não dá para distinguir: uma é prosa em
 * pt-BR, a outra é string crua de pânico.
 */
export type BootFailureKind = "bootThreadDied" | "storeDegraded";

export interface BootFailure {
  kind: BootFailureKind;
  /** Corpo do aviso, nunca o título — quem escolhe o título é o `kind`. */
  message: string;
}

export const bootSnapshot = () => invoke<BootSnapshot>("boot_snapshot");

/**
 * A resposta do POLL do boot: o portão, e só.
 *
 * Existe separada do `boot_snapshot` porque o poll repete a cada 150ms
 * enquanto o boot não termina — e o snapshot completo roda `store.prefs()`,
 * tomando o mesmo mutex que a thread de boot está usando. O poll disputava o
 * lock com a coisa que ele está esperando terminar.
 *
 * `loaded` é **ausente**, não vazio, enquanto `ready` for falso: vazio é
 * indistinguível de "carregou e não tem", que é a confusão que o `Loaded`
 * existe para desfazer. Assim quem esquecer de olhar o `ready` quebra, em vez
 * de desenhar "nenhuma sessão" por cima de vinte que estão voltando.
 */
export interface BootGate {
  ready: boolean;
  bootFailure: BootFailure | null;
  loaded: { sessions: Session[]; layout: LayoutState } | null;
}

export const bootGate = () => invoke<BootGate>("boot_gate");

export type LaunchConfigId = string;
export type SlotId = string;

export type SlotNode =
  | { type: "leaf"; id: PaneId; slot_id: SlotId }
  | {
      type: "split";
      id: PaneId;
      split: SplitKind;
      ratio: number;
      first: SlotNode;
      second: SlotNode;
    };

export interface LaunchSlot {
  id: SlotId;
  name: string;
  kind: SessionKind;
  cwd_rel: string | null;
  isolate: boolean;
  initial_prompt: string | null;
  /** Alias do modelo do agente Claude: `opus`, `sonnet` ou `haiku`. Outro
   * valor é recusado no save; fora de agente Claude é ignorado. */
  model?: string | null;
  /** Só shell: o `initial_prompt` é um comando digitado e enviado ao abrir.
   * Em agente é ignorado — o prompt chega escrito, esperando o Enter. */
  run_on_open?: boolean;
}

export interface LaunchConfigTab {
  id: TabId;
  title: string | null;
  root: SlotNode;
}

export interface LaunchConfig {
  id: LaunchConfigId;
  name: string;
  slug: string;
  repo_root: string;
  source: "local";
  slots: LaunchSlot[];
  tabs: LaunchConfigTab[];
  created_at: string;
  updated_at: string;
}

export interface LaunchConfigDraft {
  name: string;
  repo_root: string;
  slots: LaunchSlot[];
  tabs: LaunchConfigTab[];
}

export interface SavedLaunchConfig {
  id: LaunchConfigId;
  slug: string;
  secret_warnings: string[];
}

export interface SlotFailure {
  slot: string;
  message: string;
}

export interface AppliedLaunchConfig {
  workspace_id: WorkspaceId;
  reused: boolean;
  failures: SlotFailure[];
}

export interface SnapshotSeed {
  name: string;
  repo_root: string;
  slots: LaunchSlot[];
  tabs: LaunchConfigTab[];
}

export const listLaunchConfigs = () =>
  invoke<LaunchConfig[]>("list_launch_configs");

export const applyLaunchConfig = (
  id: LaunchConfigId,
  cols: number,
  rows: number,
  clean?: boolean,
) =>
  invoke<AppliedLaunchConfig>("apply_launch_config", {
    id,
    clean: clean ?? null,
    cols,
    rows,
  });

export const saveLaunchConfig = (
  draft: LaunchConfigDraft,
  id?: LaunchConfigId,
) => invoke<SavedLaunchConfig>("save_launch_config", { id: id ?? null, draft });

export const deleteLaunchConfig = (id: LaunchConfigId) =>
  invoke<void>("delete_launch_config", { id });

export const launchConfigSeed = (workspaceId?: WorkspaceId) =>
  invoke<SnapshotSeed>("launch_config_seed", {
    workspaceId: workspaceId ?? null,
  });

export interface LaunchConfigPrefill {
  session_id: SessionId;
  prompt: string;
  /** `true` só para slot de shell com `run_on_open`: o comando é enviado. */
  submit: boolean;
}

export const onLaunchConfigPrefill = (
  handler: (payload: LaunchConfigPrefill) => void,
): Promise<UnlistenFn> =>
  listen<LaunchConfigPrefill>(
    "launch-config://prefill",
    (e) => handler(e.payload),
  );

/** Identidade junto na criação: renomear/colorir/agrupar depois faz a sidebar
 * piscar entre os estados intermediários. */
export interface WorkspaceTag {
  lock_name?: boolean;
  color?: string | null;
  group?: string | null;
}

export const createWorkspace = (
  name: string,
  repoRoot: string | null,
  sessionId: SessionId,
  tag?: WorkspaceTag,
) =>
  invoke<WorkspaceId>("create_workspace", {
    name,
    repoRoot,
    sessionId,
    tag: tag ?? null,
  });

export const closeWorkspace = (id: WorkspaceId) =>
  invoke<void>("close_workspace", { id });

export const activateWorkspace = (id: WorkspaceId) =>
  invoke<void>("activate_workspace", { id });

export const renameWorkspace = (id: WorkspaceId, name: string) =>
  invoke<void>("rename_workspace", { id, name });

export const setWorkspaceColor = (id: WorkspaceId, color: string | null) =>
  invoke<void>("set_workspace_color", { id, color });

export const setWorkspaceGroup = (id: WorkspaceId, group: string | null) =>
  invoke<void>("set_workspace_group", { id, group });

export interface RepoStatus {
  dirty: boolean;
  changed: number;
  insertions: number;
  deletions: number;
}

/** ⌘⇧N. Devolve o id (label) da janela nova. */
export const newWindow = () => invoke<string>("new_window");

/** Janela separada (item 21 da 2.2). Uma janela na lista. */
export interface WindowSummary {
  id: string;
  name: string;
  /** Quantas sessões ela tem. */
  sessions: number;
}

/** As janelas como esta janela as vê (evento `windows://changed`). */
export interface WindowsView {
  /** O id (label) desta janela. */
  id: string;
  /** `null`: janela fora da conta (o splash). */
  name: string | null;
  /** O nome vai no cabeçalho: só com 2+ janelas. */
  show_name: boolean;
  /** As sessões que a lateral desta janela lista, na ordem da lateral.
   * Com a janela separada desligada, todas. */
  sessions: WorkspaceId[];
  windows: WindowSummary[];
  /** O id da janela dona de cada sessão (a seção Agentes mostra o nome). */
  owners: Record<WorkspaceId, string>;
  /** A janela separada está ligada no core. */
  separate: boolean;
}

/** O que fechar a janela pede (evento `windows://close-asked`). */
export interface WindowClosePlan {
  id: string;
  sessions: WorkspaceId[];
  /** É a última janela: fecha sem perguntar. */
  last: boolean;
  /** Para onde as sessões podem ir; a primeira é a sugerida. */
  targets: { id: string; name: string; number: number }[];
}

export type WindowCloseResolution =
  | { kind: "move"; to: string }
  | { kind: "kill" };

export const windowsState = () => invoke<WindowsView>("windows_state");

export const windowOfWorkspace = (id: WorkspaceId) =>
  invoke<string | null>("window_of_workspace", { id });

/** Nome em branco volta ao "Janela N". */
export const renameWindow = (id: string, name: string) =>
  invoke<void>("rename_window", { id, name });

/** "Mover para janela"; `to` nulo = "Nova janela" (abre sem tirar o foco).
 * Devolve o id da janela de destino (o "Ir" do toast). */
export const moveWorkspaceToWindow = (id: WorkspaceId, to: string | null) =>
  invoke<string>("move_workspace_to_window", { id, to });

export const closeWindowPlan = (id: string) =>
  invoke<WindowClosePlan>("close_window_plan", { id });

/** A resposta do diálogo de fechar janela ("Cancelar" não chama nada). */
export const closeWindow = (id: string, resolution: WindowCloseResolution) =>
  invoke<void>("close_window", { id, resolution });

/** Só a vista desta janela: o core manda a cada janela a dela. */
export const onWindowsChanged = (
  handler: (view: WindowsView) => void,
): Promise<UnlistenFn> =>
  getCurrentWebviewWindow().listen<WindowsView>("windows://changed", (e) =>
    handler(e.payload),
  );

/** Fechar esta janela pede a resposta do dono (só com a janela separada). */
export const onWindowCloseAsked = (
  handler: (plan: WindowClosePlan) => void,
): Promise<UnlistenFn> =>
  getCurrentWebviewWindow().listen<WindowClosePlan>(
    "windows://close-asked",
    (e) => handler(e.payload),
  );

export const createTab = (sessionId: SessionId, workspaceId?: WorkspaceId) =>
  invoke<TabId>("create_tab", {
    sessionId,
    workspaceId: workspaceId ?? null,
  });

export interface EditorInfo {
  id: string;
  name: string;
  path: string;
  terminal: boolean;
}

export const listEditors = () => invoke<EditorInfo[]>("list_editors");

export const getPref = (key: string) =>
  invoke<string | null>("get_pref", { key });

export const setPref = (key: string, value: string) =>
  invoke<void>("set_pref", { key, value });

/** Review r1 (v0.6.2), MAJOR: chamar SÓ quando o toast de
 * `FilhoDesconhecidoEmClaude` foi de fato dispensado (renderizado e
 * fechado) -- marca os nomes como avisados de vez no core, pra não
 * re-gritar depois de um restart. Nunca chamar na mera detecção do
 * evento. */
export const ackDriftWarning = (names: string[]) =>
  invoke<void>("ack_drift_warning", { names });

export const closeTab = (id: TabId) => invoke<void>("close_tab", { id });

export const activateTab = (id: TabId) => invoke<void>("activate_tab", { id });

export const moveTab = (id: TabId, to: number) =>
  invoke<void>("move_tab", { id, to });

/** A ordem da lista lateral: `id` vai para antes de `anchor` (depois, com
 * `after`), só no mesmo grupo. */
export const moveWorkspace = (id: WorkspaceId, anchor: WorkspaceId, after: boolean) =>
  invoke<void>("move_workspace", { id, anchor, after });

export const openSessionInTab = (sessionId: SessionId) =>
  invoke<void>("open_session_in_tab", { sessionId });

export const splitPane = (
  paneId: PaneId,
  kind: SplitKind,
  sessionId: SessionId,
) => invoke<PaneId>("split_pane", { paneId, kind, sessionId });

export const closePane = (paneId: PaneId) =>
  invoke<void>("close_pane", { paneId });

/** Pane ou aba fechada que o core guarda (parada) à espera do "Desfazer". */
export interface ParkedNotice {
  id: string;
  what: "pane" | "tab";
  /** O pane fechado, que volta com o mesmo id (fechamento de pane). */
  pane: string | null;
  hold_ms: number;
}

/** "Desfazer" do toast: o core retoma o processo e recoloca no lugar. */
export const undoClose = (id: string) => invoke<void>("undo_close", { id });

/** Só o desta janela: com a janela separada o core manda à dona do pane. */
export const onParked = (
  handler: (notice: ParkedNotice) => void,
): Promise<UnlistenFn> =>
  getCurrentWebviewWindow().listen<ParkedNotice>("layout://parked", (e) =>
    handler(e.payload),
  );

/** O guardado saiu da espera (desfeito, prazo vencido, processo morto). */
export const onUnparked = (
  handler: (id: string) => void,
): Promise<UnlistenFn> =>
  listen<string>("layout://unparked", (e) => handler(e.payload));

export const focusPane = (paneId: PaneId) =>
  invoke<void>("focus_pane", { paneId });

export type PaneDirection = "left" | "right" | "up" | "down";

/** Maximiza o pane (ou desfaz); devolve se ficou com zoom. */
export const togglePaneZoom = (paneId: PaneId) =>
  invoke<boolean>("toggle_pane_zoom", { paneId });

export const swapPanes = (a: PaneId, b: PaneId) =>
  invoke<void>("swap_panes", { a, b });

/** Troca com o vizinho daquele lado (sem lado: o primeiro que houver). */
export const swapPaneWithNeighbor = (paneId: PaneId, direction: PaneDirection | null) =>
  invoke<PaneId | null>("swap_pane_with_neighbor", { paneId, direction });

export const movePane = (paneId: PaneId, anchorId: PaneId, side: PaneDirection) =>
  invoke<void>("move_pane", { paneId, anchorId, side, share: null });

/** Leva o pane para outra aba, ou para uma aba nova (`null`). */
export const movePaneToTab = (paneId: PaneId, tabId: TabId | null) =>
  invoke<void>("move_pane_to_tab", { paneId, tabId });

export const focusDirection = (direction: PaneDirection) =>
  invoke<PaneId | null>("focus_direction", { direction });

export const focusBack = () => invoke<PaneId | null>("focus_back");

export const setSplitRatio = (paneId: PaneId, ratio: number, commit = true) =>
  invoke<void>("set_split_ratio", { paneId, ratio, commit });

export const closeSideView = (workspaceId: WorkspaceId) =>
  invoke<void>("close_side_view", { workspaceId });

export const setSideViewExpanded = (workspaceId: WorkspaceId, expanded: boolean) =>
  invoke<void>("set_side_view_expanded", { workspaceId, expanded });

export const setSideViewRatio = (
  workspaceId: WorkspaceId,
  ratio: number,
  commit = true,
) => invoke<void>("set_side_view_ratio", { workspaceId, ratio, commit });

/** O core terminou de carregar. Quem leu `ready: false` reconsulta aqui. */
export const onAppReady = (handler: () => void): Promise<UnlistenFn> =>
  listen(EVENT_APP_READY, () => handler());

/**
 * A thread de boot do core morreu de pânico antes de terminar.
 *
 * Vem sempre seguido de `app://ready`: o portão abre de todo jeito, senão todo
 * comando de escrita pagaria o timeout de espera e a falha viraria lentidão. O
 * snapshot que se reconsultar depois disto estará incompleto — sem sessões, sem
 * layout, ou pela metade.
 *
 * É ESTE evento que diz que o vazio é falha, e não ausência de dado. Sem
 * consumi-lo, um boot que morreu é indistinguível de um app sem sessão nenhuma.
 */
export const onBootFailed = (
  handler: (failure: BootFailure) => void,
): Promise<UnlistenFn> =>
  listen<BootFailure>("app://boot-failed", (e) => handler(e.payload));

/** Só o layout desta janela: o core manda a cada janela o dela, com a sessão
 * ativa dela (S3). */
export const onLayoutChanged = (
  handler: (state: LayoutState) => void,
): Promise<UnlistenFn> =>
  getCurrentWebviewWindow().listen<LayoutState>("layout://changed", (e) =>
    handler(e.payload),
  );

export type SubagentStatus = "starting" | "running" | "done";

export interface SubagentRun {
  agent_id: string | null;
  agent_type: string;
  description: string;
  status: SubagentStatus;
  started_at_ms: number;
  ended_at_ms: number | null;
  summary: string | null;
  interrupted: boolean;
  /** Acabou parado (`blocked`): não concluiu nem foi interrompido. */
  blocked?: boolean;
  /** Rodada do nó (1, 2, …), contada pelo core. */
  round: number;
  /** Ferramenta em curso (`Bash`, `Read`…), pelo core; ausente se parado. */
  activity_tool?: string | null;
  /** Argumento curto da ferramenta (comando, caminho), redigido pelo core. */
  activity_detail?: string | null;
  /** Quando a ação em curso começou (ms). */
  activity_at_ms?: number | null;
  /** Ações anteriores, mais nova primeiro (até 2), redigidas pelo core. */
  recent_activity?: { tool: string; detail: string | null; at_ms: number }[];
  /** Subagente que abriu este; ausente quando foi o agente principal. */
  parent_agent_id?: string | null;
}

export interface SubagentSnapshot {
  focused: string | null;
  /** O detalhe acompanha a rodada (o core troca `focused` sozinho). */
  following: boolean;
  subagents: SubagentRun[];
}

export interface SubagentsChanged {
  session_id: SessionId;
  focused: string | null;
  following: boolean;
  subagents: SubagentRun[];
}

export type TranscriptKind =
  | "assistant_text"
  | "tool_use"
  | "tool_result"
  | "user_text";

export interface TranscriptEntry {
  seq: number;
  kind: TranscriptKind;
  /** Resumo de uma linha (achatado e cortado). */
  text: string;
  tool_name?: string | null;
  ts?: string | null;
  /** Casa o `tool_result` com o seu `tool_use`. */
  tool_use_id?: string | null;
  /** Argumento inteiro da ferramenta, redigido pelo core. */
  detail?: string | null;
  /** Diff de Edit/MultiEdit/Write, redigido pelo core. No `tool_use` vem
   * montado do input; no `tool_result`, com número de linha. */
  diff?: EntryDiff | null;
  /** Cauda da saída (até 200 linhas), redigida pelo core. */
  output_lines?: string[] | null;
  /** Linhas da saída inteira, antes do teto. */
  output_total?: number | null;
  is_error?: boolean;
  /** Lista de testes de um Bash que rodou um executor conhecido, montada
   * pelo core da saída inteira já redigida. */
  tests?: TestReport | null;
  /** O Bash roda um executor de testes conhecido (a lista vem no fim). */
  runs_tests?: boolean;
  /** O texto é o relatório que um subagente devolveu a quem o abriu; `name`
   * é a descrição dele (ou o tipo), já escolhida pelo core. */
  report?: EntryReport | null;
}

export interface EntryReport {
  agent_id: string | null;
  name: string | null;
  /** O core só manda em aviso de fim com `status` conhecido. `"finished"`: a
   * entrada é só o aviso, sem relatório. `"finished_report"`: o filho
   * terminou sem handback e o texto da entrada é o relatório dele. */
  kind?: "finished" | "finished_report";
  /** O `<status>` do aviso de fim: `completed`, `failed`, `killed`, `blocked`
   * ou um que o Claude Code acrescente depois (esse vem sem `kind`). */
  status?: string;
  /** Quanto o filho rodou; ausente quando o aviso não traz. */
  duration_ms?: number;
}

export interface TestReport {
  /** `cargo`, `bun`, `vitest`, `jest`, `pytest` ou `go`. */
  runner: string;
  total: number;
  passed: number;
  failed: number;
  duration?: string | null;
  /** Quantos arquivos ou módulos rodaram; 0 quando não se sabe. */
  groups_total: number;
  /** Com falha primeiro; arquivo ou módulo, o que o executor der. O de
   * nome vazio junta as falhas sem arquivo conhecido. */
  groups: TestGroup[];
}

export interface TestGroup {
  name: string;
  passed?: number | null;
  total?: number | null;
  failed: number;
  failures: { name: string; error?: string | null }[];
}

/** Cada linha começa com `+`, `-` ou espaço (contexto). */
export interface EntryDiff {
  lines: string[];
  total: number;
  added: number;
  removed: number;
  /** Número de linha de cada linha (só com o `structuredPatch`). */
  numbers?: number[] | null;
}

export interface SubagentTranscript {
  entries: TranscriptEntry[];
  cursor: number;
  complete: boolean;
}

export interface SubagentTranscriptEvent {
  session_id: SessionId;
  agent_id: string;
  entries: TranscriptEntry[];
  cursor: number;
}

export const listSubagents = (sessionId: SessionId) =>
  invoke<SubagentSnapshot>("list_subagents", { sessionId });

export const focusSubagent = (sessionId: SessionId, agentId: string) =>
  invoke<SubagentSnapshot>("focus_subagent", { sessionId, agentId });

/** Abre ou fecha a fila de agentes no workspace ativo. */
export const toggleAgentQueue = () => invoke<void>("toggle_agent_queue");

export const openAgentsPanel = (id: SessionId) =>
  invoke<void>("open_agents_panel", { id });

/** Aba da gaveta Fila/Agentes escolhida pelo dono (quadro 4C). */
export type DrawerTab = "queue" | "agents" | "turn";

/** A gaveta Fila/Agentes de uma sessão, como o core a decide (4A′–4E). */
export interface DrawerState {
  session_id: SessionId;
  open: boolean;
  /** A aba que o dono escolheu; `null` segue a regra (`drawerTab`). */
  tab: DrawerTab | null;
  /** O dono já abriu a gaveta depois que a rodada assentou: a pílula larga
   * o ✓ (ou o vermelho). */
  outcome_seen: boolean;
}

export const agentsDrawerList = () => invoke<DrawerState[]>("agents_drawer_list");

export const onAgentsDrawerChanged = (
  handler: (state: DrawerState) => void,
): Promise<UnlistenFn> =>
  listen<DrawerState>("agents-drawer://changed", (e) => handler(e.payload));

export const agentsDrawerOpen = (sessionId: SessionId, tab: DrawerTab | null = null) =>
  invoke<void>("agents_drawer_open", { sessionId, tab });

export const agentsDrawerCollapse = (sessionId: SessionId) =>
  invoke<void>("agents_drawer_collapse", { sessionId });

export const agentsDrawerTab = (sessionId: SessionId, tab: DrawerTab) =>
  invoke<void>("agents_drawer_tab", { sessionId, tab });

/** Mouse em cima ou foco dentro da gaveta: o core adia o recolhimento. */
export const agentsDrawerPresence = (sessionId: SessionId, present: boolean) =>
  invoke<void>("agents_drawer_presence", { sessionId, present });

/** Mouse em cima ou foco dentro do detalhe do subagente: o core adia o
 *  fechamento do fim da rodada. */
export const agentsDetailPresence = (sessionId: SessionId, present: boolean) =>
  invoke<void>("agents_detail_presence", { sessionId, present });

/** Onde e com quê o subagente roda, pelo core (JSONL + git da pasta). */
export interface SubagentContext {
  model: string | null;
  cwd: string | null;
  folder: string | null;
  is_worktree: boolean;
  branch: string | null;
  /** `null` na pasta do claude principal: ali a conta seria de todo mundo. */
  changed_files: number | null;
}

export const subagentContext = (sessionId: SessionId, agentId: string) =>
  invoke<SubagentContext>("subagent_context", { sessionId, agentId });

export const subagentTranscript = (
  sessionId: SessionId,
  agentId: string,
  cursor: number | null,
) =>
  invoke<SubagentTranscript>("subagent_transcript", {
    sessionId,
    agentId,
    cursor,
  });

/** Espelho de `agent::subagent_brief::StepKind`: o traço de cada passo. */
export type BriefStep = "read" | "search" | "edit" | "run" | "fail" | "now";

export interface BriefFile {
  path: string;
  /** Relativo à pasta da sessão quando está dentro dela. */
  display: string;
  added: number;
  removed: number;
}

export interface BriefOverlap {
  path: string;
  display: string;
  with_agent_id: string;
  with_description: string;
}

/** A ficha de um subagente, montada pelo core (quadro SubagenteNoPane22). */
export interface SubagentBrief {
  agent_id: string;
  files: BriefFile[];
  added: number;
  removed: number;
  tests: TestReport | null;
  errors: number;
  steps: BriefStep[];
  last_text: string | null;
  last_activity_ms: number;
  /** Rodando sem ação nova há mais de 90 s: há quanto (ms). */
  stuck_ms: number | null;
  overlaps: BriefOverlap[];
}

export interface RoundBrief {
  round: number;
  at_ms: number;
  briefs: SubagentBrief[];
}

export const subagentRoundBrief = (sessionId: SessionId) =>
  invoke<RoundBrief | null>("subagent_round_brief", { sessionId });

export const onSubagentsChanged = (
  handler: (p: SubagentsChanged) => void,
): Promise<UnlistenFn> =>
  listen<SubagentsChanged>("subagents://changed", (e) => handler(e.payload));

export const onSubagentTranscript = (
  handler: (p: SubagentTranscriptEvent) => void,
): Promise<UnlistenFn> =>
  listen<SubagentTranscriptEvent>("subagents://transcript", (e) =>
    handler(e.payload),
  );

export interface RepoSnapshot {
  ahead: number | null;
  behind: number | null;
  /** `origin/main`; `null` sem upstream. */
  upstream: string | null;
  root: string;
  branch: string | null;
  status: RepoStatus | null;
}

export const repoSnapshots = () =>
  invoke<RepoSnapshot[]>("repo_snapshots");

export const sessionCwd = (id: SessionId) =>
  invoke<SessionCwd | null>("session_cwd", { id });

export const onRepoReconciled = (
  handler: (snapshots: RepoSnapshot[]) => void,
): Promise<UnlistenFn> =>
  listen<RepoSnapshot[]>("repo://reconciled", (e) => handler(e.payload));

export const onRepoChanged = (
  handler: (snapshot: RepoSnapshot) => void,
): Promise<UnlistenFn> =>
  listen<RepoSnapshot>("repo://changed", (e) => handler(e.payload));

export function paneSession(node: PaneNode, pane: PaneId): SessionId | null {
  if (node.type === "leaf") return node.id === pane ? node.session_id : null;
  return paneSession(node.first, pane) ?? paneSession(node.second, pane);
}

export function leafSessions(node: PaneNode): SessionId[] {
  if (node.type === "leaf") return [node.session_id];
  return [...leafSessions(node.first), ...leafSessions(node.second)];
}

export type PathStatus = "ok" | "missing" | "denied" | "unsupported";

export interface ContainerInfo {
  id: string;
  name: string;
  image: string;
  state: string;
  status: string;
  ports: string;
  compose_project: string | null;
  compose_working_dir: string | null;
  service: string | null;
  config_files: string | null;
  working_dir_status: PathStatus | null;
  compose_file_status: PathStatus | null;
  /** Do projeto compose do repo pedido (o core decide, regra do `filter_project`). */
  in_repo: boolean;
}

export type ComposeOp = "up" | "down" | "restart";

/** `host` = alias SSH (materializado no ssh_config); ausente = máquina local. */
export const dockerAvailable = (host?: string | null) =>
  invoke<boolean>("docker_available", { host: host ?? null });

export const dockerListContainers = (
  repoRoot: string | null,
  all: boolean,
  host?: string | null,
) =>
  invoke<ContainerInfo[]>("docker_list_containers", {
    repoRoot,
    all,
    host: host ?? null,
  });

export const openViewTab = (view: string) =>
  invoke<void>("open_view_tab", { view });

export interface ApprovalTotals {
  requested: number;
  auto_approved: number;
  human_decided: number;
  denied: number;
  auto_approved_pct: number;
  human_decided_pct: number;
  denied_pct: number;
  /** `null` = ninguém decidiu nada no período (não é zero). */
  median_human_ms: number | null;
}

export interface CommandStat {
  command: string;
  requests: number;
  risk: RiskLevel;
  approved: number;
  approval_rate: number;
}

export interface SessionStat {
  session_id: string;
  title: string;
  commands: number;
  approvals: number;
  total_ms: number;
}

export interface AgentStats {
  totals: ApprovalTotals;
  commands: CommandStat[];
  sessions: SessionStat[];
  repos: string[];
}

/**
 * Estatísticas de agente já agregadas em SQL, no core.
 *
 * `days` é a janela (`null` = tudo) e o corte em epoch ms sai do relógio do
 * core, não daqui: contar "os últimos 7 dias" no webview daria um recorte
 * diferente do que o banco filtrou.
 */
export const agentStats = (days: number | null, repoRoot: string | null) =>
  invoke<AgentStats>("agent_stats", { days, repoRoot });

export const dockerRemoveContainer = (
  containerId: string,
  host?: string | null,
) => invoke<void>("docker_remove_container", { containerId, host: host ?? null });

export type ContainerOp = "start" | "restart" | "stop";

export interface ContainerUsage {
  id: string;
  cpu_percent: number | null;
  mem_bytes: number | null;
}

export interface ExitReason {
  id: string;
  oom_killed: boolean;
  exit_code: number | null;
}

export interface PanelUsage {
  usage: ContainerUsage[];
  exits: ExitReason[];
}

/** CPU/RAM (`docker stats`) e motivo de saída — só o painel Docker aberto pede. */
export const dockerPanelUsage = (exited: string[], host?: string | null) =>
  invoke<PanelUsage>("docker_panel_usage", { exited, host: host ?? null });

export const dockerContainerOp = (
  containerId: string,
  op: ContainerOp,
  host?: string | null,
) =>
  invoke<void>("docker_container_op", { containerId, op, host: host ?? null });

export const dockerOpenDesktop = () =>
  invoke<void>("docker_open_desktop");

/** Roda o compose sem terminal e resolve quando ele termina. */
export const dockerComposeOp = (project: string, op: ComposeOp) =>
  invoke<void>("docker_compose_op", { project, op });

/** Compose de um projeto, no core: op rodando agora e motivo da última falha. */
export type ComposeRun = {
  /** Identidade da execução (cresce a cada compose). */
  run: number;
  /** Pasta do projeto (resolvida pelo core). */
  working_dir: string | null;
  op: ComposeOp | null;
  /** A op da última execução (rodando ou terminada). */
  last_op: ComposeOp | null;
  error: string | null;
  /** Últimas linhas da saída (já redigidas pelo core). */
  output: string[];
  /** Linhas recebidas na execução, inclusive as cortadas do começo. */
  total: number;
};

/** Lote de saída do compose: `start` é a posição da primeira linha em `total`. */
export type ComposeOutput = {
  project: string;
  run: number;
  op: ComposeOp;
  start: number;
  lines: string[];
};

export const onComposeOutput = (handler: (batch: ComposeOutput) => void): Promise<UnlistenFn> =>
  listen<ComposeOutput>("docker-compose-output", (e) => handler(e.payload));

/** Um arquivo compose, só leitura (`index` em `config_files`). */
export const dockerComposeFile = (project: string, index: number) =>
  invoke<{ path: string; text: string }>("docker_compose_file", { project, index });

/** Projetos que já rodaram compose nesta execução do app (só local). */
export const dockerComposeRuns = () =>
  invoke<Record<string, ComposeRun>>("docker_compose_runs");

export const dockerOpenProject = (project: string) =>
  invoke<void>("docker_open_project", { project });

/** Abre o compose do projeto, só leitura, na tela de Arquivos da sessão. */
export const dockerOpenComposeFile = (session: SessionId, project: string) =>
  invoke<void>("docker_open_compose_file", { session, project });

export type ThemeMode = "dark" | "light" | "system";
export type ThemeBase = "dark" | "light";

export interface TerminalPalette {
  background: string;
  foreground: string;
  cursor: string;
  cursorAccent?: string;
  selectionBackground?: string;
  ansi: string[];
}

export interface Theme {
  id: string;
  name: string;
  base: ThemeBase;
  builtin: boolean;
  ui: Record<string, string>;
  terminal: TerminalPalette;
}

export interface ThemeState {
  mode: ThemeMode;
  dark: Theme;
  light: Theme;
}

export const listThemes = () => invoke<Theme[]>("list_themes");

export const getThemeState = () => invoke<ThemeState>("get_theme_state");

export const setThemeModeCmd = (mode: ThemeMode) =>
  invoke<void>("set_theme_mode", { mode });

export const setThemeSlot = (base: ThemeBase, id: string) =>
  invoke<void>("set_theme_slot", { base, id });

export const importThemeCmd = (path: string) =>
  invoke<Theme>("import_theme", { path });

/** Avisos vigentes do `~/.tyba/config.toml` (segunda via do evento). */
export const configWarnings = () => invoke<string[]>("config_warnings");

/** O core aplicou o `config.toml` e as prefs que moram nele mudaram. */
export const onConfigPrefs = (
  handler: (prefs: Record<string, string>) => void,
): Promise<UnlistenFn> =>
  listen<Record<string, string>>("config://prefs", (e) => handler(e.payload));

/** Aviso sobre o layout salvo no daemon (S2b-2b), em pt-BR, pronto para o toast. */
export const onLayoutNotice = (
  handler: (message: string) => void,
): Promise<UnlistenFn> =>
  listen<string>("layout://registry-notice", (e) => handler(e.payload));

/** Avisos do `config.toml`, em pt-BR, prontos para o toast. */
export const onConfigWarnings = (
  handler: (warnings: string[]) => void,
): Promise<UnlistenFn> =>
  listen<string[]>("config://warnings", (e) => handler(e.payload));

export const onThemeChanged = (
  handler: (state: ThemeState) => void,
): Promise<UnlistenFn> =>
  listen<ThemeState>("theme://changed", (e) => handler(e.payload));

/** Id do ícone do app em vigor; a lista mora em `./appIcon`. */
export const getAppIcon = () => invoke<string>("get_app_icon");
export const setAppIcon = (id: string) => invoke<void>("set_app_icon", { id });
export const onAppIconChanged = (
  handler: (id: string) => void,
): Promise<UnlistenFn> =>
  listen<string>("config://app-icon", (e) => handler(e.payload));

export const setAppMenu = (spec: MenuSpec) =>
  invoke<void>("set_app_menu", { spec });

/**
 * O que o Enter da linha do TYBA fez. `incomplete`: o core julgou o comando
 * pela metade (`ls \`, aspas abertas, heredoc sem terminador) e NÃO escreveu
 * nada no PTY — a caixa quebra a linha no caret.
 */
export type ShellSubmit = "sent" | "incomplete" | { ask: SnippetAsk };

/** Um campo do pedido de segredo (quadro D2). O segredo vem sempre vazio. */
export interface SnippetAskField {
  name: string;
  secret: boolean;
  value: string;
}

/**
 * Snippet com segredo chamado pelo nome: o core NÃO escreveu nada no PTY. O
 * diálogo pede o segredo mascarado e quem roda é o `runSnippet`.
 */
export interface SnippetAsk {
  snippetId: string;
  name: string;
  description: string | null;
  command: string;
  fields: SnippetAskField[];
  /** De repositório: escrito por outra pessoa, e o diálogo avisa. */
  source: SnippetSource;
  /** A pasta do repositório, quando veio de lá. */
  repo: string | null;
}

/** Roda o snippet com os valores do diálogo. Quem escreve no PTY é o core. */
export const runSnippet = (
  id: SessionId,
  snippetId: string,
  values: [string, string][],
) => invoke<void>("run_snippet", { id, snippetId, values });

/** "Vai rodar": o comando com os campos e o segredo mascarado. */
export const snippetAskPreview = (command: string, values: [string, string][]) =>
  invoke<string>("snippet_ask_preview", { command, values });

export const submitShellLine = (id: SessionId, text: string) =>
  invoke<ShellSubmit>("submit_shell_line", { id, text });

export const writeControl = (id: SessionId, bytes: string) =>
  invoke<void>("write_control", { id, bytes });

export interface CommandSuggestion {
  command: string;
  /** Nunca saiu com exit code 0: serve para o ghost text, não para a lista. */
  failed: boolean;
  kind: "history" | "snippet";
  label: string | null;
}

export const suggestCommands = (
  query: string,
  cwd: string | null,
  repoRoot: string | null,
) => invoke<CommandSuggestion[]>("suggest_commands", { query, cwd, repoRoot });

export const completePath = (cwd: string, token: string) =>
  invoke<string[]>("complete_path", { cwd, token });

export interface LineSuggestions {
  /** Em ordem de execução, o mais recente primeiro. */
  commands: CommandSuggestion[];
  /** O comando do cinza, por frecência — outra ordem que a da lista. */
  ghost: string | null;
  paths: string[];
  arguments: ArgumentSuggestion[];
  binaries: BinarySuggestion[];
}

/** Um argumento — de provedor, do histórico, ou da base de specs. */
export interface ArgumentSuggestion {
  value: string;
  /** Só a base conhece; provedor e histórico vêm sem. */
  description: string | null;
  /** Quantas vezes o histórico já rodou este passo; 0 = nunca. */
  uses: number;
  /** `subcommand` ou `option` quando vem da base. */
  kind: string | null;
  /** A forma longa da mesma flag (`--message` para `-m`). */
  alias: string | null;
}

/** Um comando que existe na sessão — do `$PATH` ou contado pelo shell. */
export interface BinarySuggestion {
  name: string;
  kind: "path" | "alias" | "function" | "builtin";
}

export const suggestLine = (input: {
  query: string;
  cwd: string | null;
  repoRoot: string | null;
  pathToken: string | null;
  argPrefix: string | null;
  argToken: string | null;
  sessionId: string | null;
  /** Não-nulo só quando o caret está no PRIMEIRO token. */
  commandPrefix: string | null;
}) => invoke<LineSuggestions>("suggest_line", input);

export const completeArgument = (
  prefix: string,
  token: string,
  cwd: string | null,
  repoRoot: string | null,
) => invoke<ArgumentSuggestion[]>("complete_argument", { prefix, token, cwd, repoRoot });

export type BlockColor =
  | { kind: "default" }
  | { kind: "idx"; value: number }
  | { kind: "rgb"; value: [number, number, number] };

export interface StyleRun {
  start: number;
  end: number;
  fg: BlockColor;
  bg: BlockColor;
  bold: boolean;
  italic: boolean;
  underline: boolean;
}

export interface LogicalLine {
  text: string;
  runs: StyleRun[];
}

export interface Block {
  id: number;
  sessionId: string;
  command: string;
  exitCode: number | null;
  startedAtMs: number;
  finishedAtMs: number;
  lines: LogicalLine[];
  truncated: number;
  /** Onde o comando rodou, do jeito que estava quando rodou. */
  cwd: string | null;
  /**
   * O comando pintou a tela alternada (`vim`, `bat`, `htop`). A saída não é
   * guardada — recortar a tela de um programa produz lixo —, mas o bloco existe
   * para o comando não sumir do registro.
   */
  altScreen: boolean;
}

export const sessionBlocks = (id: SessionId) =>
  invoke<Block[]>("session_blocks", { id });

export const onBlockFinalized = (
  id: SessionId,
  handler: (block: Block) => void,
): Promise<UnlistenFn> =>
  listen<Block>(`block://finalized/${id}`, (e) => handler(e.payload));

/** `clear`/`reset`: em modo bloco a tela é a lista, e ela some inteira. */
/** As últimas linhas da tela renderizada pelo core, no tamanho real do PTY. */
export const sessionScreenLines = (id: SessionId, max: number) =>
  invoke<string[]>("session_screen_lines", { id, max });

/** Ctrl+L: limpa a lista de blocos da sessão, como o `clear`. */
export const wipeBlocks = (id: SessionId) => invoke<void>("wipe_blocks", { id });

export const onBlocksCleared = (
  id: SessionId,
  handler: () => void,
): Promise<UnlistenFn> => listen(`block://cleared/${id}`, () => handler());

export const sessionPromptMode = (id: SessionId) =>
  invoke<boolean>("session_prompt_mode", { id });

/**
 * A sessão subiu com o hook do TYBA? `false` significa que nenhum `633;P` vai
 * chegar — não que ainda não chegou. A integração só existe para `bash` e
 * `zsh`.
 */
export function sessionHookExpected(id: SessionId): Promise<boolean> {
  return invoke<boolean>("session_hook_expected", { id });
}

/**
 * O shell que está subindo (qual, e o rc que ele lê), para a linha dizer a
 * etapa real até o primeiro prompt. `null` em sessão remota, de agente ou
 * morta.
 */
export function sessionShellBoot(id: SessionId): Promise<ShellBoot | null> {
  return invoke<ShellBoot | null>("session_shell_boot", { id });
}

/**
 * O tty está entregando linhas (eco ligado) ou teclas (raw)?
 *
 * Ligado, a seta não serve ao programa e ainda é ecoada — vira `^[[A` na saída
 * gravada do bloco. Desligado, quem lê tecla a tecla precisa dela.
 */
export const sessionLineEcho = (id: SessionId) =>
  invoke<boolean>("session_line_echo", { id });

export const togglePromptMode = (id: SessionId) =>
  invoke<void>("toggle_prompt_mode", { id });

export const onSessionPromptMode = (
  id: SessionId,
  handler: (on: boolean) => void,
): Promise<UnlistenFn> =>
  listen<{ prompt_mode: boolean }>(`session://prompt-mode/${id}`, (e) =>
    handler(e.payload.prompt_mode),
  );

export interface HistoryHit {
  command: string;
  cwd: string | null;
  uses: number;
  lastUsedAtMs: number;
  inCwd: boolean;
  inRepo: boolean;
  /** Nunca saiu com exit code 0, tendo algum código conhecido. */
  failed: boolean;
}

/** Onde a busca de histórico procura. Espelha `HistoryScope` do core. */
export type HistoryScope = "global" | "repo" | "cwd" | "session";

/** Espelha `HistoryFilter` do core. Campo ausente = sem aquele filtro. */
export interface HistoryFilter {
  scope: HistoryScope;
  outcome?: "failed" | "succeeded" | null;
  minDurationMs?: number | null;
  sinceMs?: number | null;
}

export type SnippetSource = "local" | "repo";

export const commandHistoryTotal = () => invoke<number>("command_history_total");

export interface Snippet {
  id: string;
  name: string;
  command: string;
  description: string | null;
  tags: string[];
  source: SnippetSource;
}

export interface SnippetPlaceholder {
  name: string;
  default: string | null;
  /** Campo de segredo: pedido mascarado, e o snippet roda direto. */
  secret: boolean;
}

export type SnippetFieldKind = "secret" | "host" | "id";

/** Um trecho do comando que pode virar campo (quadro B). */
export interface SnippetSuggestField {
  kind: SnippetFieldKind;
  name: string;
  /** De onde veio, em texto técnico: `Authorization: Bearer`, `/pedidos/…`. */
  detail: string;
  /** Segredo vem mascarado do core. */
  value: string;
  /** Variável sugerida para o segredo (`API_TOKEN`). */
  env: string | null;
}

export interface SnippetSuggestion {
  alias: string;
  fields: SnippetSuggestField[];
}

export type SnippetChoice = "field" | "env" | "fixed";

export type SnippetAliasStatus = "free" | "shell" | "snippet" | "invalid";

export const snippetSuggest = (command: string) =>
  invoke<SnippetSuggestion>("snippet_suggest", { command });

export const snippetSuggestPreview = (command: string, choices: SnippetChoice[]) =>
  invoke<string>("snippet_suggest_preview", { command, choices });

export const snippetAliasStatus = (id: SessionId | null, alias: string) =>
  invoke<SnippetAliasStatus>("snippet_alias_status", { id, alias });

export const snippetSaveSuggested = (
  command: string,
  alias: string,
  description: string | null,
  choices: SnippetChoice[],
) =>
  invoke<void>("snippet_save_suggested", { command, alias, description, choices });

/** O convite do quadro A, para o bloco que acabou de rodar. */
export interface SnippetInvite {
  blockId: number;
  count: number;
  /** O comando tem segredo ("· sem o token"). */
  secret: boolean;
}

export const onSnippetInvite = (
  id: SessionId,
  handler: (invite: SnippetInvite) => void,
): Promise<UnlistenFn> =>
  listen<SnippetInvite>(`snippet://invite/${id}`, (e) => handler(e.payload));

/** "Não perguntar mais": o core grava a assinatura do curl, nunca o comando. */
export const snippetInviteRefuse = (command: string) =>
  invoke<void>("snippet_invite_refuse", { command });

export const snippetInviteRefusals = () =>
  invoke<string[]>("snippet_invite_refusals");

export const snippetInviteUnrefuse = (signature: string) =>
  invoke<void>("snippet_invite_unrefuse", { signature });

export const searchCommandHistory = (
  query: string,
  cwd: string | null,
  repoRoot: string | null,
  sessionId: SessionId | null,
  filter: HistoryFilter,
  limit: number,
) =>
  invoke<HistoryHit[]>("search_command_history", {
    query,
    cwd,
    repoRoot,
    sessionId,
    filter,
    limit,
  });

export const clearCommandHistory = (repoRoot: string | null) =>
  invoke<void>("clear_command_history", { repoRoot });

export type ImportSource = "zsh" | "bash" | "fish";

export interface ShellHistorySource {
  source: ImportSource;
  path: string;
  entries: number;
}

export interface ImportSourceOutcome {
  source: ImportSource;
  path: string;
  read: number;
  imported: number;
  discarded: number;
  /** Preenchido quando a fonte inteira foi pulada, com o motivo. */
  skipped: string | null;
}

export interface ImportReport {
  sources: ImportSourceOutcome[];
}

export interface ImportProgress {
  source: ImportSource;
  imported: number;
  total: number;
}

/** Conta as entradas de cada fonte. Não grava nada. */
export const scanShellHistorySources = () =>
  invoke<ShellHistorySource[]>("scan_shell_history_sources");

export const importShellHistory = () =>
  invoke<ImportReport>("import_shell_history");

export const onShellHistoryImportProgress = (
  handler: (progress: ImportProgress) => void,
) =>
  listen<ImportProgress>("history:import-progress", (e) => handler(e.payload));

export const setHistoryEnabled = (enabled: boolean) =>
  invoke<void>("set_history_enabled", { enabled });

export const listSnippets = (repoRoot: string | null) =>
  invoke<Snippet[]>("list_snippets", { repoRoot });

export const saveSnippet = (snippet: Snippet) =>
  invoke<void>("save_snippet", { snippet });

export const deleteSnippet = (id: string) =>
  invoke<void>("delete_snippet", { id });

export const snippetPlaceholders = (command: string) =>
  invoke<SnippetPlaceholder[]>("snippet_placeholders", { command });

export const renderSnippet = (
  id: string,
  command: string,
  values: [string, string][],
) => invoke<string>("render_snippet", { id, command, values });

/** Só a desta janela: o core manda a ação do menu à janela em foco. */
export const onMenuAction = (
  handler: (action: string) => void,
): Promise<UnlistenFn> =>
  getCurrentWebviewWindow().listen<string>("tyba:menu", (e) => handler(e.payload));

export const onPtyOutput = (
  id: SessionId,
  handler: (bytes: Uint8Array) => void,
): Promise<UnlistenFn> =>
  listen<{ data: string }>(`pty://output/${id}`, (e) =>
    handler(decodeBase64(e.payload.data)),
  );

export const onPtyExit = (
  id: SessionId,
  handler: () => void,
): Promise<UnlistenFn> => listen(`pty://exit/${id}`, () => handler());

export const onSessionStatus = (
  id: SessionId,
  handler: (session: Session) => void,
): Promise<UnlistenFn> =>
  listen<Session>(`session://status/${id}`, (e) => handler(e.payload));

export interface SessionCommand {
  command: string | null;
  running: boolean;
  agent_match: boolean;
  /**
   * O shell está em prompt de continuação (`PS2`).
   *
   * `for`, `while`, `if`, `cat <<EOF`, aspas abertas: a última linha submetida
   * não fechou o comando. Nunca vem junto de `running: true` — são estados
   * diferentes do mesmo ciclo.
   */
  continuation: boolean;
  /** Quando o comando em execução começou (ms desde a época); `null` ocioso. */
  started_at_ms?: number | null;
}

export const submitRichInput = (id: SessionId, text: string, submit: boolean) =>
  invoke<void>("submit_rich_input", { id, text, submit });

export const sessionBracketedPaste = (id: SessionId) =>
  invoke<boolean>("session_bracketed_paste", { id });

export const sessionRelPath = (id: SessionId, path: string) =>
  invoke<string>("session_rel_path", { id, path });

export const onSessionBracketedPaste = (
  id: SessionId,
  handler: (enabled: boolean) => void,
): Promise<UnlistenFn> =>
  listen<{ bracketed_paste: boolean }>(`session://bracketed/${id}`, (e) =>
    handler(e.payload.bracketed_paste),
  );

export const setAgentMatchPattern = (pattern: string) =>
  invoke<boolean>("set_agent_match_pattern", { pattern });

export const listWorktreeFiles = (
  id: SessionId,
  query: string,
  limit?: number,
) =>
  invoke<string[]>("list_worktree_files", {
    id,
    query,
    limit: limit ?? null,
  });

export const promptMentionsSensitive = (text: string) =>
  invoke<boolean>("prompt_mentions_sensitive", { text });

export const onSessionCommand = (
  id: SessionId,
  handler: (payload: SessionCommand) => void,
): Promise<UnlistenFn> =>
  listen<SessionCommand>(`session://command/${id}`, (e) => handler(e.payload));

/** O estado do comando agora — o mesmo do `session://command`. `null` sem sessão. */
export const sessionCommand = (id: SessionId) =>
  invoke<SessionCommand | null>("session_command", { id });

export interface SessionCwd {
  cwd: string;
  canonical: string;
}

export const onSessionCwd = (
  id: SessionId,
  handler: (payload: SessionCwd) => void,
): Promise<UnlistenFn> =>
  listen<SessionCwd>(`session://cwd/${id}`, (e) => handler(e.payload));

export interface UpdateInfo {
  version: string;
  url: string;
  published_at: string | null;
}

/** F2: o download em fundo onde o app instala no clique (o core decide
 * onde). `seq` ordena evento e resposta de comando. */
export type UpdateInstall = { seq: number } & (
  | { state: "none" }
  | { state: "downloading"; version: string }
  | { state: "ready"; version: string; terminals: "closed" | "not_restored"; admin_password: boolean }
  | { state: "error"; version: string; message: string }
);

export interface UpdateStatus {
  info: UpdateInfo;
  dismissed: boolean;
  install: UpdateInstall;
}

export const appVersion = () => invoke<string>("app_version");

export interface BuildInfo {
  version: string;
  commit: string;
  commit_date: string;
  os: string;
  arch: string;
  webview: string;
}

export const appBuildInfo = () => invoke<BuildInfo>("app_build_info");

/** Modo diagnóstico (log detalhado em arquivo, no core). */
export const diagnosticModeGet = () =>
  invoke<boolean>("diagnostic_mode_get").then((on) => {
    reportIpcErrors = on;
    return on;
  });

export const diagnosticModeSet = (enabled: boolean) =>
  invoke<void>("diagnostic_mode_set", { enabled }).then(() => {
    reportIpcErrors = enabled;
  });

/** Revela o arquivo de log (ou abre a pasta) no gerenciador de arquivos. */
export const diagnosticRevealLogs = () => invoke<void>("diagnostic_reveal_logs");

export const updateCheck = () => invoke<UpdateStatus | null>("update_check");

export const updateDismiss = (version: string) =>
  invoke<void>("update_dismiss", { version });

export const updateInstallAndRestart = () => invoke<void>("update_install_and_restart");

export const onUpdateInstall = (
  handler: (install: UpdateInstall) => void,
): Promise<UnlistenFn> =>
  listen<UpdateInstall>("update://install", (e) => handler(e.payload));

export type FilesKind = "agent_worktree" | "repo" | "outside_repo";

export interface FileEntry {
  name: string;
  rel_path: string;
  is_dir: boolean;
  is_symlink: boolean;
  gitignored: boolean;
}

export interface DirListing {
  dir: string;
  entries: FileEntry[];
  total: number;
  truncated: boolean;
}

export type FileDecoStatus =
  | "added"
  | "modified"
  | "deleted"
  | "renamed"
  | "untracked";

export interface FileDecoration {
  path: string;
  status: FileDecoStatus;
}

export type FileContent =
  | {
      kind: "text";
      text: string;
      offset: number;
      next_offset: number;
      total: number;
      truncated: boolean;
    }
  | { kind: "image"; data: string; mime: string; total: number }
  | { kind: "binary"; total: number; mime: string | null };

export interface FilesPanelInfo {
  root: string;
  kind: FilesKind;
  decorated: boolean;
  /** Raiz remota (sessão SSH) — o painel troca watcher por refresh sob demanda. */
  remote: boolean;
  /** Alias do host quando remoto; `null` no local. */
  host: string | null;
  /**
   * Raiz que a sessão resolveria agora, quando difere da ancorada; `null`
   * quando batem. Quem mede é o core — aqui só se escolhe entre o ícone mudo
   * e o rótulo. Sempre `null` no remoto, onde medir custaria um exec de git.
   */
  drifted_to: string | null;
}

export const openFilesPanel = (id: SessionId) =>
  invoke<string>("open_files_panel", { id });

export const filesPanelInfo = (id: SessionId) =>
  invoke<FilesPanelInfo>("files_panel_info", { id });

export const filesListDir = (id: SessionId, path: string) =>
  invoke<DirListing>("files_list_dir", { id, path });

export const filesRead = (id: SessionId, path: string, offset?: number) =>
  invoke<FileContent>("files_read", { id, path, offset: offset ?? null });

export const filesWatchDir = (id: SessionId, path: string) =>
  invoke<void>("files_watch_dir", { id, path });

export const filesUnwatchDir = (id: SessionId, path: string) =>
  invoke<void>("files_unwatch_dir", { id, path });

export const filesReanchor = (id: SessionId) =>
  invoke<string>("files_reanchor", { id });

/** Refresh sob demanda do painel remoto (substituto do watcher): invalida o
 * cache de listagem no core. No-op no local. */
export const filesRefresh = (id: SessionId) =>
  invoke<void>("files_refresh", { id });

export const filesOpenExternal = (
  id: SessionId,
  path: string,
  editor?: string,
) =>
  invoke<void>("files_open_external", { id, path, editor: editor ?? null });

export const filesDecorations = (id: SessionId) =>
  invoke<FileDecoration[]>("files_decorations", { id });

export const filesClose = (id: SessionId) =>
  invoke<void>("files_close", { id });

export const onFilesTree = (
  id: SessionId,
  handler: (dirs: string[]) => void,
): Promise<UnlistenFn> =>
  listen<{ dirs: string[] }>(`files://tree/${id}`, (e) =>
    handler(e.payload.dirs),
  );

export const onFilesDecorations = (
  id: SessionId,
  handler: (decorations: FileDecoration[]) => void,
): Promise<UnlistenFn> =>
  listen<{ decorations: FileDecoration[] }>(`files://decorations/${id}`, (e) =>
    handler(e.payload.decorations),
  );

export type GutterKind = "added" | "modified" | "deleted";

export interface GutterMarker {
  line: number;
  kind: GutterKind;
}

export type WriteResult =
  | { status: "written"; hash: string }
  | { status: "conflict"; disk_hash: string | null };

export interface EditContent {
  text: string;
  hash: string;
}

export const filesWrite = (
  id: SessionId,
  path: string,
  content: string,
  expectedHash: string,
) =>
  invoke<WriteResult>("files_write", {
    id,
    path,
    content,
    expectedHash,
  });

export const filesCreate = (id: SessionId, path: string, isDir: boolean) =>
  invoke<void>("files_create", { id, path, isDir });

export const filesRename = (id: SessionId, from: string, to: string) =>
  invoke<void>("files_rename", { id, from, to });

export const filesDelete = (id: SessionId, path: string) =>
  invoke<void>("files_delete", { id, path });

export interface FileSearchResult {
  paths: string[];
  truncated: boolean;
}

export const filesSearch = (id: SessionId, query: string, limit?: number) =>
  invoke<FileSearchResult>("files_search", { id, query, limit: limit ?? null });

export const filesGutter = (id: SessionId, path: string) =>
  invoke<GutterMarker[]>("files_gutter", { id, path });

export const filesEditBegin = (id: SessionId, path: string) =>
  invoke<EditContent>("files_edit_begin", { id, path });

export const filesEditEnd = (id: SessionId) =>
  invoke<void>("files_edit_end", { id });

export const onFilesGutter = (
  id: SessionId,
  handler: (path: string, markers: GutterMarker[]) => void,
): Promise<UnlistenFn> =>
  listen<{ path: string; markers: GutterMarker[] }>(
    `files://gutter/${id}`,
    (e) => handler(e.payload.path, e.payload.markers),
  );

export const onFilesConflict = (
  id: SessionId,
  handler: (path: string, diskHash: string | null) => void,
): Promise<UnlistenFn> =>
  listen<{ path: string; disk_hash: string | null }>(
    `files://conflict/${id}`,
    (e) => handler(e.payload.path, e.payload.disk_hash),
  );

export interface LspPosition {
  line: number;
  character: number;
}

export interface LspRange {
  start: LspPosition;
  end: LspPosition;
}

export interface LspContentChange {
  range?: LspRange;
  text: string;
}

export interface LspDiagnostic {
  range: LspRange;
  severity: number;
  message: string;
  source: string | null;
  code?: string | number | null;
}

export interface LspCompletionItem {
  label: string;
  detail: string | null;
  kind: number | null;
  insert_text: string | null;
  sort_text: string | null;
  filter_text: string | null;
}

export interface LspHover {
  contents: string;
}

export interface LspLocation {
  path: string;
  in_root: boolean;
  line: number;
  character: number;
}

export interface LspSignatureInfo {
  label: string;
  documentation: string | null;
  parameters: string[];
}

export interface LspSignatureHelp {
  signatures: LspSignatureInfo[];
  active_signature: number;
  active_parameter: number;
}

export interface LspInstallHint {
  command: string;
  manager: string;
}

export interface LspManagedCard {
  server_id: string;
  label: string;
  version: string;
  size: number;
  source: string;
  platform: string;
  verified: boolean;
}

export type LspManagedProgress =
  | { phase: "pending" }
  | { phase: "downloading"; downloaded: number; total: number }
  | { phase: "verifying" }
  | { phase: "extracting" }
  | { phase: "ready" }
  | { phase: "error"; message: string };

export type LspManagedDecision = "accept" | "use_mine" | "refuse";

export type LspStatus =
  | { state: "unsupported" }
  | { state: "experimental"; server: string }
  | {
      state: "absent";
      server: string;
      missing: string | null;
      install: LspInstallHint | null;
      alternatives: LspInstallHint[];
    }
  | { state: "available"; server: string }
  | { state: "starting"; server: string }
  | { state: "restarting"; server: string; reason: string | null }
  | { state: "ready"; server: string; diagnostics: number; truncated: boolean }
  | { state: "crashed"; server: string; reason: string | null }
  | {
      state: "managed_offer";
      server: string;
      missing: string | null;
      card: LspManagedCard;
    }
  | {
      state: "installing";
      server: string;
      server_id: string;
      progress: LspManagedProgress;
    };

export const lspStatus = (id: SessionId, path: string) =>
  invoke<LspStatus>("lsp_status", { id, path });

export const lspRetry = (id: SessionId, path: string) =>
  invoke<LspStatus>("lsp_retry", { id, path });

export const lspOpen = (
  id: SessionId,
  path: string,
  text: string,
  spawn: boolean,
) => invoke<LspStatus>("lsp_open", { id, path, text, spawn });

export const lspChange = (
  id: SessionId,
  path: string,
  changes: LspContentChange[],
) => invoke<void>("lsp_change", { id, path, changes });

export const lspDidSave = (id: SessionId, path: string) =>
  invoke<void>("lsp_did_save", { id, path });

export const lspCloseDoc = (id: SessionId, path: string) =>
  invoke<void>("lsp_close_doc", { id, path });

export const lspCompletion = (
  id: SessionId,
  path: string,
  line: number,
  character: number,
) =>
  invoke<LspCompletionItem[]>("lsp_completion", { id, path, line, character });

export const lspHover = (
  id: SessionId,
  path: string,
  line: number,
  character: number,
) => invoke<LspHover | null>("lsp_hover", { id, path, line, character });

export const lspDefinition = (
  id: SessionId,
  path: string,
  line: number,
  character: number,
) => invoke<LspLocation[]>("lsp_definition", { id, path, line, character });

export const lspSignature = (
  id: SessionId,
  path: string,
  line: number,
  character: number,
) =>
  invoke<LspSignatureHelp | null>("lsp_signature", { id, path, line, character });

export const lspOpenExternal = (path: string, editor?: string) =>
  invoke<void>("lsp_open_external", { path, editor: editor ?? null });

export const terminalOpenPathExternal = (id: SessionId, path: string, editor?: string) =>
  invoke<void>("terminal_open_path_external", { id, path, editor: editor ?? null });

export const lspManagedRegistry = () =>
  invoke<LspManagedCard[]>("lsp_managed_registry", {});

export const lspManagedConsent = (
  id: SessionId,
  serverId: string,
  decision: LspManagedDecision,
  path: string,
) =>
  invoke<LspStatus>("lsp_managed_consent", {
    id,
    serverId,
    decision,
    path,
  });

export const lspManagedDownload = (
  id: SessionId,
  serverId: string,
  path: string,
) => invoke<LspStatus>("lsp_managed_download", { id, serverId, path });

export const lspManagedUseMine = (serverId: string) =>
  invoke<{ install: LspInstallHint | null; alternatives: LspInstallHint[] }>(
    "lsp_managed_use_mine",
    { serverId },
  );

export const lspManagedDownloadStatus = (serverId: string) =>
  invoke<LspManagedProgress | null>("lsp_managed_download_status", {
    serverId,
  });

export const onLspManagedProgress = (
  serverId: string,
  cb: (p: LspManagedProgress) => void,
) => listen<LspManagedProgress>(`lsp://managed/progress/${serverId}`, (e) =>
  cb(e.payload),
);

export const onLspManagedError = (
  serverId: string,
  cb: (p: LspManagedProgress) => void,
) =>
  listen<LspManagedProgress>(`lsp://managed/error/${serverId}`, (e) =>
    cb(e.payload),
  );

/** O core avisa quando o server da sessão muda de estado (subiu, caiu,
 * reiniciando, indisponível) — o painel repergunta o status do arquivo aberto. */
export const onLspStatus = (
  id: SessionId,
  handler: () => void,
): Promise<UnlistenFn> => listen(`lsp://status/${id}`, () => handler());

export const onLspDiagnostics = (
  id: SessionId,
  handler: (
    files: { path: string; diagnostics: LspDiagnostic[] }[],
    filesTruncated: boolean,
  ) => void,
): Promise<UnlistenFn> =>
  listen<{
    files: { path: string; diagnostics: LspDiagnostic[] }[];
    files_truncated: boolean;
  }>(`lsp://diagnostics/${id}`, (e) =>
    handler(e.payload.files, e.payload.files_truncated),
  );

// --- Abas de conteúdo (editor, container) -----------------------------------

export interface EditorTabOpened {
  session: SessionId;
  rel: string;
  view: string;
}

export const openEditorTabCmd = (
  session: SessionId | null,
  path: string,
  preview = false,
) => invoke<EditorTabOpened>("open_editor_tab", { session, path, preview });

/** Diff da sessão como aba de conteúdo (não o painel lateral). */
export const openDiffContentTab = (id: SessionId) =>
  invoke<void>("open_diff_content_tab", { id });

// --- histórico do repo (aba "git · histórico") -----------------------------

export type RefKind = "head" | "branch" | "remote" | "tag" | "agent";

export interface RefLabel {
  name: string;
  kind: RefKind;
  /** `HEAD -> <esta branch>`. */
  is_head: boolean;
}

export interface LogRow {
  sha: string;
  parents: string[];
  author: string;
  authored_at: string;
  refs: RefLabel[];
  subject: string;
}

/** Opaco: só se devolve ao core para pedir a próxima página. */
export type LogCursor = Record<string, unknown>;

/** Aresta de uma linha do grafo (calculada no core). `pass` atravessa a
 *  linha; `in` desce do topo da coluna `from` até o nó; `out` sai do nó até
 *  a base da coluna `to`. */
export type GraphEdge =
  | { kind: "pass"; lane: number; color: number }
  | { kind: "in"; from: number; color: number }
  | { kind: "out"; to: number; color: number };

export interface GraphRow {
  lane: number;
  /** 0 = branch de agente (âmbar); 1..7 = paleta. */
  color: number;
  edges: GraphEdge[];
  width: number;
}

export interface LogPage {
  rows: LogRow[];
  /** `null` = acabou o histórico. */
  cursor: LogCursor | null;
  /** Página filtrada: sem grafo. */
  filtered: boolean;
  /** Um por `rows[i]`; vazio na página filtrada. */
  graph: GraphRow[];
}

export interface LogStats {
  total: number | null;
  has_commit_graph: boolean;
  suggest_commit_graph: boolean;
}

export const repoLogStats = (id: SessionId, filter: LogFilter) =>
  invoke<LogStats>("repo_log_stats", { id, filter });

/** Escreve `objects/info/commit-graph` no repo — só depois de confirmar. */
export const repoCommitGraphWrite = (id: SessionId) =>
  invoke<void>("repo_commit_graph_write", { id });

export interface LogFilter {
  refName?: string | null;
  allBranches?: boolean;
  author?: string | null;
  path?: string | null;
  query?: string | null;
}

export interface CommitDetail {
  sha: string;
  parents: string[];
  author_name: string;
  author_email: string;
  authored_at: string;
  committer_name: string;
  committed_at: string;
  refs: RefLabel[];
  subject: string;
  body: string;
  files: FileDiff[];
  files_truncated: number;
}

export type CommitAction = "checkout" | "cherry_pick" | "revert";

export const repoLog = (
  id: SessionId,
  filter: LogFilter,
  cursor: LogCursor | null,
  limit?: number,
) => invoke<LogPage>("repo_log", { id, filter, cursor, limit: limit ?? null });

export const repoCommitDetail = (id: SessionId, sha: string) =>
  invoke<CommitDetail>("repo_commit_detail", { id, sha });

export const repoCommitHunks = (
  id: SessionId,
  sha: string,
  path: string,
  oldPath?: string | null,
) =>
  invoke<FileHunks>("repo_commit_hunks", {
    id,
    sha,
    path,
    oldPath: oldPath ?? null,
  });

export const repoCommitAction = (
  id: SessionId,
  sha: string,
  action: CommitAction,
  allowDirty: boolean,
) => invoke<void>("repo_commit_action", { id, sha, action, allowDirty });

/** Histórico do repo da sessão como aba de conteúdo. */
export const openGitLogTab = (id: SessionId) =>
  invoke<void>("open_git_log_tab", { id });

/** ⌘[ — `false` quando não há aba anterior no histórico do workspace. */
export const backTab = () => invoke<boolean>("back_tab");

export type ContainerTabKind = "logs" | "shell" | "files";

export const containerOpenTab = (
  kind: ContainerTabKind,
  containerId: string,
  host?: string | null,
) =>
  invoke<void>("container_open_tab", {
    kind,
    containerId,
    host: host ?? null,
  });

export type LogLevel = "error" | "warn" | "info" | "debug";

export interface LogFrame {
  path: string;
  line: number;
  col: number | null;
  /** Mesmo arquivo no host (bind mount); `null` = link desabilitado. */
  host_path: string | null;
}

export interface LogLine {
  seq: number;
  ts: string | null;
  ts_ms: number | null;
  level: LogLevel | null;
  continuation: boolean;
  stderr: boolean;
  text: string;
  frame: LogFrame | null;
}

export interface LogsSnapshot {
  lines: LogLine[];
  following: boolean;
}

export const dockerLogsStart = (containerId: string, host?: string | null) =>
  invoke<LogsSnapshot>("docker_logs_start", { containerId, host: host ?? null });

export const onDockerLogs = (
  containerId: string,
  handler: (lines: LogLine[], ended: boolean) => void,
): Promise<UnlistenFn> =>
  listen<{ lines: LogLine[]; ended: boolean }>(
    `docker-logs://${containerId}`,
    (e) => handler(e.payload.lines, e.payload.ended),
  );

export interface ContainerDetail {
  id: string;
  name: string;
  image: string;
  state: string;
  started_at: string | null;
  workdir: string | null;
  mounts: { source: string; destination: string }[];
  ports: string[];
}

export interface ContainerStats {
  cpu: string;
  mem: string;
}

export const dockerContainerDetail = (containerId: string, host?: string | null) =>
  invoke<ContainerDetail>("docker_container_detail", {
    containerId,
    host: host ?? null,
  });

export const dockerContainerStats = (containerId: string, host?: string | null) =>
  invoke<ContainerStats>("docker_container_stats", {
    containerId,
    host: host ?? null,
  });

export const dockerContainerAction = (
  containerId: string,
  action: "restart" | "stop",
  host?: string | null,
) =>
  invoke<void>("docker_container_action", {
    containerId,
    action,
    host: host ?? null,
  });

export interface ContainerFsEntry {
  name: string;
  is_dir: boolean;
  /** Bytes, só para arquivo comum. */
  size: number | null;
  /** Alvo, quando é link simbólico. */
  link_target: string | null;
}

export interface ContainerFsFile {
  text: string;
  truncated: boolean;
  binary: boolean;
}

export const dockerFsList = (containerId: string, path: string, host?: string | null) =>
  invoke<ContainerFsEntry[]>("docker_fs_list", { containerId, path, host: host ?? null });

export const dockerFsRead = (containerId: string, path: string, host?: string | null) =>
  invoke<ContainerFsFile>("docker_fs_read", { containerId, path, host: host ?? null });

/** Texto com segredos mascarados pelo core (#10), para copiar. */
export const exportRedacted = (lines: string[]) =>
  invoke<string>("export_redacted", { lines });

/** Grava o texto mascarado em ~/Downloads; devolve o caminho. */
export const exportDownload = (name: string, lines: string[]) =>
  invoke<string>("export_download", { name, lines });

export interface LspTextEdit {
  range: LspRange;
  new_text: string;
}

export interface LspQuickFix {
  title: string;
  preferred: boolean;
  edits: LspTextEdit[];
}

export const lspCodeActions = (
  id: SessionId,
  path: string,
  diagnostics: LspDiagnostic[],
) => invoke<LspQuickFix[]>("lsp_code_actions", { id, path, diagnostics });

export const lspSymbolPath = (
  id: SessionId,
  path: string,
  line: number,
  character: number,
) => invoke<string[]>("lsp_symbol_path", { id, path, line, character });

// --- Serviços e portas -------------------------------------------------------

export type ServiceOrigin =
  | { kind: "session"; session_id: SessionId }
  | { kind: "tyba" }
  | { kind: "docker" }
  | { kind: "outside" }
  | { kind: "system" }
  | { kind: "other_user" };

/** Por que o core não encerra o processo. */
export type KillRefusal =
  | "pid1"
  | "tyba"
  | "system"
  | "other_user"
  | "session_shell"
  | "docker"
  | "unknown";

export interface PortEntry {
  port: number;
  addresses: string[];
  pid: number;
  /** Identidade do processo junto do pid: volta no encerrar. */
  start_ms: number;
  comm: string;
  /** Já redigido no core. */
  command: string;
  origin: ServiceOrigin;
  cpu_percent: number | null;
  rss_bytes: number | null;
  pgid: number | null;
  refusal: KillRefusal | null;
}

export interface RemotePort {
  port: number;
  addresses: string[];
  process: string | null;
  pid: number | null;
}

export type ServicesList =
  | { target: "local"; ports: PortEntry[] }
  | { target: "remote"; alias: string; ports: RemotePort[] };

export interface ServiceTreeNode {
  pid: number;
  start_ms: number;
  depth: number;
  comm: string;
  command: string;
  ports: number[];
  cpu_percent: number | null;
  rss_bytes: number | null;
  refusal: KillRefusal | null;
}

export type SignalTarget = { kind: "group"; pgid: number } | { kind: "process"; pid: number };

export interface ServiceDetail {
  tree: ServiceTreeNode[];
  group: { pid: number; comm: string }[];
  target: SignalTarget | null;
}

export interface SessionProcs {
  session_id: SessionId;
  nodes: ServiceTreeNode[];
}

export interface KillOutcome {
  exited: boolean;
  target: SignalTarget | null;
  /** > 0: o SIGKILL fica disponível depois disso (segundo comando). */
  force_after_ms: number;
}

/** `null` = a máquina local, sem sessão (a tela aberta pelo Orbit). */
export const servicesList = (id: SessionId | null) => invoke<ServicesList>("services_list", { id });

export const servicesDetail = (pid: number) => invoke<ServiceDetail>("services_detail", { pid });

export const servicesProcesses = () => invoke<SessionProcs[]>("services_processes");

/** `group` = o pgid que a confirmação mostrou (`null` = só o processo); o
 *  core recusa se o alvo mudou. */
export const servicesKill = (pid: number, startMs: number, group: number | null) =>
  invoke<KillOutcome>("services_kill", { pid, startMs, group });

export const servicesForceKill = (pid: number, startMs: number, group: number | null) =>
  invoke<KillOutcome>("services_force_kill", { pid, startMs, group });

export const servicesBringHere = (sessionId: SessionId, port: number) =>
  invoke<SessionTunnel>("services_bring_here", { sessionId, port });

export const servicesSessionPorts = () =>
  invoke<Record<SessionId, number[]>>("services_session_ports");

export const onSessionPorts = (
  handler: (ports: Record<SessionId, number[]>) => void,
): Promise<UnlistenFn> =>
  listen<Record<SessionId, number[]>>("services://session-ports", (e) => handler(e.payload));

export const servicesScreenSection = (workspace: WorkspaceId, section: ServicesSection) =>
  invoke<void>("services_screen_section", { workspace, section });

export const servicesScreenOnlyMine = (workspace: WorkspaceId, onlyMine: boolean) =>
  invoke<void>("services_screen_only_mine", { workspace, onlyMine });

export const servicesScreenSelect = (
  workspace: WorkspaceId,
  row: { port: number; pid: number } | null,
) =>
  invoke<void>("services_screen_select", {
    workspace,
    port: row?.port ?? null,
    pid: row?.pid ?? null,
  });
