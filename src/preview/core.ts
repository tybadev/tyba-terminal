// Core falso do preview: responde aos `invoke` com os dados de `fixtures.ts`
// e guarda o pouco estado que as telas leem do core (layout, gaveta). Só
// existe no `vite dev` (`preview.html`); o bundle do Tauri não o importa.

import { emit } from "@tauri-apps/api/event";

import type { CliInstallReport, DrawerState, Host, HostGroup, LayoutState, RecentFolder, RemoteHostDaemon, RepoSnapshot, Session, Workspace } from "../lib/ipc";
import type { Graph, Run } from "../lib/orbit";
import type { AccountProfileView, AccountStatus } from "../lib/accountProfile";
import type { Template } from "../lib/orbitTemplate";
import type { ClipInfo, Mark } from "../lib/orbitDesign";
import {
  DESIGN_GRAPH,
  DESIGN_PAGE,
  DESIGN_RUN,
  DESIGN_RUN_WAITING,
  DESIGN_URL,
  elementAt as designElementAt,
  frozenAt,
  paintPage,
} from "./fixtures-design";
import {
  BLOCKS,
  HOME,
  ID,
  SCREENS,
  HOST_GROUPS,
  HOSTS,
  NOTIFICATIONS,
  RUNNING,
  SESSIONS,
  THEMES,
  initialLayout,
} from "./fixtures";
import {
  BRANCH,
  CONTAINER_LOG,
  CONTAINERS,
  DECORATIONS,
  HANDOFF_TARGETS,
  ORBIT_GRAPH,
  ORBIT_RUN,
  ORBIT_GROUP_GRAPH,
  ORBIT_GROUP_LOOSE,
  ORBIT_GROUP_RUN,
  ORBIT_GROUP_RUN_G3,
  ORBIT_GROUP_RUN_G5,
  ORBIT_GROUP_RUN_G6,
  ORBIT_SESSIONS,
  ORBIT_TEMPLATES,
  PANEL_USAGE,
  PR_DETAIL,
  PR_PAGE,
  RUN_LOG,
  SUBAGENTS,
  SUBAGENT_FOCUS,
  SUBAGENT_TRANSCRIPTS,
  TAILNET_DEVICES,
  TAILNET_HERE,
  TAILNET_STATUS,
  TURN_PANEL_GUTTER,
  MARKDOWN_SRC,
  TURN_PANEL_SRC,
  WORKFLOW_JOBS,
  WORKFLOW_RUNS,
  listDir,
} from "./fixtures-screens";

type Args = Record<string, unknown>;
type Handler = (args: Args) => unknown;

export const state = {
  theme: "dark" as "dark" | "light",
  /** O modo salvo; "system" segue o `prefers-color-scheme` do navegador. */
  mode: null as "system" | null,
  font: null as "mono" | "grotesk" | null,
  layout: initialLayout(),
  drawers: [] as DrawerState[],
  /** A branch do repo api: a do quadro Header ("main") nas telas do shell;
   *  a do PR nas do Git. */
  branch: BRANCH,
  /** Sessões cujo shell ainda não chegou ao prompt (o Loader do quadro Main). */
  booting: [] as string[],
  /** Repos a mais no `repo_snapshots`, só no cenário que pede. */
  snapshots: [] as RepoSnapshot[],
  /** Perfis (quadro Perfis): só nos cenários que pedem; nos outros, nenhum. */
  profiles: [] as AccountProfileView[],
  /** Perfil na sessão: o que roda no pane ao trocar de perfil (a confirmação
   *  da prancha 7); nulo, reabre direto. */
  profileRunning: null as string | null,
  /** Tailscale de pé com os aparelhos do quadro ParearAparelho22 (Q4). */
  tailnet: false,
  /** Pastas recentes da tela inicial. */
  recentFolders: [] as RecentFolder[],
};

// Quadro Perfis: dados fictícios do próprio quadro (Client e Personal).
export const PREVIEW_PROFILES: AccountProfileView[] = [
  {
    id: "acme",
    name: "Client",
    color: "blue",
    folders: ["~/acme/*", "~/clients/acme-*"],
    git_access: "https_gh",
    git_name: "Dev",
    git_email: "dev@client.example",
    vars: [],
    dir: "~/.tyba/profiles/acme",
  },
  {
    id: "pessoal",
    name: "Personal",
    color: "green",
    folders: ["~/personal/*"],
    git_access: "https_gh",
    git_name: "Dev",
    git_email: "dev@personal.example",
    vars: [],
    dir: "~/.tyba/profiles/pessoal",
  },
];
const PROFILE_STATUS: Record<string, AccountStatus> = {
  acme: {
    claude: { state: "in", who: "dev@client.example" },
    codex: { state: "out", who: null },
    gh: { state: "in", who: "acme-dev" },
    git: { state: "in", who: null },
  },
  pessoal: {
    claude: { state: "in", who: "dev@personal.example" },
    codex: { state: "in", who: null },
    gh: { state: "in", who: "dev-personal" },
    git: { state: "in", who: null },
  },
};

function activeWorkspace(): Workspace {
  const ws = state.layout.workspaces.find((w) => w.id === state.layout.active_workspace);
  return ws ?? state.layout.workspaces[0];
}

function workspaceOf(session: unknown): Workspace {
  return (
    state.layout.workspaces.find((w) =>
      w.tabs.some((t) => JSON.stringify(t.root).includes(String(session))),
    ) ?? activeWorkspace()
  );
}

export function layoutChanged(): void {
  void emit("layout://changed", structuredClone(state.layout) satisfies LayoutState);
}

function setSideView(session: unknown, prefix: string): null {
  const ws = workspaceOf(session);
  state.layout.active_workspace = ws.id;
  ws.side_view = `${prefix}${String(session)}`;
  layoutChanged();
  return null;
}

const REPO_API = SESSIONS.find((x) => x.id === ID.api)?.repo_root ?? "~/tyba-service/api";

const b64 = (text: string) => btoa(String.fromCharCode(...new TextEncoder().encode(text)));

/**
 * O PTY "manda" a tela do agente logo depois que o terminal se liga. A grade
 * devolvida é a de fábrica do xterm: a prévia não tem core para ditar outra.
 */
function attach(id: unknown): { cols: number; rows: number } {
  const text = SCREENS[String(id)];
  if (text) setTimeout(() => void emit(`pty://output/${String(id)}`, { data: b64(text) }), 50);
  const running = RUNNING[String(id)];
  if (running) {
    setTimeout(
      () =>
        void emit(`session://command/${String(id)}`, {
          command: running.command,
          running: true,
          agent_match: true,
          continuation: false,
          started_at_ms: running.startedAtMs,
        }),
      300,
    );
  }
  return { cols: 80, rows: 24 };
}

// O shell do Terminal do Orbit (quadro Orbit) também é shell.
const isShell = (id: unknown) =>
  id === "orbit-term" || SESSIONS.some((s) => s.id === id && s.kind.type === "shell");

const themeState = () => ({
  mode: state.mode ?? state.theme,
  dark: THEMES[0],
  light: THEMES[1],
});

// O quadro mostra o Docker no header (o dono liga o ícone nas Configurações).
/** Pedidos de aprovação pendentes: a tela semeia. */
export const APPROVALS: unknown[] = [];
export const PREFS: Record<string, string> = { "pref.code.show_containers": "on" };

/** Quadro Permissões do Mac 2.2, P1: o estado lido do sistema. O cenário da M4 troca
 *  o disco para concedido antes da segunda leitura. */
export const PERMISSIONS = {
  items: [
    { id: "full_disk_access", state: "denied" },
    { id: "notifications", state: "granted" },
    { id: "app_data", state: "unknown" },
    { id: "screen_capture", state: "granted" },
    { id: "microphone", state: "not_asked" },
    { id: "local_network", state: "unknown" },
    { id: "developer_tools", state: "unknown" },
  ],
  local_signature: true,
  onepassword: true,
  stale_panes: [] as string[],
};
/** Quadro "Configurações › CLI · 2.2": S1 de partida; os cenários S2 e S3 trocam. */
export const CLI_INSTALL: CliInstallReport = {
  command: { kind: "not_installed" },
  on_path: false,
  path_hint: { shell: "zsh", line: 'export PATH="$HOME/.local/bin:$PATH"', rc_file: "~/.zshrc" },
  skill: "not_installed",
};
const LSP_READY = { state: "ready", server: "typescript", diagnostics: 0, truncated: false };

const REMOTE_DAEMON_STATES: Record<string, RemoteHostDaemon> = {};

const DRAFTS = new Map<string, unknown>();

/** Rascunho de partida de um nó (os cenários C2–C6 do compositor). */
export function seedDraft(nodeId: string, draft: unknown): void {
  DRAFTS.set(nodeId, draft);
}

// Moldes (B4): a biblioteca em memória e, por cenário, a recusa do core.
const TEMPLATES: Template[] = ORBIT_TEMPLATES.map((t) => structuredClone(t));
const moldsPreview = {
  saveError: null as string | null,
  applyError: null as string | null,
  // O grafo que o core tem no banco: um grafo novo só entra no primeiro salvar.
  saved: true,
};

/**
 * O cenário dos moldes: biblioteca vazia (V), a recusa do core (M4) ou o
 * grafo novo, ainda fora do banco (o aplicar precisa salvar antes).
 */
export function seedMolds(opts: {
  empty?: boolean;
  saveError?: string;
  applyError?: string;
  unsaved?: boolean;
}): void {
  if (opts.empty) TEMPLATES.splice(0, TEMPLATES.length);
  moldsPreview.saveError = opts.saveError ?? null;
  moldsPreview.applyError = opts.applyError ?? null;
  moldsPreview.saved = !opts.unsaved;
}

/** O aplicar do core, resumido: ids novos, posição em `at`, variáveis que faltam. */
function applyMoldPreview(templateId: string, at: { x: number; y: number }) {
  const tpl = TEMPLATES.find((t) => t.id === templateId);
  if (!tpl) return Promise.reject("molde não encontrado");
  if (moldsPreview.applyError) return Promise.reject(moldsPreview.applyError);
  if (!moldsPreview.saved) return Promise.reject("grafo não encontrado");
  const graph = structuredClone(ORBIT_GRAPH);
  const ids = new Map(tpl.nodes.map((n, i) => [n.id, `${tpl.id}-${i}`]));
  for (const n of tpl.nodes) {
    graph.nodes.push({
      ...structuredClone(n),
      id: ids.get(n.id)!,
      position: { x: n.position.x + at.x, y: n.position.y + at.y },
    });
  }
  for (const e of tpl.edges) {
    graph.edges.push({ ...e, id: `${tpl.id}-${e.id}`, from: ids.get(e.from)!, to: ids.get(e.to)! });
  }
  const variables = { created: [] as string[], secretEmpty: [] as string[], existing: [] as string[] };
  for (const [name, value] of Object.entries(tpl.variables)) {
    if (name in graph.variables) {
      variables.existing.push(name);
    } else if (tpl.secrets.includes(name)) {
      graph.variables[name] = "";
      graph.secrets = [...(graph.secrets ?? []), name];
      variables.secretEmpty.push(name);
    } else {
      graph.variables[name] = value;
      variables.created.push(name);
    }
  }
  return { graph, nodeIds: [...ids.values()], variables };
}

// Grupos (B3): o grafo do quadro GruposOrbit, o run dele e as respostas do core.
const groupsPreview = {
  graph: null as Graph | null,
  run: null as Run | null,
};

/** O cenário dos grupos: o grafo (soltos no G1, agrupado no resto) e o run. */
export function seedGroups(opts: { loose?: boolean | "agents"; run?: "all" | "g3" | "g5" | "g6" | null }): void {
  const graph = structuredClone(opts.loose ? ORBIT_GROUP_LOOSE : ORBIT_GROUP_GRAPH);
  // Só os quatro revisores: o ⌘A seleciona eles e nada mais (G1).
  if (opts.loose === "agents") {
    graph.nodes = graph.nodes.filter((n) => /^g-[abcd]$/.test(n.id));
    graph.edges = [];
  }
  groupsPreview.graph = graph;
  const runs = {
    all: ORBIT_GROUP_RUN,
    g3: ORBIT_GROUP_RUN_G3,
    g5: ORBIT_GROUP_RUN_G5,
    g6: ORBIT_GROUP_RUN_G6,
  };
  groupsPreview.run = opts.run ? structuredClone(runs[opts.run]) : null;
}

// Design Mode (B7): o nó Navegador do quadro DesignModeOrbit e as respostas do core.
const designPreview = {
  native: true,
  page: "ok" as "ok" | "empty",
  target: "d-front" as string | null,
  tooBig: false,
};
const CLIPS = new Map<string, ClipInfo>();

/** O cenário do Design Mode: o grafo da loja e o que o core responde. */
export function seedDesign(opts: {
  native?: boolean;
  page?: "ok" | "empty";
  target?: string | null;
  tooBig?: boolean;
  waiting?: boolean;
}): void {
  groupsPreview.graph = structuredClone(DESIGN_GRAPH);
  groupsPreview.run = structuredClone(opts.waiting ? DESIGN_RUN_WAITING : DESIGN_RUN);
  designPreview.native = opts.native ?? true;
  designPreview.page = opts.page ?? "ok";
  designPreview.target = opts.target === undefined ? "d-front" : opts.target;
  designPreview.tooBig = opts.tooBig ?? false;
}

/** O recorte pronto, como o core o devolve (notas redigidas, "n nota"). */
function cutPreview(marks: Mark[]): ClipInfo {
  const id = `clip-${CLIPS.size + 1}`;
  const info: ClipInfo = {
    id,
    url: DESIGN_URL,
    width: DESIGN_PAGE.w * 2,
    height: DESIGN_PAGE.h * 2,
    marks: marks.length,
    cropped: false,
    sensitive: false,
    notes: marks.map((m) => `${m.n} ${m.note}`.trim()),
    pngB64: paintPage(marks),
  };
  CLIPS.set(id, info);
  return info;
}

type GroupOpPreview = {
  op: string;
  nodeIds?: string[];
  groupId?: string;
  nodeId?: string;
  name?: string;
  members?: string[];
};

/** O `group::apply` do core, resumido (sem validar: o cenário só faz o certo). */
function groupEditPreview(op: GroupOpPreview): Graph {
  const graph = structuredClone(groupsPreview.graph ?? ORBIT_GRAPH);
  const groups = (graph.groups ??= []);
  const g = groups.find((x) => x.id === op.groupId);
  // Como o core: membro que não está no grafo salvo é recusado.
  const missing = [...(op.nodeIds ?? []), ...(op.nodeId ? [op.nodeId] : [])].find(
    (id) => !graph.nodes.some((n) => n.id === id),
  );
  if (missing) throw new Error(`nó ${missing} não existe no grafo`);
  if (op.op === "create") {
    groups.push({ id: `grp-${groups.length + 1}`, name: op.name || "Grupo", members: op.nodeIds ?? [] });
  } else if (op.op === "rename" && g) {
    g.name = String(op.name);
  } else if (op.op === "addMember" && g && op.nodeId) {
    g.members.push(op.nodeId);
  } else if (op.op === "removeMember" && g) {
    g.members = g.members.filter((m) => m !== op.nodeId);
  } else if (op.op === "reorder" && g && op.members) {
    g.members = op.members;
  } else if (op.op === "ungroup" && g) {
    graph.edges = graph.edges.flatMap((e) =>
      e.from === g.id || e.to === g.id
        ? g.members.map((m) => ({
            ...e,
            id: `${e.id}~${m}`,
            from: e.from === g.id ? m : e.from,
            to: e.to === g.id ? m : e.to,
          }))
        : [e],
    );
    graph.groups = groups.filter((x) => x.id !== g.id);
  }
  graph.groups = graph.groups.filter((x) => x.members.length > 0);
  groupsPreview.graph = graph;
  return graph;
}

const handlers: Record<string, Handler> = {
  boot_snapshot: () => ({
    ready: true,
    bootFailure: null,
    prefs: PREFS,
    sessions: SESSIONS,
    layout: structuredClone(state.layout),
  }),
  boot_poll: () => ({ ready: true, bootFailure: null }),
  layout_state: () => ({ ready: true, value: structuredClone(state.layout) }),
  // O core lista também as sessões dos nós do Orbit (fora de qualquer aba).
  list_sessions: () => ({ ready: true, value: [...SESSIONS, ...ORBIT_SESSIONS] }),
  get_pref: ({ key }) =>
    key === "pref.ui_font" && state.font ? state.font : (PREFS[String(key)] ?? null),
  set_pref: () => null,
  get_theme_state: themeState,
  list_themes: () => THEMES,
  set_theme_mode: ({ mode }) => {
    state.mode = mode === "system" ? "system" : null;
    if (mode !== "system") state.theme = mode === "light" ? "light" : "dark";
    void emit("theme://changed", themeState());
    return null;
  },
  app_version: () => "2.0.0-preview",
  // Páginas das Configurações (quadro SettingsSpecimen).
  list_snippets: () => [
    { id: "s-deploy", name: "deploy", command: "./scripts/deploy.sh", description: null, tags: [], source: "local" },
    { id: "s-testes", name: "testes", command: "bun run test --watch", description: null, tags: [], source: "local" },
  ],
  list_launch_configs: () => [],
  command_history_total: () => 0,
  scan_shell_history_sources: () => [],
  // Quadro SettingsSpecimen: "Permitidos." e "Dois aprovados."
  notification_permission: () => "granted",
  permissions_status: () => structuredClone(PERMISSIONS),
  cli_install_status: () => structuredClone(CLI_INSTALL),
  cli_install_command: () => {
    CLI_INSTALL.command = { kind: "installed" };
    return null;
  },
  cli_uninstall_command: () => {
    CLI_INSTALL.command = { kind: "not_installed" };
    return null;
  },
  cli_install_skill: () => {
    CLI_INSTALL.skill = "installed";
    return null;
  },
  permissions_open: () => null,
  permissions_request: () => "granted",
  list_approved_configs: () => [
    { repo_root: "~/tyba-service/api", decided_at: "2026-11-02T14:00:00Z", current: true },
    { repo_root: "~/tyba-service/site", decided_at: "2026-10-20T09:30:00Z", current: true },
  ],
  claude_plugin_status: () => ({ available: true, installed: true, blocked: null }),
  ssh_typed_prefs: () => ({ detect: true, mode: "ask", denied: [] }),
  app_build_info: () => ({
    version: "2.0.0",
    commit: "a1b2c3d",
    commit_date: "2026-11-01",
    os: "macos",
    arch: "aarch64",
    webview: "WebKit",
  }),
  update_check: () => null,
  config_warnings: () => [],
  list_hosts: () => HOSTS,
  // T4g: ninguém do tailnet aqui (sem a lista, o app caía no boot).
  tailnet_here: () => (state.tailnet ? TAILNET_HERE : []),
  tailnet_status: () => (state.tailnet ? TAILNET_STATUS : null),
  tailnet_devices: () => (state.tailnet ? TAILNET_DEVICES : []),
  tailnet_label: () => (state.tailnet ? "studio-mac" : null),
  list_account_profiles: () => state.profiles,
  set_session_profile: ({ force }) =>
    state.profileRunning && !force
      ? { outcome: "needs_confirm", running: state.profileRunning }
      : { outcome: "unchanged" },
  account_profile_status: ({ id }) => PROFILE_STATUS[String(id)],
  account_profile_public_key: () => "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE Client (TYBA)",
  // ⌘T: a pasta padrão do preview pega o Client; a pessoal (`~`), nenhum.
  resolve_account_profiles: ({ paths }) =>
    (paths as string[]).map((p) => (p === "~" ? null : { id: "acme", name: "Client", color: "blue" })),
  // O ⌘T (NewSessionPrompt) só mostra os shells com mais de um.
  list_shells: () => [],
  // Listas que o Inbox e o boot leem: vazias no preview (null derrubava o Inbox).
  orbit_interrupted: () => [],
  other_instance_sessions: () => [],
  remote_elsewhere_sessions: () => REMOTE_ELSEWHERE,
  // Quadro RemotoR1: a última conferência guardada; as ações devolvem o mesmo.
  remote_daemon_states: () => REMOTE_DAEMON_STATES,
  remote_daemon_check: ({ hostId }) => REMOTE_DAEMON_STATES[String(hostId)],
  // R2: a lista viva do daemon é a mesma da última conferência.
  remote_daemon_hello_list: ({ hostId }) => {
    const d = REMOTE_DAEMON_STATES[String(hostId)]?.checked?.daemon;
    return d?.state === "installed"
      ? { state: "listed", v: 7, app: "2.0.1", socket: "", via: "forward", sessions: d.sessions ?? [] }
      : { state: "not_ready", located: { state: "missing", target: "linux_x86_64" } };
  },
  list_host_groups: () => HOST_GROUPS,
  list_recent_folders: () => state.recentFolders,
  list_approvals: () => APPROVALS,
  notifications_list: () => NOTIFICATIONS,
  // O pedido do codex aparece pelo status da sessão; o toast de "pedindo
  // algo" não está em nenhum quadro.
  agent_asks: () => [],
  agents_drawer_list: () => state.drawers,
  repo_snapshots: () => [
    {
      ahead: 2,
      behind: 0,
      upstream: `origin/${state.branch}`,
      root: REPO_API,
      branch: state.branch,
      status: { dirty: true, changed: 4, insertions: 42, deletions: 7 },
    },
    // core e site limpos na main (o "⎇ main" do site no quadro Sidebar).
    ...[ID.core, ID.site].map((id) => ({
      ahead: 0,
      behind: 0,
      upstream: "origin/main",
      root: SESSIONS.find((x) => x.id === id)?.repo_root ?? "",
      branch: "main",
      status: { dirty: false, changed: 0, insertions: 0, deletions: 0 },
    })),
    ...state.snapshots,
  ],
  // O `bun run dev` do Shell dividido escuta na 3000.
  services_session_ports: () => ({ [ID.server]: [3000] }),
  "plugin:path|resolve_directory": () => HOME,
  attach_session: ({ id }) => attach(id),
  resize_session: () => null,
  agent_pause: () => null,
  agent_stop_turn: () => null,
  session_mark_seen: () => null,
  session_blocks: ({ id }) => BLOCKS[String(id)] ?? [],
  session_command: () => null,
  session_prompt_mode: ({ id }) => isShell(id) && !state.booting.includes(String(id)),
  session_hook_expected: ({ id }) => isShell(id),
  session_shell_boot: ({ id }) =>
    isShell(id) && !state.booting.includes(String(id)) ? { shell: "zsh", rc: "~/.zshrc", started_at_ms: Date.now() - 600_000 } : null,
  session_cwd: ({ id }) => {
    const s = SESSIONS.find((x) => x.id === id);
    return s?.repo_root ? { cwd: s.repo_root, canonical: s.repo_root } : null;
  },
  session_git_status: ({ id }) => {
    const s = SESSIONS.find((x) => x.id === id);
    if (!s?.repo_root) return null;
    const branch = id === ID.claudeApi || id === ID.tyba ? BRANCH : "main";
    return { root: s.repo_root, branch, dirty: id !== ID.site };
  },
  subagent_transcript: ({ agentId }) => {
    const entries = SUBAGENT_TRANSCRIPTS[String(agentId)] ?? [];
    return { entries, cursor: entries.length, complete: true };
  },
  subagent_context: () => ({ model: "opus 5.5", cwd: "~/tyba-service", folder: "tyba-service", is_worktree: false, branch: "fix/discount-order", changed_files: null }),
  focus_subagent: ({ sessionId, agentId }) => {
    SUBAGENT_FOCUS[String(sessionId)] = String(agentId);
    const snapshot = { focused: String(agentId), following: false, subagents: SUBAGENTS[String(sessionId)] ?? [] };
    // Como o core: o foco novo chega pelo evento, não pela resposta.
    void emit("subagents://changed", { session_id: String(sessionId), ...snapshot });
    return snapshot;
  },
  list_subagents: ({ sessionId }) => ({
    focused: SUBAGENT_FOCUS[String(sessionId)] ?? null,
    following: false,
    subagents: SUBAGENTS[String(sessionId)] ?? [],
  }),
  handoff_targets: () => HANDOFF_TARGETS,
  session_handoff_preview: ({ note }) => {
    const body = [
      "Handoff de Claude · api",
      "Você continua o trabalho de outro agente nesta mesma pasta.",
      "",
      "Pedido:",
      "roda os três subagentes e me diz se deu erro",
      "",
      "O que o Claude disse por último:",
      "> Os três subagentes terminaram sem erro.",
      "> for de 1 a 10: imprimiu os números de 1 a 10.",
      "> ls -la: listou 12 entradas na pasta.",
    ].join("\n");
    return { text: body, body, note: String(note ?? ""), redacted: 0, folder: "api", target_label: "Codex" };
  },

  // Git: forja de mentira, só leitura.
  forge_status: () => ({ kind: "github", cli: "gh", installed: true, authenticated: true, web_create_url: null }),
  forge_pr_for_session: () => null,
  forge_pr_page: () => PR_PAGE,
  forge_pr_detail: () => PR_DETAIL,
  forge_workflow_runs: () => WORKFLOW_RUNS,
  forge_workflow_jobs: () => WORKFLOW_JOBS,
  forge_run_log: () => RUN_LOG,

  // Arquivos
  files_panel_info: ({ id }) => ({
    root: SESSIONS.find((x) => x.id === id)?.repo_root ?? REPO_API,
    kind: "repo",
    decorated: true,
    remote: false,
    host: null,
    drifted_to: null,
  }),
  files_list_dir: ({ path }) => listDir(String(path ?? "")),
  files_watch_dir: () => null,
  files_unwatch_dir: () => null,
  files_decorations: () => DECORATIONS,
  files_gutter: ({ path }) => (String(path).endsWith("TurnPanel.tsx") ? TURN_PANEL_GUTTER : []),
  files_edit_begin: ({ path }) => ({
    text: String(path).endsWith(".tsx") ? TURN_PANEL_SRC : String(path).endsWith(".md") ? MARKDOWN_SRC : "",
    hash: "preview",
  }),
  lsp_status: () => LSP_READY,
  lsp_open: () => LSP_READY,
  lsp_symbol_path: ({ line }) => (Number(line) >= 39 ? ["TurnPanel"] : []),
  lsp_code_actions: () => [],
  lsp_open_doc: () => null,
  lsp_close_doc: () => null,
  lsp_did_change: () => null,
  lsp_change: () => null,
  files_read: ({ path }) => {
    const text = String(path).endsWith(".md") ? MARKDOWN_SRC : TURN_PANEL_SRC;
    return { kind: "text", text, offset: 0, next_offset: text.length, total: text.length, truncated: false };
  },

  // Docker
  docker_available: () => true,
  docker_list_containers: () => CONTAINERS,
  docker_compose_runs: () => ({}),
  docker_logs_start: () => ({ lines: CONTAINER_LOG, following: false }),
  docker_logs_stop: () => null,
  docker_panel_usage: () => PANEL_USAGE,
  docker_container_detail: ({ containerId }) => {
    const c = CONTAINERS.find((x) => x.id === containerId) ?? CONTAINERS[0];
    return { id: c.id, name: c.name, image: c.image, state: c.state, started_at: null, workdir: null, mounts: [], ports: [] };
  },
  docker_list_images: () => [],
  docker_list_volumes: () => [],
  docker_screen_select: ({ workspace, container }) => {
    const ws = state.layout.workspaces.find((w) => w.id === workspace) ?? activeWorkspace();
    ws.screens.docker.container = (container as string | null) ?? null;
    layoutChanged();
    return null;
  },

  // Configurações e Orbit
  user_config_path: () => "~/.tyba/config.toml",
  list_editors: () => [],
  detach_session: () => null,
  orbit_list_graphs: () => [groupsPreview.graph ?? ORBIT_GRAPH],
  orbit_get_graph: () => groupsPreview.graph ?? ORBIT_GRAPH,
  orbit_runs_list: () =>
    groupsPreview.graph ? (groupsPreview.run ? [groupsPreview.run] : []) : [ORBIT_RUN],
  orbit_run_get: ({ runId }) =>
    groupsPreview.run?.id === runId ? groupsPreview.run : runId === ORBIT_RUN.id ? ORBIT_RUN : null,
  orbit_group_edit: ({ op }) => groupEditPreview(op as GroupOpPreview),
  // G6: o d sobe de novo; o b segue esperando você (não falhou), nada recusado.
  orbit_run_rerun_group: () => {
    const d = groupsPreview.run?.nodes["g-d"];
    if (d) Object.assign(d, { status: "running", exitCode: null, finishedAt: null });
    return { rerun: ["g-d"], refused: [], stopped: [] };
  },
  // G5: o b espera você e o d não roda; os dois ficam com o texto no rascunho.
  orbit_compose_send_group: ({ draft }) => {
    DRAFTS.set("g-b", draft);
    DRAFTS.set("g-d", draft);
    return {
      sent: ["g-a", "g-c"],
      left: [
        { nodeId: "g-b", title: "revisor-b", reason: "esperando você no terminal", kept: true },
        { nodeId: "g-d", title: "revisor-d", reason: "não está rodando", kept: true },
      ],
      total: 4,
      message: "enviado para 2 de 4",
      drafts: [...DRAFTS.keys()],
    };
  },
  orbit_node_log: () => [],
  orbit_var_env_problems: () => [],
  orbit_save_graph: ({ graph }) => {
    moldsPreview.saved = true;
    if (groupsPreview.graph) groupsPreview.graph = structuredClone(graph as Graph);
    return null;
  },
  orbit_list_roles: () => [{ name: "Revisor", instructions: "Revise o que mudou antes de abrir PR." }],
  orbit_list_integrations: () => [],
  orbit_service_logs_retain: () => null,
  orbit_browser_retain: () => null,
  orbit_browser_native: () => designPreview.native,
  orbit_browser_state: () =>
    groupsPreview.graph?.id === DESIGN_GRAPH.id
      ? {
          url: designPreview.page === "empty" ? "" : DESIGN_URL,
          title: designPreview.page === "empty" ? "" : "pomar · Pagamento",
          loading: false,
          focus: "none",
          live: true,
          previewAt: null,
          refused: null,
          ephemeral: false,
          agent: null,
          consoleErrors: null,
        }
      : null,
  orbit_design_freeze: () => ({
    id: "print-1",
    url: DESIGN_URL,
    pngB64: paintPage(),
    width: DESIGN_PAGE.w * 2,
    height: DESIGN_PAGE.h * 2,
    cssWidth: DESIGN_PAGE.w,
    cssHeight: DESIGN_PAGE.h,
    sensitive: false,
    at: frozenAt(),
  }),
  orbit_design_element_at: ({ x, y }) => designElementAt(Number(x), Number(y)),
  orbit_design_discard: () => null,
  orbit_design_cut: ({ marks, onlyMarks }) =>
    designPreview.tooBig
      ? { status: "tooBig", bytes: 9_400_000, onlyMarks: Boolean(onlyMarks) }
      : { status: "ready", clip: cutPreview(marks as Mark[]) },
  orbit_design_target: () => designPreview.target,
  orbit_clip_info: ({ clipId }) => CLIPS.get(String(clipId)) ?? Promise.reject("o recorte não existe mais"),
  orbit_clip_drop: ({ nodeId, clipId }) => {
    const d = DRAFTS.get(String(nodeId)) as { text: string; clip?: string | null } | undefined;
    if (d && d.clip === clipId) {
      if (d.text.trim()) DRAFTS.set(String(nodeId), { ...d, clip: null });
      else DRAFTS.delete(String(nodeId));
    }
    CLIPS.delete(String(clipId));
    return [...DRAFTS.keys()];
  },
  orbit_compose_sensitive: () => false,
  // Compositor (B2): rascunho em memória, como no core.
  orbit_drafts: () => [...DRAFTS.keys()],
  orbit_draft_get: ({ nodeId }) => DRAFTS.get(String(nodeId)) ?? { text: "", mentions: [], caret: 0 },
  orbit_draft_set: ({ nodeId, draft }) => {
    const d = draft as { text: string; clip?: string | null };
    if (d.text.trim() || d.clip) DRAFTS.set(String(nodeId), draft);
    else DRAFTS.delete(String(nodeId));
    return [...DRAFTS.keys()];
  },
  orbit_compose_send: ({ nodeId }) => {
    DRAFTS.delete(String(nodeId));
    return [...DRAFTS.keys()];
  },
  // A linha "chega ao…": arquivo e nota no disco como caminho, nó como turno.
  orbit_compose_goes: ({ draft }) => {
    const d = draft as { mentions: { kind: string; label: string; path?: string }[]; clip?: string | null };
    const clip = d.clip ? CLIPS.get(d.clip) : undefined;
    const goes = {
      paths: [] as string[],
      turns: [] as string[],
      screens: [] as string[],
      texts: [] as string[],
      clip: clip
        ? { path: `.tyba/recortes/${clip.id}.png`, marks: clip.marks, readsImage: true, blocked: null }
        : null,
    };
    for (const m of d.mentions) {
      if (m.kind === "file") goes.paths.push(String(m.path));
      else if (m.kind === "note") goes.paths.push(m.path ?? `.tyba/notas/${m.label}`);
      else goes.turns.push(m.label);
    }
    return goes;
  },
  orbit_compose_files: ({ query }) => {
    const q = String(query).toLowerCase();
    return {
      orphans: [".tyba/notas/decisoes-plataforma.md"],
      files: ["docs/plano-antigo.md", "api/src/planner.ts", "api/routes/health.ts"].filter((f) =>
        f.toLowerCase().includes(q),
      ),
    };
  },
  orbit_note_states: () => [{ nodeId: "n-plan", hash: "h", status: "disk", path: ".tyba/notas/plano.md" }],
  orbit_list_templates: () => TEMPLATES,
  orbit_save_template: ({ nodeIds, name }) => {
    const trimmed = String(name).trim();
    if (moldsPreview.saveError) return Promise.reject(moldsPreview.saveError);
    if (TEMPLATES.some((t) => t.name.toLowerCase() === trimmed.toLowerCase())) {
      return Promise.reject(`já existe um molde chamado "${trimmed}"`);
    }
    const ids = new Set(nodeIds as string[]);
    const nodes = ORBIT_GRAPH.nodes.filter((n) => ids.has(n.id));
    const x = Math.min(...nodes.map((n) => n.position.x));
    const y = Math.min(...nodes.map((n) => n.position.y));
    const tpl: Template = {
      id: `tpl-${TEMPLATES.length + 1}`,
      name: trimmed,
      nodes: nodes.map((n) => ({ ...n, position: { x: n.position.x - x, y: n.position.y - y } })),
      edges: ORBIT_GRAPH.edges.filter((e) => ids.has(e.from) && ids.has(e.to)),
      variables: {},
      secrets: [],
    };
    TEMPLATES.push(tpl);
    return tpl;
  },
  orbit_rename_template: ({ id, name }) => {
    const tpl = TEMPLATES.find((t) => t.id === id);
    if (tpl) tpl.name = String(name).trim();
    return null;
  },
  orbit_delete_template: ({ id }) => {
    const i = TEMPLATES.findIndex((t) => t.id === id);
    if (i >= 0) TEMPLATES.splice(i, 1);
    return null;
  },
  orbit_apply_template: ({ templateId, at }) =>
    applyMoldPreview(String(templateId), at as { x: number; y: number }),
  session_bracketed_paste: () => true,
  prompt_mentions_sensitive: ({ text }) => /sk-[a-z0-9-]{8,}/i.test(String(text)),
  detected_agent: () => null,
  prompt_queue_list: ({ id }) => ({ session_id: String(id), prompts: [], paused: null }),
  set_app_menu: () => null,
  previous_version_sessions: () => [],
  end_previous_session: () => null,
  reopen_shell_tab: () => null,
  splash_done: () => null,

  // Intenções que mudam o que a tela mostra: o core falso aplica e avisa.
  open_git_panel: ({ id, sessionId }) => setSideView(id ?? sessionId, "git:"),
  open_files_panel: ({ id, sessionId }) => setSideView(id ?? sessionId, "files:"),
  open_docker_panel: ({ id, sessionId }) => setSideView(id ?? sessionId, "docker:"),
  open_view_tab: ({ view }) => {
    const ws = activeWorkspace();
    const id = `tab-view-${String(view)}`;
    if (!ws.tabs.some((t) => t.id === id)) {
      ws.tabs.push({ id, title: null, view: String(view), active_pane: null, root: null, created_at: new Date().toISOString() });
    }
    ws.active_tab = id;
    layoutChanged();
    return null;
  },
  close_side_view: () => {
    activeWorkspace().side_view = null;
    layoutChanged();
    return null;
  },
};

/** Estado de partida do cenário: qual workspace e qual aba estão à frente. */
/** Abas de host com outro TYBA nelas (decisão 3 do R2), por cenário. */
const REMOTE_ELSEWHERE: string[] = [];

export function setup(opts: {
  workspace?: string;
  tab?: string;
  drawer?: DrawerState;
  /** `side_view` do workspace ativo (ex.: `agents:<sessão>`). */
  side?: string;
  files?: Workspace["screens"]["files"];
  branch?: string;
  booting?: string[];
  /** Campos a mais em sessões só deste cenário (as outras telas não mudam). */
  sessions?: Record<string, Partial<Session>>;
  snapshots?: RepoSnapshot[];
  /** Hosts e grupos SSH só deste cenário, no lugar dos de sempre. */
  hosts?: { hosts: Host[]; groups: HostGroup[] };
  /** O daemon remoto de cada Host (quadro RemotoR1). */
  remoteDaemons?: Record<string, RemoteHostDaemon>;
  remoteElsewhere?: string[];
  /** Linhas do Inbox só deste cenário, antes das de sempre. */
  notifications?: typeof NOTIFICATIONS;
  /** Perfis do quadro Perfis (Client e Personal). */
  profiles?: boolean;
  /** O processo que roda no pane ao trocar de perfil (prancha 7). */
  profileRunning?: string;
  /** Quadro ParearAparelho22 (Q4): o nó de pé e três aparelhos pareados. */
  tailnet?: boolean;
  /** Tela inicial: nenhuma sessão, com ou sem um workspace vazio, e as
   *  pastas recentes. */
  start?: { emptyWorkspace?: boolean; folders: RecentFolder[] };
}): void {
  if (opts.start) {
    const [first] = state.layout.workspaces;
    SESSIONS.splice(0, SESSIONS.length);
    state.layout.workspaces = opts.start.emptyWorkspace ? [{ ...first, tabs: [], active_tab: null }] : [];
    state.layout.active_workspace = opts.start.emptyWorkspace ? first.id : null;
    state.recentFolders = opts.start.folders;
  }
  if (opts.tailnet) state.tailnet = true;
  if (opts.profiles) state.profiles = PREVIEW_PROFILES;
  if (opts.profileRunning) state.profileRunning = opts.profileRunning;
  if (opts.remoteElsewhere) REMOTE_ELSEWHERE.push(...opts.remoteElsewhere);
  if (opts.notifications) NOTIFICATIONS.unshift(...opts.notifications);
  if (opts.remoteDaemons) Object.assign(REMOTE_DAEMON_STATES, opts.remoteDaemons);
  if (opts.hosts) {
    HOSTS.splice(0, HOSTS.length, ...opts.hosts.hosts);
    HOST_GROUPS.splice(0, HOST_GROUPS.length, ...opts.hosts.groups);
  }
  if (opts.booting) state.booting = opts.booting;
  if (opts.branch) state.branch = opts.branch;
  if (opts.snapshots) state.snapshots = opts.snapshots;
  for (const [id, patch] of Object.entries(opts.sessions ?? {})) {
    const target = SESSIONS.find((x) => x.id === id);
    if (target) Object.assign(target, patch);
  }
  if (opts.workspace) state.layout.active_workspace = opts.workspace;
  if (opts.tab) activeWorkspace().active_tab = opts.tab;
  if (opts.files) activeWorkspace().screens.files = opts.files;
  if (opts.drawer) state.drawers = [opts.drawer];
  if (opts.side) activeWorkspace().side_view = opts.side;
}

export function handle(cmd: string, args: Args = {}): unknown {
  if (cmd.startsWith("plugin:window|") || cmd.startsWith("plugin:webview|")) return null;
  const handler = handlers[cmd];
  if (!handler) {
    console.warn(`[preview] comando sem fixture: ${cmd}`);
    return null;
  }
  return handler(args);
}
