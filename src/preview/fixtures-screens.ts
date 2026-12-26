// Dados das telas cheias (Git, Arquivos, Docker, gaveta de agentes), copiados
// dos quadros GitPRs, GitPrDetail, GitCI, Files, Docker, Agents e SshHosts.
// Sintéticos.

import type {
  ContainerInfo,
  DirListing,
  Host,
  HostGroup,
  FileDecoration,
  HandoffTarget,
  LogLine,
  PrDetail,
  PrListItem,
  PrPage,
  RemoteHostDaemon,
  RoundBrief,
  RunLog,
  Session,
  SubagentRun,
  TranscriptEntry,
  WorkflowJob,
  WorkflowRun,
} from "../lib/ipc";
import type { Graph, NodeRun, Run } from "../lib/orbit";
import type { Template } from "../lib/orbitTemplate";
import { ID, REPO } from "./fixtures";

const NOW = Date.now();
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

export const BRANCH = "feat/handoff-agentes-ui";

/** Quadros Git: o último turno da sessão mexeu em 3 arquivos (trilho com Turno). */
export const GIT_SESSION: Record<string, Partial<Session>> = {
  [ID.claudeApi]: {
    last_turn: {
      seq: 2,
      outcome: "completed",
      failure: null,
      started_at_ms: NOW - 30 * MIN,
      ended_at_ms: NOW - 28 * MIN,
      duration_ms: 2 * MIN,
      prompt: "liga o handoff na aba Turno",
      diff: "ok",
      files: [
        { path: "src/components/HandoffSheet.tsx", old_path: null, status: "added", insertions: 30, deletions: 0 },
        { path: "src/components/TurnPanel.tsx", old_path: null, status: "modified", insertions: 9, deletions: 5 },
        { path: "src/components/CommandPalette.tsx", old_path: null, status: "modified", insertions: 3, deletions: 2 },
      ],
      files_total: 3,
      insertions: 42,
      deletions: 7,
      commits: 0,
      cost_usd: 0.4,
      tokens: 21_000,
    },
  },
};
const REPO_SLUG = "exemplo/tyba-terminal";
const prUrl = (n: number) => `https://github.com/${REPO_SLUG}/pull/${n}`;

function pr(over: Partial<PrListItem> & Pick<PrListItem, "number" | "title" | "head">): PrListItem {
  return {
    url: prUrl(over.number),
    state: "open",
    author: "gteodoro",
    author_name: "Guilherme Teodoro",
    base: "main",
    updated_at: ago(12 * MIN),
    merged_at: null,
    merged_by: null,
    ci: { passed: 5, failed: 0, pending: 0, total: 5 },
    review: null,
    approvals: 0,
    review_requested: false,
    comments: 0,
    additions: 0,
    deletions: 0,
    cross_repo: false,
    session: null,
    ...over,
  };
}

const core = { session: ID.core, title: "core", agent: "claude" };
const api = { session: ID.api, title: "api", agent: "codex" };

export const PR_PAGE: PrPage = {
  items: [
    pr({
      number: 437,
      title: "feat(ui): handoff entre agentes na aba Turno, folha e paleta",
      head: BRANCH,
      review: "review_required",
      review_requested: true,
      comments: 2,
      additions: 412,
      deletions: 38,
      session: core,
    }),
    pr({
      number: 436,
      title: "feat(agent): handoff entre agentes no core",
      head: "feat/handoff-agentes",
      updated_at: ago(40 * MIN),
      review: "approved",
      approvals: 1,
      comments: 4,
      additions: 286,
      deletions: 12,
      session: core,
    }),
    pr({
      number: 438,
      title: "fix(sidebar): grupo SSH some ao renomear host",
      head: "fix/ssh-grupo",
      updated_at: ago(2 * HOUR),
      ci: { passed: 3, failed: 0, pending: 2, total: 5 },
      additions: 24,
      deletions: 6,
      session: api,
    }),
    pr({
      number: 431,
      title: "refactor(pty): batching por janela de 12 ms",
      head: "refactor/pty-batch",
      state: "draft",
      author: "mariasouza",
      author_name: "Maria Souza",
      updated_at: ago(DAY),
      ci: { passed: 4, failed: 1, pending: 0, total: 5 },
      comments: 1,
      additions: 98,
      deletions: 140,
    }),
    pr({
      number: 439,
      title: "chore(deps): bump Swatinem/rust-cache",
      head: "dependabot/rust-cache",
      author: "dependabot",
      author_name: null,
      updated_at: ago(3 * DAY),
      ci: { passed: 4, failed: 1, pending: 0, total: 5 },
      review: "changes_requested",
      comments: 1,
      additions: 2,
      deletions: 2,
    }),
  ],
  recent_merged: [
    pr({
      number: 435,
      title: "feat(notifications): avisos do turno na Inbox",
      head: "feat/resumo-turno-avisos",
      state: "merged",
      merged_at: ago(DAY),
      merged_by: "gteodoro",
      updated_at: ago(DAY),
      approvals: 1,
      comments: 3,
      additions: 188,
      deletions: 21,
      session: core,
    }),
    pr({
      number: 434,
      title: "feat(git): diff do turno no resumo",
      head: "feat/resumo-turno-diff",
      state: "merged",
      merged_at: ago(DAY),
      merged_by: "gteodoro",
      updated_at: ago(DAY),
      approvals: 1,
      comments: 1,
      additions: 240,
      deletions: 33,
      session: core,
    }),
  ],
  counts: { open: 5, mine: 4, review: 1, draft: 1 },
  capped: false,
  repo: REPO_SLUG,
  forge: "github",
  fetched_at: new Date(NOW).toISOString(),
  rate_limit: null,
};

const check = (name: string, secs: number) => ({
  name,
  workflow: "CI",
  status: "success" as const,
  started_at: ago(DAY + secs * 1000),
  completed_at: ago(DAY),
  url: null,
});

export const PR_DETAIL: PrDetail = {
  number: 437,
  title: "feat(ui): handoff entre agentes na aba Turno, folha e paleta",
  url: prUrl(437),
  state: "open",
  author: "gteodoro",
  author_name: "Guilherme Teodoro",
  head: BRANCH,
  base: "feat/handoff-agentes",
  head_sha: "c41d9e7a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e",
  created_at: ago(2 * DAY),
  body:
    'Liga o handoff do core (#436) na interface: botão "Passar para…" na aba Turno, folha com a nota e o agente de destino, e a entrada na paleta.',
  additions: 412,
  deletions: 38,
  changed_files: 9,
  commits_total: 6,
  commits: [
    { sha: "8f2c1a0b", subject: "feat(ui): folha do handoff com nota", author: "gteodoro", authored_at: ago(DAY + HOUR) },
    { sha: "c41d9e7a", subject: "feat(ui): Passar para… na paleta", author: "gteodoro", authored_at: ago(DAY + HOUR) },
  ],
  files: [
    { path: "src/components/HandoffSheet.tsx", additions: 214, deletions: 0 },
    { path: "src/components/TurnPanel.tsx", additions: 42, deletions: 7 },
    { path: "src/components/CommandPalette.tsx", additions: 18, deletions: 3 },
  ],
  checks: [check("lint", 42), check("test (macos)", 182), check("test (linux)", 168), check("build", 70)],
  reviews: [
    {
      author: "mariasouza",
      author_name: "Maria Souza",
      state: "commented",
      submitted_at: ago(3 * HOUR),
      body: "A folha fecha sozinha se eu clicar fora sem querer. Dá para pedir confirmação quando já tem nota escrita?",
      commit: "8f2c1a0b",
    },
  ],
  pending_reviewers: [],
  threads: [],
  comments: [],
  review: "review_required",
  mergeable: "mergeable",
  merge_state: "blocked",
  cross_repo: false,
  session: { session: ID.claudeApi, title: "api", agent: "claude" },
  truncated: false,
  rate_limit: null,
};

const run = (id: number, name: string, event: string, status: string, conclusion: string | null, age: number): WorkflowRun => ({
  id,
  name,
  status,
  conclusion,
  url: `https://github.com/${REPO_SLUG}/actions/runs/${id}`,
  head_branch: BRANCH,
  event,
  created_at: ago(age),
});

export const WORKFLOW_RUNS: WorkflowRun[] = [
  run(905, "CI", "pull_request", "in_progress", null, 10_000),
  run(904, "CI", "push", "completed", "failure", 5 * MIN),
  run(903, "Release", "push", "completed", "success", 2 * HOUR),
  run(902, "CI", "push", "completed", "success", DAY),
  run(901, "Docs", "pull_request", "completed", "success", 3 * DAY),
];

const job = (id: number, name: string, conclusion: string, secs: number, steps: [string, string][] = []): WorkflowJob => ({
  id,
  name,
  status: "completed",
  conclusion,
  url: null,
  started_at: ago(5 * MIN + secs * 1000),
  completed_at: ago(5 * MIN),
  steps: steps.map(([n, c]) => ({ name: n, status: "completed", conclusion: c })),
});

export const WORKFLOW_JOBS: WorkflowJob[] = [
  job(1, "lint", "success", 42),
  job(2, "test (macos)", "failure", 187, [
    ["Set up job", "success"],
    ["Checkout", "success"],
    ["Install Rust", "success"],
    ["Cache cargo", "success"],
    ["cargo test --lib", "failure"],
    ["Post checkout", "success"],
  ]),
  job(3, "test (linux)", "success", 171),
  job(4, "build", "success", 72),
];

const LOG = [
  "running 214 tests",
  "test agent::handoff::tests::builds_prompt_from_turn ... ok",
  "test agent::handoff::tests::keeps_base_sha ... ok",
  "test agent::handoff::tests::redacts_secrets_in_note ... FAILED",
  "test session::store::tests::roundtrip ... ok",
  "test status::osc133::tests::parses_prompt_mark ... ok",
  "",
  "failures:",
  "",
  "---- agent::handoff::tests::redacts_secrets_in_note stdout ----",
  "thread 'redacts_secrets_in_note' panicked at src/agent/handoff.rs:212:9:",
  "assertion `left == right` failed",
  '  left: "chave [redigido] no fim"',
  ' right: "chave [redigido]"',
  "",
  "test result: FAILED. 213 passed; 1 failed; 0 ignored",
  "error: test failed, to rerun pass `--lib`",
  "##[error]Process completed with exit code 101.",
];

export const RUN_LOG: RunLog = {
  text: LOG.join("\n"),
  truncated: false,
  failed_step: "cargo test --lib",
  error_line: LOG.length - 1,
};

// --- Arquivos ---------------------------------------------------------------

const entry = (rel: string, isDir = false, gitignored = false) => ({
  name: rel.split("/").pop() ?? rel,
  rel_path: rel,
  is_dir: isDir,
  is_symlink: false,
  gitignored,
});

const DIRS: Record<string, ReturnType<typeof entry>[]> = {
  "": [
    entry("src", true),
    entry("src-tauri", true),
    entry("docs", true),
    entry("node_modules", true, true),
    entry(".env.local", false, true),
    entry("CLAUDE.md"),
    entry("package.json"),
  ],
  src: [entry("src/components", true), entry("src/lib", true), entry("src/i18n", true), entry("src/App.tsx")],
  "src/components": [
    entry("src/components/AgentsPanel.tsx"),
    entry("src/components/HandoffSheet.tsx"),
    entry("src/components/TurnPanel.tsx"),
    entry("src/components/CommandPalette.tsx"),
  ],
};

export function listDir(path: string): DirListing {
  const entries = DIRS[path] ?? [];
  return { dir: path, entries, total: entries.length, truncated: false };
}

export const DECORATIONS: FileDecoration[] = [
  { path: "src/components/HandoffSheet.tsx", status: "added" },
  { path: "src/components/TurnPanel.tsx", status: "modified" },
  { path: "src/components/CommandPalette.tsx", status: "modified" },
];

/**
 * Fonte de TurnPanel.tsx no quadro Files: 39 linhas antes, para o trecho do
 * quadro cair nas linhas 40–55. A linha 47 salva tem um espaço no fim que o
 * cenário apaga (aba com alteração não salva, como no quadro). Sem quebra de
 * linha no fim: o quadro termina na 55.
 */
/** Um `.md` com diagramas, para o preview de Markdown (`files-markdown`). */
export const MARKDOWN_SRC = [
  "# Request flow",
  "",
  "How a request moves through `tyba-service`.",
  "",
  "```mermaid",
  "flowchart TD",
  "  A[Client request] --> B{Cached?}",
  "  B -- yes --> C[Return cached response]",
  "  B -- no --> D[Call the service]",
  "  D --> E[(Database)]",
  "  E --> F[Store in cache]",
  "  F --> C",
  "```",
  "",
  "## Handshake",
  "",
  "```mermaid",
  "sequenceDiagram",
  "  participant Client",
  "  participant Gateway",
  "  participant Service",
  "  Client->>Gateway: GET /health",
  "  Gateway->>Service: forward",
  "  Service-->>Gateway: 200 OK",
  "  Gateway-->>Client: 200 OK",
  "  Note over Gateway,Service: retried once on 503",
  "```",
  "",
  "Any other block stays as code:",
  "",
  "```ts",
  "export const retries = 1;",
  "```",
  "",
  "```mermaid",
  "flowchart TD",
  "  A --> --> B",
  "```",
  "",
].join("\n");

export const TURN_PANEL_SRC = `import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { HandoffSheet } from "./HandoffSheet";
import { TurnSummary } from "./TurnSummary";
import { useTurnFiles } from "../lib/turn";
import type { TurnDigest } from "../lib/ipc";

/**
 * Aba Turno: o resumo do último turno do agente e o botão
 * "Passar para…", que abre a folha do handoff com a nota.
 * A nota vai para o agente de destino como prompt, marcada
 * como vinda de outro agente.
 */
interface Props {
  turn: TurnDigest;
  /** Chamado quando o handoff sai; a sessão de destino já existe. */
  onHandoff: (target: string) => void;
}

/** Turno sem arquivo mudado não oferece handoff. */
export function canHandoff(turn: TurnDigest): boolean {
  return turn.diff === "ok" && turn.files_total > 0;
}

/** Rótulo do botão: o agente de destino quando só há um. */
export function handoffLabel(targets: string[]): string {
  return targets.length === 1 ? \`Passar para \${targets[0]}\` : "Passar para…";
}

function useHandoffTargets(turn: TurnDigest): string[] {
  const { t } = useTranslation();
  return useMemo(
    () => (canHandoff(turn) ? [t("agent.codex")] : []),
    [turn, t],
  );
}

export function TurnPanel({ turn, onHandoff }: Props) {
  const files = useTurnFiles(turn.id);
  const [sheet, setSheet] = useState(false);

  return (
    <section className="turn">
      <TurnSummary turn={turn} files={files} />
      <Button onClick={() => setSheet(true)}> 
        {t("turn.handoff")}
      </Button>
      {sheet && (
        <HandoffSheet turn={turn} onClose={() => setSheet(false)} />
      )}
    </section>
  );
}`;

/** Faixas do quadro: 42 e 50–52 novas, 47–48 alteradas. */
export const TURN_PANEL_GUTTER = [
  { line: 42, kind: "added" as const },
  { line: 47, kind: "modified" as const },
  { line: 48, kind: "modified" as const },
  { line: 50, kind: "added" as const },
  { line: 51, kind: "added" as const },
  { line: 52, kind: "added" as const },
];

// --- Docker -----------------------------------------------------------------

function container(
  id: string,
  name: string,
  image: string,
  state: string,
  status: string,
  ports = "",
  service = name,
): ContainerInfo {
  return {
    id,
    name,
    image,
    state,
    status,
    ports,
    compose_project: "api",
    compose_working_dir: REPO.api,
    service,
    config_files: `${REPO.api}/docker-compose.yml`,
    working_dir_status: "ok",
    compose_file_status: "ok",
    in_repo: true,
  };
}

export const CONTAINERS: ContainerInfo[] = [
  container("c-postgres18", "muriki_postgres", "muriki-postgres:18", "exited", "Exited (0) 5 days ago", "", "postgres"),
  container("c-redis", "redis", "redis:7-alpine", "exited", "Exited (0) 5 days ago"),
  container("c-postgres", "postgres", "postgres:16", "running", "Up 34 hours (healthy)", "0.0.0.0:7432->5432/tcp"),
  container("c-greenmail", "greenmail", "greenmail/standalone", "exited", "Exited (255) 5 weeks ago"),
  container("c-n8n", "n8n", "n8nio/n8n", "exited", "Exited (255) 5 weeks ago"),
  container("c-rabbit", "rabbitmq", "rabbitmq:3.13-management", "exited", "Exited (0) 9 days ago"),
  // O resto dos 25 do quadro ("4 rodando · 21 parados"), abaixo da dobra.
  ...["minio", "mailpit", "keycloak"].map((n) =>
    container(`c-${n}`, n, `${n}:latest`, "running", "Up 2 days"),
  ),
  ...Array.from({ length: 16 }, (_, i) =>
    container(`c-job${i}`, `job-${i + 1}`, "alpine:3.20", "exited", "Exited (0) 6 weeks ago"),
  ),
];

/** RAM do postgres rodando (quadro: "saudável · RAM 63 MB · há 34 h"). */
export const PANEL_USAGE = {
  usage: [{ id: "c-postgres", cpu_percent: 0.4, mem_bytes: 63 * 1024 * 1024 }],
  exits: [],
};

const PG_LOG: [string, string, boolean][] = [
  ["04:28:36", '[1] LOG:  background worker "logical replication launcher" (PID 36) exited with code 1', false],
  ["04:28:36", "[30] LOG:  shutting down", false],
  ["04:28:36", "[30] LOG:  checkpoint complete: wrote 0 buffers (0.0%); write=0.001 s, sync=0.001 s", false],
  ["11:28:46", "[1] LOG:  starting PostgreSQL 18.6 on aarch64-unknown-linux-gnu", false],
  ["11:28:46", '[1] LOG:  listening on IPv4 address "0.0.0.0", port 5432', false],
  ["11:28:46", "[1] LOG:  database system is ready to accept connections", false],
  ["13:39:37", "[1] FATAL:  terminating connection due to administrator command", true],
  ["13:39:37", "[30] LOG:  checkpoint starting: shutdown immediate", false],
  ["13:39:37", "[1] LOG:  database system is shut down", false],
];

function clockToday(clock: string): number {
  const [h, m, sec] = clock.split(":").map(Number);
  const d = new Date(NOW);
  d.setHours(h, m, sec, 0);
  return d.getTime();
}

export const CONTAINER_LOG: LogLine[] = PG_LOG.map(([ts, text, error], seq) => ({
  seq,
  ts,
  ts_ms: clockToday(ts),
  level: error ? "error" : "info",
  continuation: false,
  stderr: error,
  text,
  frame: null,
}));

// --- Agentes e handoff ------------------------------------------------------

const sub = (id: string, description: string, tool: string, detail: string, secs: number): SubagentRun => ({
  agent_id: id,
  agent_type: "general-purpose",
  description,
  status: "running",
  started_at_ms: NOW - secs * 1000,
  ended_at_ms: null,
  summary: null,
  interrupted: false,
  round: 1,
  activity_tool: tool,
  activity_detail: detail,
  activity_at_ms: NOW - 1000,
  recent_activity: [],
});

/** A rodada da doca (quadro SubagenteNoPane22): um com teste falhando, dois
 *  no mesmo arquivo, um parado e um concluído. */
export const DOCK_ROUND: SubagentRun[] = [
  { ...sub("sa-fix", "Fix discount order", "Bash", "bun test billing", 192), activity_at_ms: NOW - 4000 },
  { ...sub("sa-tests", "Update invoice tests", "Read", "src/billing/invoice.ts", 125), activity_at_ms: NOW - 2000 },
  { ...sub("sa-find", "Find tax call sites", "Bash", "rg -n tax --type ts ../", 230), agent_type: "Explore", activity_at_ms: NOW - 160_000 },
  {
    ...sub("sa-sec", "Security review of PR 42", "Grep", "console.log", 98),
    status: "done",
    ended_at_ms: NOW - 30_000,
    summary: "Two findings: discount.ts:14 accepts a negative rate; invoice.ts:52 logs the customer's tax id.",
    activity_tool: null,
    activity_detail: null,
  },
];

export const SUBAGENTS: Record<string, SubagentRun[]> = {
  [ID.claudeApi]: [
    sub("sa-sleep", "Run sleep 2", "Bash", 'sleep 2 && echo "sleep 2 concluído"', 6),
    sub("sa-for", "Run for loop 1 to 10", "Bash", "for i in $(seq 1 10); do echo $i; done", 7),
    sub("sa-ls", "Run ls -la", "Bash", "ls -la", 8),
  ],
  [ID.tyba]: [{ ...sub("sa-explore", "achar o TurnPanel", "Grep", "TurnPanel", 40), agent_type: "Explore" }],
};

/** A árvore do cartão da lateral (quadro AgentesLateral22): subagente que
 *  abre subagente, três níveis, e mais linhas do que cabem. */
const leaf = (id: string, agent_type: string, description: string, secs: number, parent?: string): SubagentRun => ({
  ...sub(id, description, "Read", "src/auth/mod.rs", secs),
  agent_type,
  parent_agent_id: parent ?? null,
});
export const TREE_ROUND: SubagentRun[] = [
  leaf("sa-auth", "Explore", "map the auth module", 48),
  leaf("sa-migr", "general-purpose", "write migration tests", 70),
  leaf("sa-fixt", "Explore", "find test fixtures", 21, "sa-migr"),
  leaf("sa-seed", "Explore", "read seed files", 6, "sa-fixt"),
  leaf("sa-plan", "Plan", "split the rollout", 62),
  leaf("sa-flags", "Explore", "list feature flags", 12),
];
/** A rodada da gaveta (quadro PainelAgentesLista22): cinco subagentes, três
 *  deles abrindo mais quatro cada (17), em estados misturados. */
const kid = (id: string, description: string, secs: number, parent: string, detail: string): SubagentRun => ({
  ...leaf(id, "Explore", description, secs, parent),
  activity_detail: detail,
});
const finished = (run: SubagentRun, ranSecs: number, summary: string): SubagentRun => ({
  ...run,
  status: "done",
  ended_at_ms: run.started_at_ms + ranSecs * 1000,
  summary,
  activity_tool: null,
  activity_detail: null,
});
export const GLANCE_ROUND: SubagentRun[] = [
  { ...leaf("g-bill", "general-purpose", "migrate billing tables", 103), activity_tool: "Agent", activity_detail: "run migration tests", activity_at_ms: NOW - 30_000 },
  finished(kid("g-bill-1", "read current schema", 97, "g-bill", "db/schema.sql"), 14, "12 tables, 3 with money columns."),
  finished(kid("g-bill-2", "write up migration", 80, "g-bill", "db/migrations/0043_up.sql"), 31, "0043_up.sql written."),
  { ...kid("g-bill-3", "write down migration", 46, "g-bill", "db/migrations/0043_down.sql"), activity_at_ms: NOW - 9000 },
  { ...kid("g-bill-4", "run migration tests", 27, "g-bill", "bun test migrations --bail --timeout 20000"), activity_tool: "Bash", activity_at_ms: NOW - 1000 },
  { ...leaf("g-auth", "general-purpose", "audit auth module", 101), activity_tool: "Write", activity_detail: "docs/auth-audit.md", activity_at_ms: NOW - 4000 },
  finished(kid("g-auth-1", "map token flow", 95, "g-auth", "src/auth/token.rs"), 22, "Tokens rotate on refresh only."),
  finished(kid("g-auth-2", "list session stores", 94, "g-auth", "src/auth/store.rs"), 17, "Two stores: memory and redis."),
  finished(kid("g-auth-3", "check password hashing", 93, "g-auth", "src/auth/hash.rs"), 41, "argon2id, sane parameters."),
  finished(kid("g-auth-4", "find unguarded routes", 92, "g-auth", "src/routes"), 58, "No unguarded routes found."),
  { ...leaf("g-docs", "general-purpose", "update API docs", 99), activity_tool: "Agent", activity_detail: "document webhooks", activity_at_ms: NOW - 15_000 },
  finished(kid("g-docs-1", "document orders", 90, "g-docs", "docs/api/orders.md"), 36, "orders.md updated."),
  { ...kid("g-docs-2", "document invoices", 52, "g-docs", "docs/api/invoices.md"), activity_at_ms: NOW - 6000 },
  { ...kid("g-docs-3", "document refunds", 50, "g-docs", "docs/api/refunds.md"), activity_at_ms: NOW - 7000 },
  { ...kid("g-docs-4", "document webhooks", 15, "g-docs", "docs/api/webhooks.md"), activity_at_ms: NOW - 3000 },
  finished(leaf("g-flags", "Explore", "list feature flags", 98), 25, "7 flags, 2 unused."),
  { ...leaf("g-ci", "Explore", "check CI config", 96), activity_detail: ".github/workflows/ci.yml", activity_at_ms: NOW - 12_000 },
];
/** Estados: um parado e um rodando. */
export const TREE_STUCK_ROUND: SubagentRun[] = [
  {
    ...leaf("sa-ledger", "general-purpose", "reconcile ledger", 300),
    status: "done",
    blocked: true,
    ended_at_ms: NOW - 60_000,
    activity_tool: null,
    activity_detail: null,
  },
  leaf("sa-hooks", "Explore", "trace webhook retries", 33),
];

/** Transcripts sintéticos da rodada da doca, por subagente (escritos à mão). */
const diff = (added: number, removed: number, lines: string[]) => ({ lines, total: lines.length, added, removed });
export const SUBAGENT_TRANSCRIPTS: Record<string, unknown[]> = {
  "sa-migr": [
    { seq: 1, kind: "user_text", text: "Write migration tests for the users table: up, down and a rollback after a partial backfill." },
    { seq: 2, kind: "tool_use", tool_name: "Read", tool_use_id: "m1", text: "db/migrations/0042_users_email.sql", detail: "db/migrations/0042_users_email.sql" },
    { seq: 3, kind: "tool_result", tool_use_id: "m1", text: "31 lines", output_total: 31 },
    { seq: 4, kind: "tool_use", tool_name: "Edit", tool_use_id: "m2", text: "tests/migrations/users.test.ts", detail: "tests/migrations/users.test.ts",
      diff: diff(34, 0, ["+describe(\"0042 users email\", () => {", "+  it(\"migrates up\", async () => {", "+    await migrate(\"0042\");"]) },
    { seq: 5, kind: "tool_result", tool_use_id: "m2", text: "ok" },
    { seq: 6, kind: "assistant_text", text: "I need the fixtures the old suite used before writing the rollback test." },
    { seq: 7, kind: "tool_use", tool_name: "Agent", tool_use_id: "m3", text: "find test fixtures", detail: "find test fixtures" },
  ],
  "sa-fixt": [
    { seq: 1, kind: "user_text", text: "Find the fixtures the old migration suite used and where they are loaded." },
    { seq: 2, kind: "tool_use", tool_name: "Grep", tool_use_id: "x1", text: "loadFixture", detail: "loadFixture" },
    { seq: 3, kind: "tool_result", tool_use_id: "x1", text: "3 matches", output_lines: ["tests/helpers/db.ts:12", "tests/fixtures/index.ts:4", "tests/legacy/users.test.ts:9"], output_total: 3 },
    { seq: 4, kind: "tool_use", tool_name: "Read", tool_use_id: "x2", text: "tests/fixtures/index.ts", detail: "tests/fixtures/index.ts" },
    { seq: 5, kind: "tool_result", tool_use_id: "x2", text: "22 lines", output_total: 22 },
    { seq: 6, kind: "assistant_text", text: "Fixtures live in tests/fixtures; the seeds are loaded from db/seeds." },
    { seq: 7, kind: "tool_use", tool_name: "Read", tool_use_id: "x3", text: "src/auth/mod.rs", detail: "src/auth/mod.rs" },
  ],
  "sa-seed": [
    { seq: 1, kind: "user_text", text: "Read the seed files and list the tables each one fills." },
    { seq: 2, kind: "tool_use", tool_name: "Read", tool_use_id: "e1", text: "db/seeds/users.sql", detail: "db/seeds/users.sql" },
  ],
  "sa-fix": [
    { seq: 1, kind: "user_text", text: "Fix the discount order in billing: apply the discount before tax, keep the invoice totals." },
    { seq: 2, kind: "tool_use", tool_name: "Read", tool_use_id: "f1", text: "src/billing/discount.ts", detail: "src/billing/discount.ts" },
    { seq: 3, kind: "tool_result", tool_use_id: "f1", text: "120 lines", output_lines: ["export function applyDiscount(total: Money, rule: Rule) {"], output_total: 120 },
    { seq: 4, kind: "tool_use", tool_name: "Edit", tool_use_id: "f2", text: "src/billing/discount.ts", detail: "src/billing/discount.ts",
      diff: diff(12, 4, ["-  const base = total.gross;", "+  const base = total.net;", "+  if (rule.rate < 0) throw new RangeError(\"rate\");"]) },
    { seq: 5, kind: "tool_result", tool_use_id: "f2", text: "ok" },
    { seq: 6, kind: "tool_use", tool_name: "Edit", tool_use_id: "f3", text: "src/billing/billing.service.ts", detail: "src/billing/billing.service.ts",
      diff: diff(6, 2, ["-    const taxed = applyTax(total);", "-    return applyDiscount(taxed, rule);", "+    const discounted = applyDiscount(total, rule);", "+    return applyTax(discounted);"]) },
    { seq: 7, kind: "tool_result", tool_use_id: "f3", text: "ok" },
    { seq: 8, kind: "tool_use", tool_name: "Bash", tool_use_id: "f4", text: "bun test billing", detail: "bun test billing", runs_tests: true },
    { seq: 9, kind: "tool_result", tool_use_id: "f4", text: "11 pass, 1 fail", is_error: true,
      output_lines: ["✗ invoice > applies discount before tax", "  expected 90.00, received 99.00", "11 pass", "1 fail"], output_total: 40,
      tests: { runner: "bun", total: 12, passed: 11, failed: 1, duration: "1.8s", groups_total: 3,
        groups: [{ name: "src/billing/invoice.test.ts", passed: 3, total: 4, failed: 1, failures: [{ name: "applies discount before tax", error: "expected 90.00, received 99.00" }] }] } },
    { seq: 10, kind: "assistant_text", text: "One invoice test still expects the old order. Checking whether the test or the code is wrong." },
    { seq: 11, kind: "tool_use", tool_name: "Read", tool_use_id: "f5", text: "src/billing/invoice.test.ts", detail: "src/billing/invoice.test.ts" },
    { seq: 12, kind: "tool_result", tool_use_id: "f5", text: "88 lines", output_total: 88 },
    { seq: 13, kind: "tool_use", tool_name: "Bash", tool_use_id: "f6", text: "bun test billing", detail: "bun test billing", runs_tests: true },
  ],
  "sa-tests": [
    { seq: 1, kind: "user_text", text: "Update the invoice tests for the new discount order." },
    { seq: 2, kind: "tool_use", tool_name: "Read", tool_use_id: "u1", text: "src/billing/invoice.test.ts", detail: "src/billing/invoice.test.ts" },
    { seq: 3, kind: "tool_result", tool_use_id: "u1", text: "88 lines", output_total: 88 },
    { seq: 4, kind: "tool_use", tool_name: "Edit", tool_use_id: "u2", text: "src/billing/invoice.test.ts", detail: "src/billing/invoice.test.ts",
      diff: diff(28, 3, ["+  it(\"applies discount before tax\", () => {", "+    expect(total(order)).toEqual(money(90));", "+  });"]) },
    { seq: 5, kind: "tool_result", tool_use_id: "u2", text: "ok" },
    { seq: 6, kind: "tool_use", tool_name: "Edit", tool_use_id: "u3", text: "src/billing/billing.service.ts", detail: "src/billing/billing.service.ts",
      diff: diff(2, 1, ["-export function total(order: Order) {", "+export function total(order: Order): Money {"]) },
    { seq: 7, kind: "tool_result", tool_use_id: "u3", text: "ok" },
    { seq: 8, kind: "tool_use", tool_name: "Bash", tool_use_id: "u4", text: "bun test invoice", detail: "bun test invoice", runs_tests: true },
    { seq: 9, kind: "tool_result", tool_use_id: "u4", text: "4 pass", output_lines: ["4 pass", "0 fail"], output_total: 6,
      tests: { runner: "bun", total: 4, passed: 4, failed: 0, duration: "0.6s", groups_total: 1, groups: [{ name: "src/billing/invoice.test.ts", passed: 4, total: 4, failed: 0, failures: [] }] } },
  ],
  "sa-find": [
    { seq: 1, kind: "user_text", text: "Find every place that calls applyTax or computes tax by hand." },
    { seq: 2, kind: "tool_use", tool_name: "Grep", tool_use_id: "g1", text: "applyTax", detail: "applyTax" },
    { seq: 3, kind: "tool_result", tool_use_id: "g1", text: "4 matches", output_lines: ["src/billing/billing.service.ts:41", "src/billing/invoice.ts:18", "src/billing/tax.ts:7", "src/billing/tax.test.ts:12"], output_total: 4 },
    { seq: 4, kind: "tool_use", tool_name: "Grep", tool_use_id: "g2", text: "\\* 0\\.(1|2)", detail: "\\* 0\\.(1|2)" },
    { seq: 5, kind: "tool_result", tool_use_id: "g2", text: "0 matches", output_total: 0 },
    { seq: 6, kind: "tool_use", tool_name: "Bash", tool_use_id: "g3", text: "rg -n tax --type ts ../", detail: "rg -n tax --type ts ../" },
  ],
  "sa-sec": [
    { seq: 1, kind: "user_text", text: "Security review of PR 42: read-only, report findings with file:line." },
    { seq: 2, kind: "tool_use", tool_name: "Bash", tool_use_id: "s1", text: "git diff main...fix/discount-order --stat", detail: "git diff main...fix/discount-order --stat" },
    { seq: 3, kind: "tool_result", tool_use_id: "s1", text: "3 files changed", output_lines: [" src/billing/discount.ts | 18 +++++---", " src/billing/billing.service.ts | 8 ++--", " src/billing/invoice.test.ts | 41 ++++++++++"], output_total: 3 },
    { seq: 4, kind: "tool_use", tool_name: "Read", tool_use_id: "s2", text: "src/billing/discount.ts", detail: "src/billing/discount.ts" },
    { seq: 5, kind: "tool_result", tool_use_id: "s2", text: "120 lines", output_total: 120 },
    { seq: 6, kind: "tool_use", tool_name: "Read", tool_use_id: "s3", text: "src/billing/invoice.ts", detail: "src/billing/invoice.ts" },
    { seq: 7, kind: "tool_result", tool_use_id: "s3", text: "64 lines", output_total: 64 },
    { seq: 8, kind: "tool_use", tool_name: "Grep", tool_use_id: "s4", text: "console.log", detail: "console.log" },
    { seq: 9, kind: "tool_result", tool_use_id: "s4", text: "1 match", output_lines: ["src/billing/invoice.ts:52"], output_total: 1 },
    { seq: 10, kind: "assistant_text", text: "Two findings. 1) discount.ts:14 accepts a negative rate, so a discount can raise the price. 2) invoice.ts:52 logs the customer's tax id in plain text. Nothing else blocks the PR." },
  ],
};

/** A ficha que o core montaria desses transcripts (`subagent_round_brief`),
 *  escrita à mão na forma do core. */
const touch = (path: string, added: number, removed: number) => ({ path, display: path, added, removed });
export const DOCK_ROUND_BRIEF: RoundBrief = {
  round: 1,
  at_ms: NOW,
  briefs: [
    {
      agent_id: "sa-fix",
      files: [touch("src/billing/discount.ts", 12, 4), touch("src/billing/billing.service.ts", 6, 2)],
      added: 18,
      removed: 6,
      tests: {
        runner: "bun", total: 12, passed: 11, failed: 1, duration: "1.8s", groups_total: 3,
        groups: [{ name: "src/billing/invoice.test.ts", passed: 3, total: 4, failed: 1, failures: [{ name: "applies discount before tax", error: "expected 90.00, received 99.00" }] }],
      },
      errors: 1,
      steps: ["read", "edit", "edit", "fail", "read", "now"],
      last_text: "One invoice test still expects the old order. Checking whether the test or the code is wrong.",
      last_activity_ms: NOW - 4000,
      stuck_ms: null,
      overlaps: [{ path: "src/billing/billing.service.ts", display: "src/billing/billing.service.ts", with_agent_id: "sa-tests", with_description: "Update invoice tests" }],
    },
    {
      agent_id: "sa-tests",
      files: [touch("src/billing/invoice.test.ts", 28, 3), touch("src/billing/billing.service.ts", 2, 1)],
      added: 30,
      removed: 4,
      tests: { runner: "bun", total: 4, passed: 4, failed: 0, duration: "0.6s", groups_total: 1, groups: [{ name: "src/billing/invoice.test.ts", passed: 4, total: 4, failed: 0, failures: [] }] },
      errors: 0,
      steps: ["read", "edit", "edit", "run"],
      last_text: null,
      last_activity_ms: NOW - 2000,
      stuck_ms: null,
      overlaps: [{ path: "src/billing/billing.service.ts", display: "src/billing/billing.service.ts", with_agent_id: "sa-fix", with_description: "Fix discount order" }],
    },
    {
      agent_id: "sa-find",
      files: [],
      added: 0,
      removed: 0,
      tests: null,
      errors: 0,
      steps: ["search", "search", "now"],
      last_text: null,
      last_activity_ms: NOW - 160_000,
      stuck_ms: 160_000,
      overlaps: [],
    },
    {
      agent_id: "sa-sec",
      files: [],
      added: 0,
      removed: 0,
      tests: null,
      errors: 0,
      steps: ["run", "read", "read", "search"],
      last_text: "Two findings. 1) discount.ts:14 accepts a negative rate, so a discount can raise the price. 2) invoice.ts:52 logs the customer's tax id in plain text. Nothing else blocks the PR.",
      last_activity_ms: NOW - 30_000,
      stuck_ms: null,
      overlaps: [],
    },
  ],
};

// --- Doca com sub do sub (quadro DocaSubDoSub22) -----------------------------
// Rodadas sintéticas, escritas à mão: um subagente que abre outro, três
// níveis, e uma rodada cheia para a faixa.
const nestDone: SubagentRun = {
  ...leaf("sa-plan", "Plan", "split the rollout", 95),
  status: "done",
  ended_at_ms: NOW - 40_000,
  summary: "Three steps: ship the schema behind a flag, backfill in batches, then flip the read path.",
  activity_tool: null,
  activity_detail: null,
};
const nestParent: SubagentRun = {
  ...leaf("sa-migr", "general-purpose", "write migration tests", 70),
  activity_tool: "Agent",
  activity_detail: "find test fixtures",
  activity_at_ms: NOW - 21_000,
};
const nestChild = leaf("sa-fixt", "Explore", "find test fixtures", 21, "sa-migr");
/** Um filho: `write migration tests` abriu `find test fixtures`. */
export const NEST_ROUND_1: SubagentRun[] = [
  leaf("sa-auth", "Explore", "map the auth module", 48),
  nestParent,
  nestChild,
  nestDone,
];
/** Filho de filho: `find test fixtures` abriu `read seed files`. */
export const NEST_ROUND_2: SubagentRun[] = [
  leaf("sa-auth", "Explore", "map the auth module", 48),
  nestParent,
  { ...nestChild, activity_tool: "Agent", activity_detail: "read seed files", activity_at_ms: NOW - 6000 },
  { ...leaf("sa-seed", "Explore", "read seed files", 6, "sa-fixt"), activity_detail: "db/seeds/users.sql" },
  nestDone,
];
/** Rodada cheia: treze subagentes, duas famílias, um filho parado. */
export const NEST_ROUND_MANY: SubagentRun[] = [
  ...NEST_ROUND_2,
  leaf("sa-flags", "Explore", "list feature flags", 80),
  { ...leaf("sa-lint", "general-purpose", "fix lint warnings", 210), activity_tool: "Agent", activity_detail: "read eslint rules" },
  { ...leaf("sa-rules", "Explore", "read eslint rules", 190, "sa-lint"), activity_tool: "Bash", activity_detail: "rg -n no-floating ../", activity_at_ms: NOW - 150_000 },
  leaf("sa-docs", "general-purpose", "update the changelog", 90),
  leaf("sa-bench", "general-purpose", "run the benchmarks", 120),
  leaf("sa-types", "Explore", "check the public types", 100),
  leaf("sa-deps", "Explore", "audit the dependencies", 110),
  leaf("sa-ci", "Explore", "read the CI config", 75),
];

// --- Aviso de fim de filho (quadro CartaoFimDeFilho22) -----------------------
// Um subagente com cinco filhos: dois entregaram relatório e depois veio o
// aviso de fim, um terminou sem handback (o relatório vem no próprio aviso),
// um só o aviso, um foi interrompido. Escrito à mão.
export const CHILD_END_ROUND: SubagentRun[] = [
  { ...leaf("ce-docs", "general-purpose", "document the webhook API", 228), activity_tool: "Write", activity_detail: "docs/webhooks.md", activity_at_ms: NOW - 3000 },
  finished(leaf("ce-ep", "Explore", "list webhook endpoints", 214, "ce-docs"), 92, "Two endpoints."),
  finished(leaf("ce-retry", "Explore", "map retry policy", 212, "ce-docs"), 48, "Five attempts."),
  finished(leaf("ce-keys", "general-purpose", "warm the docs cache", 210, "ce-docs"), 31, ""),
  { ...finished(leaf("ce-rate", "Explore", "audit rate limits", 208, "ce-docs"), 125, ""), interrupted: true },
  finished(leaf("ce-sig", "Explore", "check signature header", 206, "ce-docs"), 17, "HMAC-SHA256."),
];
/** O aviso de fim como o core manda (`task_notifications`). */
const childEnd = (
  seq: number,
  agent_id: string,
  name: string,
  status: string,
  duration_ms: number,
  verb = "finished",
): TranscriptEntry => ({
  seq,
  kind: "user_text",
  text: `Agent "${name}" ${verb} · ${status}`,
  report: { agent_id, name, kind: "finished", status, duration_ms },
});
export const CHILD_END_TRANSCRIPT: TranscriptEntry[] = [
  { seq: 1, kind: "user_text", text: "Document the webhook API in docs/webhooks.md: endpoints, retry policy and rate limits." },
  { seq: 2, kind: "tool_use", tool_name: "Agent", tool_use_id: "c1", text: "list webhook endpoints", detail: "list webhook endpoints" },
  { seq: 3, kind: "tool_use", tool_name: "Agent", tool_use_id: "c2", text: "map retry policy", detail: "map retry policy" },
  { seq: 4, kind: "tool_use", tool_name: "Agent", tool_use_id: "c3", text: "warm the docs cache", detail: "warm the docs cache" },
  { seq: 5, kind: "tool_use", tool_name: "Agent", tool_use_id: "c4", text: "audit rate limits", detail: "audit rate limits" },
  { seq: 6, kind: "tool_result", tool_use_id: "c1", text: "Launched in the background." },
  { seq: 7, kind: "tool_result", tool_use_id: "c2", text: "Launched in the background." },
  { seq: 8, kind: "tool_result", tool_use_id: "c3", text: "Launched in the background." },
  { seq: 9, kind: "tool_result", tool_use_id: "c4", text: "Launched in the background." },
  childEnd(10, "ce-keys", "warm the docs cache", "completed", 31_000),
  { seq: 11, kind: "user_text", report: { agent_id: "ce-retry", name: "map retry policy" },
    text: "Five attempts with exponential backoff (1s, 5s, 30s, 5m, 1h), then the delivery is marked failed. Source: src/webhooks/retry.ts:18." },
  childEnd(12, "ce-retry", "map retry policy", "completed", 48_000),
  { seq: 13, kind: "user_text", report: { agent_id: "ce-ep", name: "list webhook endpoints" },
    text: "Two endpoints: POST /webhooks (register) and POST /webhooks/:id/test (send a sample event). Both require the X-Signature header." },
  childEnd(14, "ce-ep", "list webhook endpoints", "completed", 92_000),
  // Terminou sem handback: o relatório vem no `<result>` do aviso.
  { seq: 15, kind: "user_text",
    report: { agent_id: "ce-sig", name: "check signature header", kind: "finished_report", status: "completed", duration_ms: 17_000 },
    text: "X-Signature is an HMAC-SHA256 of the raw body, hex encoded, keyed by the endpoint secret. Verified in ~/tyba-service/src/webhooks/verify.ts:9." },
  childEnd(16, "ce-rate", "audit rate limits", "killed", 125_000, "was stopped"),
  { seq: 17, kind: "assistant_text", text: "Endpoints and retries are covered. The rate-limit audit was stopped, so I will leave that section as a TODO." },
  { seq: 18, kind: "tool_use", tool_name: "Write", tool_use_id: "c5", text: "docs/webhooks.md", detail: "docs/webhooks.md",
    diff: diff(41, 0, ["+# Webhooks", "+", "+## Endpoints", "+- `POST /webhooks` registers a URL."]) },
];

const nestBrief = (
  agent_id: string,
  steps: RoundBrief["briefs"][number]["steps"],
  extra: Partial<RoundBrief["briefs"][number]> = {},
): RoundBrief["briefs"][number] => ({
  agent_id,
  files: [],
  added: 0,
  removed: 0,
  tests: null,
  errors: 0,
  steps,
  last_text: null,
  last_activity_ms: NOW - 3000,
  stuck_ms: null,
  overlaps: [],
  ...extra,
});
export const NEST_ROUND_BRIEF: RoundBrief = {
  round: 1,
  at_ms: NOW,
  briefs: [
    nestBrief("sa-auth", ["search", "read", "read", "now"]),
    nestBrief("sa-migr", ["read", "read", "edit", "now"], {
      files: [touch("tests/migrations/users.test.ts", 34, 0)],
      added: 34,
      last_text: "I need the fixtures the old suite used before writing the rollback test.",
      last_activity_ms: NOW - 21_000,
    }),
    nestBrief("sa-fixt", ["search", "read", "now"], {
      last_text: "Fixtures live in tests/fixtures; the seeds are loaded from db/seeds.",
    }),
    nestBrief("sa-seed", ["read", "now"]),
    nestBrief("sa-plan", ["read", "read", "search", "read"], {
      last_text: "Three steps: ship the schema behind a flag, backfill in batches, then flip the read path.",
    }),
    nestBrief("sa-flags", ["search", "now"]),
    nestBrief("sa-lint", ["run", "edit", "edit", "now"], { files: [touch("src/jobs/retry.ts", 6, 4)], added: 6, removed: 4 }),
    nestBrief("sa-rules", ["read", "search", "now"], { stuck_ms: 150_000, last_activity_ms: NOW - 150_000 }),
    nestBrief("sa-docs", ["read", "edit", "now"], { files: [touch("CHANGELOG.md", 9, 0)], added: 9 }),
    nestBrief("sa-bench", ["run", "now"]),
    nestBrief("sa-types", ["read", "read", "now"]),
    nestBrief("sa-deps", ["read", "now"]),
    nestBrief("sa-ci", ["read", "now"]),
  ],
};

/** O subagente em foco por sessão (o `focused` do core), semeado pela tela. */
export const SUBAGENT_FOCUS: Record<string, string> = {};

export const HANDOFF_TARGETS: HandoffTarget[] = [
  { agent: "codex", label: "Codex", available: true, reason: null },
  { agent: "gemini", label: "Gemini", available: false, reason: "sem suporte ainda" },
];

// --- Orbit ------------------------------------------------------------------

/** O grafo do quadro Orbit: o Terminal · api, o Revisor e o plano dele, nas
 *  posições do quadro (que está a 116%). */
const Q = (px: number) => Math.round(px / 1.16);
export const ORBIT_GRAPH: Graph = {
  id: "graph-teste",
  name: "teste grafo",
  dir: REPO.api,
  nodes: [
    {
      id: "n-term",
      title: "Terminal · api",
      kind: { type: "terminal", dir: REPO.api },
      position: { x: Q(90), y: Q(150) },
      size: { w: Q(550), h: Q(300) },
    },
    {
      id: "n-rev",
      title: "Revisor",
      kind: { type: "agent", runner: "claude", role: "Revisor", prompt: "Revise o billing.", dir: REPO.api },
      position: { x: Q(760), y: Q(300) },
      size: { w: Q(520), h: Q(270) },
    },
    {
      id: "n-plan",
      title: "Plano",
      kind: { type: "note", markdown: "- [x] Ler o contexto\n- [ ] Rodar a suíte" },
      position: { x: Q(560), y: Q(600) },
      size: { w: Q(300), h: Q(150) },
    },
  ],
  // O quadro liga Terminal → Revisor por "contexto"; o core não aceita essa
  // ligação (o Terminal só produz plano e controle) e a apaga ao abrir.
  edges: [{ id: "e-mem", from: "n-rev", to: "n-plan", kind: "memory" }],
  variables: { port: "3000", api_key: "" },
  secrets: ["api_key"],
};

/** Sessões do run ao vivo do quadro (o shell do Terminal e o claude do Revisor). */
export const ORBIT_SESSION = { term: "orbit-term", rev: "orbit-rev" };

/** As mesmas sessões como o core as lista (`list_sessions`). */
export const ORBIT_SESSIONS: Session[] = [
  {
    id: ORBIT_SESSION.term,
    kind: { type: "shell" },
    title: "Terminal · api",
    repo_root: REPO.api,
    worktree: null,
    status: { state: "idle", summary: null },
    attention: false,
    created_at: new Date(NOW - 13_000).toISOString(),
  },
  {
    id: ORBIT_SESSION.rev,
    kind: { type: "agent", runner: "claude_code" },
    title: "Revisor",
    repo_root: REPO.api,
    worktree: null,
    status: { state: "awaiting_input", hint: "bun run test", reason: "native_prompt" },
    attention: true,
    created_at: new Date(NOW - 60_000).toISOString(),
  },
];

/** A sessão ao vivo do quadro: o Terminal aberto há 13 s, o Revisor esperando você há 40 s. */
export const ORBIT_RUN: Run = {
  id: "run-24",
  graphId: "graph-teste",
  number: 24,
  startedAt: NOW - 13_000,
  finishedAt: null,
  status: "running",
  terminals: ["n-term"],
  waitingYou: ["n-rev"],
  nodes: {
    "n-term": orbitNode({ status: "running", sessionId: ORBIT_SESSION.term, startedAt: NOW - 13_000 }),
    "n-rev": orbitNode({
      status: "running",
      sessionId: ORBIT_SESSION.rev,
      startedAt: NOW - 60_000,
      inbox: 2,
      waitingYou: { reason: "permission", since: NOW - 40_000, hint: "Rodar bun run test?" },
    }),
  },
};

function orbitNode(over: Partial<NodeRun>): NodeRun {
  return { status: "waiting", sessionId: null, startedAt: null, finishedAt: null, exitCode: null, outputs: {}, reason: null, ...over };
}

// Quadro SshHosts: cinco hosts em Produção, Staging e Sem grupo, só o prod-01
// conectado, com duas sessões. Endereços de documentação (RFC 5737).
export const SSH_HOST_GROUPS: HostGroup[] = [
  { id: "grp-prod", name: "Produção", color: "red", notes: null, position: 0, created_at: ago(30 * DAY) },
  { id: "grp-staging", name: "Staging", color: "blue", notes: null, position: 1, created_at: ago(30 * DAY) },
];

function sshHost(over: Partial<Host> & Pick<Host, "id" | "alias" | "hostname">): Host {
  return {
    port: null,
    username: "deploy",
    identity_file: "~/.ssh/id_ed25519",
    auth_method: "file",
    proxy_jump: null,
    group_id: null,
    color: null,
    notes: null,
    position: 0,
    tunnels: [],
    created_at: ago(30 * DAY),
    last_connected_at: null,
    ...over,
  };
}

export const SSH_HOSTS: Host[] = [
  sshHost({ id: "host-prod", alias: "prod-01", hostname: "203.0.113.10", group_id: "grp-prod", color: "red", last_connected_at: ago(MIN) }),
  sshHost({ id: "host-prod-02", alias: "prod-02", hostname: "203.0.113.11", group_id: "grp-prod", color: "red", position: 1, last_connected_at: ago(3 * DAY) }),
  sshHost({ id: "host-staging", alias: "staging", hostname: "198.51.100.7", group_id: "grp-staging", color: "blue", identity_file: null, auth_method: "password", last_connected_at: ago(DAY) }),
  sshHost({ id: "host-vps", alias: "vps-lab", hostname: "192.0.2.24", username: "root", color: "violet", last_connected_at: ago(3 * DAY) }),
  sshHost({ id: "host-pi", alias: "raspberry", hostname: "192.0.2.50", username: "pi", port: 2222, identity_file: "~/.ssh/id_rsa", position: 1 }),
];

/** Quadro RemotoR1: um host por estado do daemon (sintéticos, domínio `exemplo`). */
export const REMOTE_HOSTS: Host[] = [
  sshHost({ id: "host-build", alias: "build-01", hostname: "build-01.exemplo", username: "dev", port: 22 }),
  sshHost({ id: "host-gpu", alias: "gpu-02", hostname: "gpu-02.exemplo", username: "ml", port: 2222, position: 1 }),
  sshHost({ id: "host-ci", alias: "ci-03", hostname: "ci-03.exemplo", username: "ci", port: 22, position: 2 }),
  sshHost({ id: "host-legado", alias: "legado-04", hostname: "legado-04.exemplo", username: "dev", port: 22, position: 3 }),
  sshHost({ id: "host-mac", alias: "mac-05", hostname: "mac-05.exemplo", username: "dev", port: 22, position: 4 }),
  sshHost({ id: "host-stage", alias: "stage-06", hostname: "stage-06.exemplo", username: "deploy", port: 22, position: 5 }),
];

const remoteSession = (
  id: string,
  cols: number,
  rows: number,
  alive: boolean,
  attached: boolean,
  label: string | null = null,
  orbit = false,
) => ({
  id,
  cols,
  rows,
  alive,
  exit_code: alive ? null : 0,
  attached,
  label,
  orbit,
});

export const REMOTE_DAEMONS: Record<string, RemoteHostDaemon> = {
  "host-build": {
    consent: { kind: "always" },
    quiet_installed: false,
    checked: {
      at_ms: new Date(new Date(NOW).setHours(14, 3, 0, 0)).getTime(),
      daemon: {
        state: "installed",
        version: "2.0.1",
        path: "~/.tyba/remote-server/tyba-ptyd-2.0.1",
        socket_dir: "/tmp/tyba-channel-1000/",
        linger: false,
        link: "forwarded",
        // Quadro 4 do RemotoR2: a "api" é a sessão do pane do preview (aberta aqui).
        sessions: [
          remoteSession(ID.prod, 132, 38, true, true, "api"),
          remoteSession("c51d0e88-0000-4000-8000-000000000004", 120, 36, true, true, "deploy-log"),
          remoteSession("a20f7b3e-0000-4000-8000-000000000005", 120, 36, true, false, "migração-db"),
          remoteSession("b04e6d17-0000-4000-8000-000000000002", 100, 30, true, false, null, true),
          remoteSession("e91c0a5f-0000-4000-8000-000000000003", 80, 24, false, false, "build"),
        ],
      },
    },
  },
  "host-gpu": { consent: { kind: "ask" }, quiet_installed: false, checked: { at_ms: NOW, daemon: { state: "missing" } } },
  "host-ci": { consent: { kind: "never" }, quiet_installed: false, checked: null },
  // "Outra versão" ainda chega do core como "Sem daemon" (escolha 5).
  "host-legado": { consent: { kind: "ask" }, quiet_installed: false, checked: { at_ms: NOW, daemon: { state: "missing" } } },
  "host-mac": {
    consent: { kind: "ask" },
    quiet_installed: false,
    checked: { at_ms: NOW, daemon: { state: "unsupported", os: "Darwin", arch: "arm64" } },
  },
  "host-stage": {
    consent: { kind: "ask" },
    quiet_installed: false,
    checked: { at_ms: NOW, daemon: { state: "unsafe", component: "tyba_dir", reason: "writable" } },
  },
};

const tplNode = (
  id: string,
  title: string,
  kind: Template["nodes"][number]["kind"],
  x: number,
  y: number,
  w = 520,
  h = 270,
): Template["nodes"][number] => ({ id, title, kind, position: { x, y }, size: { w, h } });

// Quadro MoldesOrbit (B4): três moldes da biblioteca, sintéticos. O primeiro
// leva as variáveis do quadro (a secreta só com o nome) e um Serviço.
export const ORBIT_TEMPLATES: Template[] = [
  {
    id: "tpl-revisao",
    name: "revisão-noturna",
    nodes: [
      tplNode("a", "revisor", { type: "agent", runner: "claude", role: "", prompt: "revise o diff com {{MODELO}}", dir: "" }, 0, 0),
      tplNode("n", "plano.md", { type: "note", markdown: "## Plano\n- [ ] teste do 503" }, 620, 0, 300, 150),
      tplNode("b", "testes", { type: "agent", runner: "claude", role: "", prompt: "bun test {{API_URL}} {{GITHUB_TOKEN}}", dir: "web" }, 0, 360),
      tplNode(
        "s",
        "api",
        { type: "service", source: { type: "container", containerId: "", name: "api-1", project: "loja", service: "api" } },
        620,
        380,
        300,
        220,
      ),
    ],
    edges: [
      { id: "e1", from: "a", to: "n", kind: "memory" },
      { id: "e2", from: "a", to: "b", kind: "diff" },
    ],
    variables: { API_URL: "http://localhost:3000", GITHUB_TOKEN: "", MODELO: "sonnet" },
    secrets: ["GITHUB_TOKEN"],
  },
  {
    id: "tpl-triagem",
    name: "triagem-de-issue",
    nodes: [
      tplNode("a", "triagem", { type: "agent", runner: "claude", role: "", prompt: "", dir: "" }, 0, 0),
      tplNode("n", "issues.md", { type: "note", markdown: "" }, 620, 0, 300, 150),
    ],
    edges: [{ id: "e1", from: "a", to: "n", kind: "memory" }],
    variables: {},
    secrets: [],
  },
  {
    id: "tpl-deploy",
    name: "deploy-staging",
    nodes: [
      tplNode("p", "build", { type: "process", command: "bun run build", output: "log", file: null, dir: "" }, 0, 0),
      tplNode("s", "staging", { type: "service", source: { type: "port", sessionId: null, port: 8080 } }, 620, 0, 300, 220),
      tplNode("a", "conferir", { type: "agent", runner: "codex", role: "", prompt: "", dir: "" }, 0, 360),
    ],
    edges: [{ id: "e1", from: "p", to: "a", kind: "log" }],
    variables: {},
    secrets: [],
  },
];

// --- Orbit · grupos (quadro GruposOrbit, B3) --------------------------------

const groupAgent = (id: string, title: string, runner: "claude" | "codex", role: string) => ({
  id,
  title,
  kind: { type: "agent" as const, runner, role, prompt: `Revise o diff: ${role}.`, dir: REPO.api },
  position: { x: 380, y: 60 },
  size: { w: 520, h: 270 },
});

/** O grupo do quadro: quatro revisores, a tarefa que entra e o sintetizador que espera todos. */
export const ORBIT_GROUP_ID = "grp-revisao";
export const ORBIT_GROUP_GRAPH: Graph = {
  id: "graph-grupos",
  name: "revisão em banda",
  dir: REPO.api,
  nodes: [
    {
      id: "g-task",
      title: "tarefa.md",
      kind: { type: "note", markdown: "Revise o diff da branch: cada um no seu tema." },
      position: { x: 0, y: 120 },
      size: { w: 260, h: 150 },
    },
    groupAgent("g-a", "revisor-a", "claude", "segurança"),
    groupAgent("g-b", "revisor-b", "codex", "desempenho"),
    groupAgent("g-c", "revisor-c", "claude", "testes"),
    groupAgent("g-d", "revisor-d", "codex", "docs"),
    {
      id: "g-sint",
      title: "sintetizador",
      kind: { type: "agent", runner: "claude", role: "", prompt: "Junte as quatro revisões.", dir: REPO.api },
      position: { x: 1040, y: 100 },
      size: { w: 420, h: 220 },
    },
  ],
  edges: [
    { id: "ge-in", from: "g-task", to: ORBIT_GROUP_ID, kind: "context" },
    { id: "ge-out", from: ORBIT_GROUP_ID, to: "g-sint", kind: "context" },
  ],
  groups: [{ id: ORBIT_GROUP_ID, name: "Revisão em banda", members: ["g-a", "g-b", "g-c", "g-d"] }],
  variables: {},
  secrets: [],
};

/** G1: os quatro ainda soltos, em coluna, antes de agrupar. */
export const ORBIT_GROUP_LOOSE: Graph = {
  ...ORBIT_GROUP_GRAPH,
  nodes: ORBIT_GROUP_GRAPH.nodes.map((n, i) =>
    n.id.startsWith("g-") && n.kind.type === "agent" && n.id !== "g-sint"
      ? { ...n, position: { x: 380, y: (i - 1) * 300 }, size: { w: 420, h: 220 } }
      : n,
  ),
  edges: [{ id: "ge-in", from: "g-task", to: "g-a", kind: "context" }],
  groups: [],
};

const memberSessions = { a: "grp-a", b: "grp-b", c: "grp-c", d: "grp-d" };

/** G2/G4/G6: um rodando, um esperando você, um pronto, um que falhou. */
export const ORBIT_GROUP_RUN: Run = {
  id: "run-31",
  graphId: "graph-grupos",
  number: 31,
  startedAt: NOW - 95_000,
  finishedAt: null,
  status: "running",
  waitingYou: ["g-b"],
  liveAgents: [memberSessions.c],
  nodes: {
    "g-task": orbitNode({ status: "done", startedAt: NOW - 95_000, finishedAt: NOW - 94_000 }),
    "g-a": orbitNode({ status: "running", sessionId: memberSessions.a, startedAt: NOW - 90_000 }),
    "g-b": orbitNode({
      status: "running",
      sessionId: memberSessions.b,
      startedAt: NOW - 90_000,
      waitingYou: { reason: "permission", since: NOW - 20_000, hint: "Rodar bun run bench?" },
    }),
    "g-c": orbitNode({
      status: "done",
      sessionId: memberSessions.c,
      startedAt: NOW - 90_000,
      finishedAt: NOW - 30_000,
      exitCode: 0,
    }),
    "g-d": orbitNode({
      status: "failed",
      sessionId: memberSessions.d,
      startedAt: NOW - 90_000,
      finishedAt: NOW - 40_000,
      exitCode: 1,
    }),
    "g-sint": orbitNode({ status: "waiting" }),
  },
};

/** G3: a tarefa chegou aos 4; três rodando, o c pronto (o quadro). */
export const ORBIT_GROUP_RUN_G3: Run = {
  ...ORBIT_GROUP_RUN,
  waitingYou: [],
  liveAgents: [memberSessions.c],
  nodes: {
    "g-task": ORBIT_GROUP_RUN.nodes["g-task"],
    ...Object.fromEntries(
      (["a", "b", "d"] as const).map((m) => [
        `g-${m}`,
        orbitNode({ status: "running", sessionId: memberSessions[m], startedAt: NOW - 90_000 }),
      ]),
    ),
    "g-c": ORBIT_GROUP_RUN.nodes["g-c"],
    "g-sint": orbitNode({ status: "waiting" }),
  },
};

/** G6: três prontos, o c falhou e o sintetizador ficou pulado (o quadro). */
export const ORBIT_GROUP_RUN_G6: Run = {
  ...ORBIT_GROUP_RUN,
  waitingYou: [],
  liveAgents: [],
  nodes: {
    "g-task": ORBIT_GROUP_RUN.nodes["g-task"],
    ...Object.fromEntries(
      (["a", "b", "d"] as const).map((m) => [
        `g-${m}`,
        orbitNode({
          status: "done",
          sessionId: memberSessions[m],
          startedAt: NOW - 90_000,
          finishedAt: NOW - 30_000,
          exitCode: 0,
        }),
      ]),
    ),
    "g-c": orbitNode({
      status: "failed",
      sessionId: memberSessions.c,
      startedAt: NOW - 90_000,
      finishedAt: NOW - 40_000,
      exitCode: 1,
    }),
    "g-sint": orbitNode({ status: "skipped" }),
  },
};

/** G5: o d ainda não rodou (sem sessão); o b segue esperando você. */
export const ORBIT_GROUP_RUN_G5: Run = {
  ...ORBIT_GROUP_RUN,
  nodes: Object.fromEntries(
    Object.entries(ORBIT_GROUP_RUN.nodes).filter(([id]) => id !== "g-d"),
  ),
};
