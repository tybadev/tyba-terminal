// Cada `?screen=` abre a tela do jeito que o dono abriria: pela intenção do
// próprio app (menu, ação de store, clique), nunca montando componente à parte.

import { emit } from "@tauri-apps/api/event";
import { EditorView } from "@codemirror/view";

import { openGitScreen } from "../lib/gitScreen";
import { requestHandoff } from "../lib/handoff";
import { dockerScreenSelect, openDockerPanel, openFilesPanel } from "../lib/ipc";
import type { NotificationEntry, RecentFolder, RemoteAgent, RemoteDaemon, Session } from "../lib/ipc";
import { CLI_INSTALL, PERMISSIONS, PREFS, seedDesign, seedDraft, seedGroups, seedMolds, type setup } from "./core";
import { DESIGN_MARKS, DESIGN_PAGE } from "./fixtures-design";
import { ID, REPO, SESSIONS, TURN_HANDOFF } from "./fixtures";
import { GIT_SESSION, REMOTE_DAEMONS, REMOTE_HOSTS, SSH_HOST_GROUPS, SSH_HOSTS } from "./fixtures-screens";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function waitFor<T>(find: () => T | null | undefined, ms = 4000): Promise<T> {
  for (let t = 0; t < ms; t += 50) {
    const found = find();
    if (found) return found;
    await sleep(50);
  }
  throw new Error("[preview] não achei o alvo do cenário");
}

const byText = (selector: string, text: RegExp) =>
  [...document.querySelectorAll<HTMLElement>(selector)].find((el) =>
    text.test(el.textContent ?? ""),
  );

const menu = (action: string) => emit("tyba:menu", action);

/** O Orbit aberto, o Revisor selecionado e o ⌘⇧G (compositor, B2). */
async function openComposer() {
  await menu("toggleOrbit");
  const node = await waitFor(() =>
    document.querySelector<HTMLElement>('.react-flow__node[data-id="n-rev"]'),
  );
  node.click();
  await sleep(200);
  await menu("richInput");
}

/** PerfilNaSessao 2 e 3: o ⌘T com o seletor de perfil aberto e a escolha. */
async function newSessionPick(item: RegExp) {
  PREFS["pref.default_session_dir"] = "~/acme/billing-api";
  PREFS["pref.last_session_dir"] = "~/personal/blog";
  await menu("newSession");
  const picker = await waitFor(() =>
    document.querySelector<HTMLElement>('[role="dialog"] button[aria-label="Perfil da sessão"]'),
  );
  picker.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }));
  (await waitFor(() => byText('[role="menuitem"]', item))).click();
}

/** PerfilNaSessao 4 e 5: o popover do ponto da aba ativa. */
async function openProfileDot() {
  const dot = await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Perfil da sessão"]'));
  dot.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }));
  await sleep(200);
}

/** Quadro GruposOrbit: o Orbit aberto no grafo dos revisores. */
async function openGroups(): Promise<HTMLElement> {
  await menu("toggleOrbit");
  const card = await waitFor(() =>
    document.querySelector<HTMLElement>(
      '.react-flow__node[data-id="grp-revisao"], .react-flow__node[data-id="g-a"]',
    ),
  );
  await sleep(400);
  return card;
}

/** ⌘A no canvas, como o dono seleciona tudo. */
async function selectAll() {
  // O foco fica no botão que abriu o Orbit, fora da tela do grafo: solta antes.
  (document.activeElement as HTMLElement | null)?.blur();
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "a", metaKey: true, bubbles: true }));
  await sleep(200);
}

/** O card do grupo selecionado (clique na cápsula, como o dono). */
async function selectGroup() {
  const card = await openGroups();
  card.click();
  await sleep(200);
  return card;
}

/** Quadro MoldesOrbit: o Orbit aberto e a gaveta Moldes (a quarta da faixa). */
async function openMolds() {
  await menu("toggleOrbit");
  await waitFor(() => document.querySelector('.react-flow__node[data-id="n-rev"]'));
  await sleep(300);
  (await waitFor(() => byText("button", /^Moldes$/))).click();
  await sleep(200);
}

/** Revisor e Plano selecionados e o clique direito na seleção (M1). */
async function moldContextMenu() {
  await menu("toggleOrbit");
  const rev = await waitFor(() =>
    document.querySelector<HTMLElement>('.react-flow__node[data-id="n-rev"]'),
  );
  await sleep(300);
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "a", metaKey: true, ctrlKey: false, bubbles: true }));
  await sleep(200);
  const rect = rev.getBoundingClientRect();
  rev.dispatchEvent(
    new MouseEvent("contextmenu", { bubbles: true, clientX: rect.left + 120, clientY: rect.top + 60, button: 2 }),
  );
  await sleep(200);
}

/** Do menu ao formulário da gaveta, com o nome escrito. */
async function newMold(submit = false) {
  await moldContextMenu();
  (await waitFor(() => byText('[role="menuitem"]', /^Salvar como molde/))).click();
  const input = await waitFor(() => document.querySelector<HTMLInputElement>("#orbit-mold-name"));
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  set.call(input, "revisão-da-api");
  input.dispatchEvent(new Event("input", { bubbles: true }));
  if (submit) {
    await sleep(100);
    input.form?.requestSubmit();
  }
}

/** Configurações abertas numa página da lista da direita. */
async function settingsPage(label: string) {
  await menu("settings");
  const item = await waitFor(() =>
    [...document.querySelectorAll<HTMLElement>('nav[aria-label="Seções"] button')].find((b) => b.textContent?.trim() === label),
  );
  item.click();
}

const REMOTE_SETUP: Parameters<typeof setup>[0] = {
  branch: "main",
  hosts: { hosts: REMOTE_HOSTS, groups: [] },
  remoteDaemons: REMOTE_DAEMONS,
};
const REMOTE_PANE_SETUP: Parameters<typeof setup>[0] = {
  ...REMOTE_SETUP,
  workspace: "ws-prod-01",
  sessions: { [ID.prod]: { kind: { type: "ssh", host_id: "host-build" }, title: "build-01" } },
};

// RemotoR2: a aba de sessão no daemon de build-01 (a do preview, virada remota).
const daemonTab = (patch: Partial<Session> = {}): Parameters<typeof setup>[0] => ({
  ...REMOTE_SETUP,
  workspace: "ws-prod-01",
  sessions: {
    [ID.prod]: { kind: { type: "remote", host_id: "host-build" }, title: "api", connection: "live", ...patch },
  },
});

// SshAgenteRemoto: build-01 na cor cyan do quadro, e o claude de lá com o
// estado que o hook do servidor mandou.
const AGENT_SETUP: Parameters<typeof setup>[0] = {
  ...REMOTE_SETUP,
  hosts: {
    hosts: REMOTE_HOSTS.map((h) => (h.id === "host-build" ? { ...h, color: "cyan" } : h)),
    groups: [],
  },
};
const remoteAgent = (patch: Partial<RemoteAgent> = {}): RemoteAgent => ({
  status: { state: "running" },
  tool_name: null,
  subagents_working: false,
  note: null,
  unseen: false,
  ...patch,
});
const ASKING: Partial<RemoteAgent> = {
  status: { state: "awaiting_input", hint: null, reason: "native_prompt" },
  tool_name: "Bash",
};
const agentTab = (patch: Partial<Session> = {}): Parameters<typeof setup>[0] => ({
  ...daemonTab({ observed: { agent: "claude", state: "running" }, ...patch }),
  hosts: AGENT_SETUP.hosts,
});
const remoteNote = (
  over: Partial<NotificationEntry> & Pick<NotificationEntry, "id" | "category"> & {
    remote: NonNullable<NotificationEntry["remote"]>;
  },
): NotificationEntry => ({
  kind: "remote_agent",
  at_ms: Date.now() - 60_000,
  session_id: ID.prod,
  session_title: "api",
  agent: "claude",
  approval_id: null,
  pending: false,
  decision: null,
  risk: null,
  command: null,
  detail: null,
  usage: null,
  turn: null,
  read: false,
  ...over,
});
const REMOTE_NOTES: NotificationEntry[] = [
  remoteNote({
    id: 1040,
    category: "request",
    pending: true,
    remote: { host_id: "host-build", event: "permission", tool_name: "Bash" },
  }),
  remoteNote({
    id: 1030,
    category: "request",
    pending: true,
    at_ms: Date.now() - 4 * 60_000,
    session_id: "c51d0e88-0000-4000-8000-000000000004",
    session_title: "deploy-log",
    detail: "Uso a branch feat/retry ou abro uma nova para o backoff?",
    remote: { host_id: "host-build", event: "question", tool_name: null },
  }),
  remoteNote({
    id: 1020,
    category: "request",
    pending: true,
    at_ms: Date.now() - 12 * 60_000,
    session_id: "a20f7b3e-0000-4000-8000-000000000005",
    session_title: "migração",
    remote: { host_id: "host-build", event: "needs_input", tool_name: null },
  }),
  remoteNote({
    id: 1010,
    category: "done",
    at_ms: Date.now() - 30 * 60_000,
    detail: "Retry com espera crescente pronto; 2 testes novos, verdes.",
    remote: { host_id: "host-build", event: "turn_ended", tool_name: null },
  }),
];

/** Configurações › Integrações, rolada até Hosts SSH. */
async function remoteSettings() {
  await settingsPage("Integrações");
  const title = await waitFor(() => byText("h2", /^Hosts SSH$/));
  title.scrollIntoView({ block: "start" });
}

/** O detalhe de build-01 aberto pela seta. */
async function remoteDetail() {
  await remoteSettings();
  const caret = await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Ver detalhe"]'));
  caret.click();
  await sleep(100);
  byText("h2", /^Hosts SSH$/)?.scrollIntoView({ block: "start" });
}

const ACME = { id: "acme", name: "Client", color: "blue" as const };
const PESSOAL = { id: "pessoal", name: "Personal", color: "green" as const };

/** Saída longa, de ponta a ponta, por baixo do cartão do aviso de conta. */
function longOutput() {
  const files = ["orders/order", "orders/refund", "billing/invoice", "billing/discount", "billing/tax", "users/session", "users/profile", "catalog/product", "catalog/price", "shipping/rate", "shipping/label", "webhooks/payment"];
  const lines = ["\u001b[2J\u001b[H\u276f bun test --coverage"];
  files.forEach((f, i) => {
    lines.push(`\u001b[32m\u2713\u001b[0m src/${f}.test.ts > keeps the total stable when the discount is applied after tax and the currency is rounded half up  \u001b[90m[${(i * 7 + 3) % 40}.${i}0ms]\u001b[0m`);
    lines.push(`\u001b[32m\u2713\u001b[0m src/${f}.test.ts > rejects a payload without an idempotency key and answers 422 with the field list in the body  \u001b[90m[${(i * 5 + 1) % 30}.${i}0ms]\u001b[0m`);
  });
  lines.push("", " 24 pass", " 0 fail", " 61 expect() calls", "Ran 24 tests across 12 files. [1.42s]");
  const text = lines.join("\r\n");
  const data = btoa(String.fromCharCode(...new TextEncoder().encode(text)));
  setTimeout(() => void emit(`pty://output/${ID.claudeApi}`, { data }), 600);
}

const HOUR = 3_600_000;
const START_FOLDERS: RecentFolder[] = [
  { path: "~/tyba-service", last_opened_at_ms: Date.now() - 2 * HOUR, kind: { type: "agent", runner: "claude_code" } },
  { path: "~/work/billing-api", last_opened_at_ms: Date.now() - 5 * HOUR, kind: { type: "agent", runner: "codex" } },
  { path: "~/work/clients/storefront/packages/checkout-web", last_opened_at_ms: Date.now() - 26 * HOUR, kind: { type: "shell" } },
  { path: "~/docs-site", last_opened_at_ms: Date.now() - 72 * HOUR, kind: { type: "agent", runner: "claude_code" } },
];
const START_HOSTS = { hosts: SSH_HOSTS, groups: SSH_HOST_GROUPS };

/** Estado inicial do core falso por cenário (antes do app montar). */
export const SCENARIO_SETUP: Record<string, Parameters<typeof setup>[0]> = {
  // Tela inicial sem sessão: com recentes, com um host escolhido no
  // formulário, com workspace sem aba e no primeiro uso.
  start: { start: { folders: START_FOLDERS }, hosts: START_HOSTS },
  "start-host": { start: { folders: START_FOLDERS }, hosts: START_HOSTS },
  "start-workspace": { start: { folders: START_FOLDERS, emptyWorkspace: true }, hosts: START_HOSTS },
  "start-first": { start: { folders: [] }, hosts: { hosts: [], groups: [] } },
  main: { branch: "main" },
  sidebar: { branch: "main" },
  header: { branch: "main" },
  "session-menu": { branch: "main" },
  toasts: { branch: "main" },
  opening: { branch: "main", workspace: "ws-site", booting: [ID.site] },
  // Shell restaurado com a conversa do Claude no disco: a faixa "Retomar".
  "shell-resume": {
    branch: "main",
    workspace: "ws-site",
    sessions: {
      [ID.site]: {
        shell_resume_offer: true,
        agent_conversation_id: "00000000-0000-4000-8000-00000000c0de",
      },
    },
  },
  "shell-split": { workspace: "ws-api", tab: "tab-api-split", branch: "main" },
  agents: {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    drawer: { session_id: ID.claudeApi, open: true, tab: "agents", outcome_seen: false },
  },
  // O painel lateral de agentes com a lista (quadro PainelAgentesLista22).
  "agents-side": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    side: `agents:${ID.claudeApi}`,
  },
  "agents-side-many": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    side: `agents:${ID.claudeApi}`,
  },
  // O aviso de fim de filho no detalhe (quadro CartaoFimDeFilho22).
  "child-end": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    side: `agents:${ID.claudeApi}`,
  },
  // Os quatro estados do aviso de fim, em cartão com selo e em linha.
  "child-end-states": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    side: `agents:${ID.claudeApi}`,
  },
  // A rodada na gaveta como linha do tempo (o main.tsx semeia a rodada).
  "agents-waterfall": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    drawer: { session_id: ID.claudeApi, open: true, tab: "agents", outcome_seen: false },
  },
  "agents-waterfall-ask": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    drawer: { session_id: ID.claudeApi, open: true, tab: "agents", outcome_seen: false },
  },
  "agents-waterfall-done": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    drawer: { session_id: ID.claudeApi, open: true, tab: "agents", outcome_seen: false },
  },
  // A gaveta com oito rodadas antigas atrás da atual.
  "agents-rounds": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    drawer: { session_id: ID.claudeApi, open: true, tab: "agents", outcome_seen: false },
  },
  "agents-side-split": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-split",
    side: `agents:${ID.claudeSplit}`,
  },
  // O painel embaixo com a família da rodada (quadro DetalheHorizontal22).
  "agents-side-split-family": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-split",
    side: `agents:${ID.claudeSplit}`,
  },
  // Um filho pede aprovação: a coluna marca o grupo.
  "agents-side-split-family-ask": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-split",
    side: `agents:${ID.claudeSplit}`,
  },
  // O painel na altura mínima: a coluna rola.
  "agents-side-split-family-short": {
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-split",
    side: `agents:${ID.claudeSplit}`,
  },
  handoff: { workspace: "ws-api", tab: "tab-api-claude" },
  "focus-hud": { branch: "main", workspace: "ws-api", tab: "tab-api-claude" },
  "focus-hud-paused": { branch: "main", workspace: "ws-api", tab: "tab-api-claude" },
  "git-prs": { workspace: "ws-api", tab: "tab-api-claude", sessions: GIT_SESSION },
  "git-pr-detail": { workspace: "ws-api", tab: "tab-api-claude", sessions: GIT_SESSION },
  "git-ci": { workspace: "ws-api", tab: "tab-api-claude", sessions: GIT_SESSION },
  docker: { workspace: "ws-api", tab: "tab-api-claude" },
  // Quadro SshHosts: as duas sessões SSH do preview são do prod-01.
  ssh: {
    branch: "main",
    hosts: { hosts: SSH_HOSTS, groups: SSH_HOST_GROUPS },
    sessions: { [ID.staging]: { kind: { type: "ssh", host_id: "host-prod" } } },
  },
  // Quadro RemotoR1: Configurações › Hosts SSH com um host por estado do daemon.
  "settings-remote": REMOTE_SETUP,
  "settings-remote-detail": REMOTE_SETUP,
  "settings-remote-remove": REMOTE_SETUP,
  // Quadros 1 e 3: a sessão integrada de build-01 (a SSH do preview, renomeada).
  "pane-remote-offer": REMOTE_PANE_SETUP,
  "pane-remote-installed": REMOTE_PANE_SETUP,
  // Quadro 3 do RemotoR2: ⌘T › Conexões com o daemon de build-01.
  "new-session-remote": REMOTE_SETUP,
  // Quadro Perfis: P1, P2, P3 e P4.
  "settings-profiles": { profiles: true },
  "settings-profiles-new": { profiles: true },
  // Quadro ParearAparelho22, Q4a (a lista com a direção) e Q4c (Conexões).
  "settings-tailnet-devices": { tailnet: true },
  "connections-tailnet": { tailnet: true, branch: "main" },
  "profile-login": {
    profiles: true,
    workspace: "ws-api",
    sessions: { [ID.dev]: { profile: ACME, login_for: "claude" } },
  },
  "profile-sessions": {
    profiles: true,
    branch: "main",
    sessions: {
      [ID.api]: { profile: ACME },
      [ID.dev]: { profile: ACME },
      [ID.claudeApi]: { profile: ACME },
      [ID.site]: { profile: PESSOAL },
    },
  },
  "new-session-profiles": { profiles: true, branch: "main", sessions: { [ID.api]: { profile: ACME } } },
  // Quadro PerfilNaSessao: 2 e 3 (⌘T fixado), 4-8 (ponto, menu, confirmação),
  // 10 (faixa do shell sem integração) e 11 (perfil removido). O zsh ativo
  // (ID.dev) é a sessão de cada prancha.
  "new-session-profile-pinned": { profiles: true, branch: "main", sessions: { [ID.api]: { profile: ACME } } },
  "new-session-profile-default": { profiles: true, branch: "main", sessions: { [ID.api]: { profile: ACME } } },
  "profile-popover": { profiles: true, branch: "main", sessions: { [ID.dev]: { profile: ACME } } },
  "profile-popover-pinned": {
    profiles: true,
    branch: "main",
    sessions: { [ID.dev]: { profile: PESSOAL, profile_mode: { mode: "manual", id: "pessoal" } } },
  },
  "profile-context-menu": { profiles: true, branch: "main" },
  "profile-confirm": {
    profiles: true,
    branch: "main",
    profileRunning: "npm run dev",
    sessions: { [ID.dev]: { profile: ACME } },
  },
  "profile-dots": {
    profiles: true,
    branch: "main",
    sessions: {
      [ID.claudeApi]: { profile: ACME },
      [ID.claudeSplit]: { profile: ACME, profile_mode: { mode: "manual", id: "acme" } },
      [ID.dev]: { profile: PESSOAL, profile_mode: { mode: "manual", id: "pessoal" } },
    },
  },
  // O aviso de conta diferente da pasta (quadro AvisoContaPerfil22).
  "agent-account-before": { profiles: true, branch: "main", workspace: "ws-api", tab: "tab-api-claude" },
  "agent-account-default": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    sessions: { [ID.claudeApi]: { agent_profile_hint: { id: "acme", runs_in: null } } },
  },
  "agent-account-profile": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    sessions: { [ID.claudeApi]: { profile: PESSOAL, agent_profile_hint: { id: "acme", runs_in: "pessoal" } } },
  },
  "agent-account-split": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-split",
    sessions: { [ID.claudeSplit]: { agent_profile_hint: { id: "acme", runs_in: null } } },
  },
  "agent-account-how": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    sessions: { [ID.claudeApi]: { agent_profile_hint: { id: "acme", runs_in: null } } },
  },
  "agent-account-long": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    sessions: { [ID.claudeApi]: { agent_profile_hint: { id: "acme", runs_in: null } } },
  },
  // O cartão com uma faixa no mesmo pane: ele desce para baixo dela.
  "agent-account-with-bar": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    sessions: {
      // Parado: a faixa de login some sozinha quando a sessão volta a rodar.
      [ID.claudeApi]: { status: { state: "idle", summary: null }, agent_profile_hint: { id: "acme", runs_in: null } },
    },
  },
  "notice-red": {
    profiles: true,
    branch: "main",
    workspace: "ws-api",
    tab: "tab-api-claude",
    // Parado: a faixa de login some sozinha quando a sessão volta a rodar.
    sessions: { [ID.claudeApi]: { status: { state: "idle", summary: null } } },
  },
  "profile-hint": { profiles: true, branch: "main", sessions: { [ID.dev]: { profile_hint: { id: "acme" } } } },
  "profile-hint-pinned": {
    profiles: true,
    branch: "main",
    sessions: {
      [ID.dev]: { profile: PESSOAL, profile_mode: { mode: "manual", id: "pessoal" }, profile_hint: { id: "acme" } },
    },
  },
  "profile-removed": {
    profiles: true,
    branch: "main",
    sessions: { [ID.dev]: { profile: null, profile_mode: { mode: "manual", id: "freela" } } },
  },
  // Quadros 1, 2, 5 e 7 do RemotoR2: a aba de sessão no daemon.
  "pane-daemon-live": daemonTab(),
  "pane-daemon-connecting": daemonTab({ connection: "connecting" }),
  "pane-daemon-reconnecting": daemonTab({ connection: "reconnecting" }),
  "pane-daemon-dropped": daemonTab({ connection: "dropped" }),
  "pane-daemon-ended": daemonTab({ status: { state: "exited", code: 0 } }),
  "pane-daemon-elsewhere": { ...daemonTab(), remoteElsewhere: [ID.prod] },
  "pane-daemon-guard": daemonTab({ observed: { agent: "claude", state: null } }),
  // Quadro SshAgenteRemoto: S1 (faixas), S3 (estado) e S2 (Inbox).
  "agent-remote-hooked": agentTab({ remote_agent: remoteAgent() }),
  "agent-remote-codex": agentTab({ observed: { agent: "codex", state: null } }),
  "agent-remote-asks": agentTab({ remote_agent: remoteAgent(ASKING) }),
  "agent-remote-done": agentTab({
    remote_agent: remoteAgent({ status: { state: "idle", summary: null }, unseen: true }),
  }),
  "agent-remote-reconnecting": agentTab({
    connection: "reconnecting",
    remote_agent: remoteAgent(ASKING),
  }),
  "agent-remote-inbox": {
    ...agentTab({ remote_agent: remoteAgent(ASKING) }),
    notifications: REMOTE_NOTES,
  },
  // S4 com o daemon anterior (v7) vivo ao lado, com 1 sessão.
  "agent-remote-settings": {
    ...AGENT_SETUP,
    remoteDaemons: {
      ...REMOTE_DAEMONS,
      "host-build": {
        ...REMOTE_DAEMONS["host-build"],
        checked: {
          ...REMOTE_DAEMONS["host-build"].checked!,
          daemon: {
            ...(REMOTE_DAEMONS["host-build"].checked!.daemon as Extract<
              RemoteDaemon,
              { state: "installed" }
            >),
            previous: {
              socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.0.sock",
              alive: 1,
              held: 0,
              ids: ["00000000-0000-0000-0000-000000000001"],
            },
          },
        },
      },
    },
  },
  files: {
    workspace: "ws-tyba-terminal",
    files: {
      section: "files",
      // Quadro: CLAUDE.md é a aba de prévia (itálico, sem X).
      tabs: ["src/components/TurnPanel.tsx", "src/components/HandoffSheet.tsx", "CLAUDE.md"].map((rel) => ({
        view: `editor:${ID.tyba}:${rel}`,
        preview: rel === "CLAUDE.md",
      })),
      active: `editor:${ID.tyba}:src/components/TurnPanel.tsx`,
      recent: [],
    },
    snapshots: [
      {
        ahead: 0,
        behind: 0,
        upstream: "origin/feat/handoff-agentes-ui",
        root: REPO.tyba,
        branch: "feat/handoff-agentes-ui",
        status: { dirty: true, changed: 4, insertions: 42, deletions: 7 },
      },
    ],
  },
  "files-markdown": {
    workspace: "ws-tyba-terminal",
    files: {
      section: "files",
      tabs: [{ view: `editor:${ID.tyba}:CLAUDE.md`, preview: true }],
      active: `editor:${ID.tyba}:CLAUDE.md`,
      recent: [],
    },
  },
};

/** O turno do claude em api do quadro Main ("01:12", "handoff da aba
 *  Turno"), rodando ou pausado há 10s. */
const focusTurn = (paused: boolean) => {
  const now = Date.now();
  const s = SESSIONS.find((x) => x.id === ID.claudeApi);
  return emit(`session://status/${ID.claudeApi}`, {
    ...s,
    turn_started_at_ms: now - 72_000 - (paused ? 10_000 : 0),
    turn_prompt: "handoff da aba Turno",
    paused_at_ms: paused ? now - 10_000 : null,
    paused_ms: 0,
  });
};

/** O ponteiro sobre o Marcar: abre o tooltip (com o motivo, se apagado). */
async function hoverMark() {
  const mark = await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Marcar"]'));
  await sleep(300);
  (mark.parentElement as HTMLElement).dispatchEvent(
    new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse" }),
  );
}

/** Quadro DesignModeOrbit: o Orbit aberto na loja, o Navegador selecionado. */
async function openBrowserNode(): Promise<HTMLElement> {
  await menu("toggleOrbit");
  const node = await waitFor(() =>
    document.querySelector<HTMLElement>('.react-flow__node[data-id="d-web"]'),
  );
  await sleep(300);
  node.click();
  await sleep(200);
  return node;
}

/** ⌘⇧D com o Navegador selecionado: a camada do print parado. */
async function enterDesign(): Promise<HTMLElement> {
  await openBrowserNode();
  await menu("splitDown");
  return waitFor(() => document.querySelector<HTMLElement>('[data-id="d-web"] .cursor-crosshair'));
}

/** Um gesto na página, em px CSS dela, como o dono faria com o mouse. */
async function gesture(layer: HTMLElement, from: { x: number; y: number }, to = from) {
  const r = layer.getBoundingClientRect();
  const at = (p: { x: number; y: number }) => ({
    clientX: r.left + (p.x / DESIGN_PAGE.w) * r.width,
    clientY: r.top + (p.y / DESIGN_PAGE.h) * r.height,
  });
  const fire = (type: string, p: { x: number; y: number }) =>
    layer.dispatchEvent(
      new PointerEvent(type, { bubbles: true, button: 0, pointerId: 1, isPrimary: true, ...at(p) }),
    );
  fire("pointerdown", from);
  await sleep(30);
  fire("pointermove", to);
  await sleep(30);
  fire("pointerup", to);
  await sleep(120);
}

/** Uma tecla do modo (vai à janela, como o teclado). */
const designKey = (key: string, mods: KeyboardEventInit = {}) =>
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...mods }));

/** Escreve num campo controlado do React (o balão, o compositor). */
function typeInto(el: HTMLTextAreaElement, text: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
  set.call(el, text);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

/** As três marcas do quadro (D2): elemento, caixa e seta, cada uma com a nota. */
async function markThree(layer: HTMLElement, closeLast = true) {
  const tools = ["e", "c", "s"];
  for (const [i, m] of DESIGN_MARKS.entries()) {
    designKey(tools[i]);
    await sleep(60);
    const s = m.shape;
    if (s.kind === "element") {
      await gesture(layer, { x: s.element.rect.x + 40, y: s.element.rect.y + 20 });
    } else if (s.kind === "box") {
      await gesture(layer, { x: s.rect.x, y: s.rect.y }, { x: s.rect.x + s.rect.w, y: s.rect.y + s.rect.h });
    } else if (s.kind === "arrow") {
      await gesture(layer, s.from, s.to);
    }
    const note = await waitFor(() =>
      document.activeElement instanceof HTMLTextAreaElement && document.activeElement.classList.contains("nokey")
        ? document.activeElement
        : null,
    );
    typeInto(note, m.note);
    await sleep(60);
    if (closeLast || i < DESIGN_MARKS.length - 1) {
      note.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      await sleep(60);
    }
  }
}

/** D3: as três marcas, o ⌘↵ e o texto no compositor do front. */
async function sendDesign() {
  const layer = await enterDesign();
  await markThree(layer);
  designKey("Enter", { metaKey: true });
  const box = await waitFor(() =>
    document.querySelector<HTMLTextAreaElement>('[role="dialog"] textarea'),
  );
  await sleep(300);
  typeInto(box, "Ajuste o checkout conforme as marcas.");
}

export const SCENARIOS: Record<string, () => Promise<unknown> | void> = {
  start: () => {},
  "start-host": async () => {
    (await waitFor(() => byText('[role="radio"]', /^Host SSH$/))).click();
  },
  "start-workspace": () => {},
  "start-first": () => {},
  "focus-hud": () => focusTurn(false),
  "focus-hud-paused": () => focusTurn(true),
  main: () => {},
  "agent-account-long": longOutput,
  "agent-account-how": async () => {
    // Há dois gatilhos (o do pane estreito fica escondido): o visível.
    const visible = () =>
      [...document.querySelectorAll<HTMLElement>("button")].find(
        (b) => /^Como trocar$/.test(b.textContent ?? "") && b.offsetParent !== null,
      ) ?? null;
    (await waitFor(visible)).click();
  },
  "notice-red": () =>
    emit("agent://auth-alert", { session_id: ID.claudeApi, phase: "runtime", kind: "TokenExpiredOrRevoked" }),
  "agent-account-with-bar": () =>
    emit("agent://auth-alert", { session_id: ID.claudeApi, phase: "runtime", kind: "TokenExpiredOrRevoked" }),
  sidebar: () => {},
  header: () => {},
  "shell-split": () => {},
  agents: () => {},
  "git-prs": () => openGitScreen(ID.claudeApi, "prs"),
  "git-pr-detail": () => openGitScreen(ID.claudeApi, "prs", 437),
  "git-ci": () => openGitScreen(ID.claudeApi, "ci"),
  files: async () => {
    await openFilesPanel(ID.tyba);
    // Como o dono faria: abre src e components na árvore...
    const row = (name: string) =>
      waitFor(() =>
        [...document.querySelectorAll<HTMLElement>("div.group")].find(
          (el) => el.textContent?.trim() === name,
        ),
      );
    (await row("src")).click();
    (await row("components")).click();
    // ...apaga o espaço no fim da linha 47 (aba suja), põe o cursor na
    // coluna 18 e rola até a 40 no topo, como no quadro.
    const content = await waitFor(() => document.querySelector<HTMLElement>(".cm-content"));
    const view = await waitFor(() => EditorView.findFromDOM(content));
    await sleep(200);
    const l47 = view.state.doc.line(47);
    view.dispatch({ changes: { from: l47.to - 1, to: l47.to } });
    const l40 = view.state.doc.line(40);
    view.dispatch({
      selection: { anchor: view.state.doc.line(47).from + 17 },
      effects: EditorView.scrollIntoView(l40.from, { y: "start", yMargin: 9 }),
    });
  },
  // O preview de um `.md` com blocos mermaid (dois desenhados, um inválido).
  "files-markdown": async () => {
    await openFilesPanel(ID.tyba);
    (await waitFor(() => byText("button", /^Visualizar$/))).click();
    await waitFor(() => document.querySelector(".files-md-mermaid svg"), 8000);
  },
  docker: async () => {
    await openDockerPanel(ID.claudeApi);
    await dockerScreenSelect("ws-api", "c-postgres18");
  },
  ssh: async () => {
    const button = await waitFor(() => byText("button", /^Conexões SSH$/));
    button.click();
  },
  settings: () => menu("settings"),
  "settings-remote": remoteSettings,
  "settings-remote-detail": remoteDetail,
  "agent-remote-settings": remoteDetail,
  "agent-remote-inbox": async () => {
    const button = await waitFor(() =>
      document.querySelector<HTMLElement>('button[aria-label^="Notificações"], button[aria-label="Inbox"]'),
    );
    button.click();
  },
  "settings-remote-remove": async () => {
    await remoteDetail();
    const remove = await waitFor(() => byText("button", /^Remover do servidor$/));
    remove.click();
  },
  "new-session-remote": () => menu("newSession"),
  // Quadro "Configurações › CLI · 2.2": S1, S2 e S3 (S4 é o S3 no tema escuro).
  "settings-cli": () => settingsPage("CLI"),
  "settings-cli-installed": () => {
    Object.assign(CLI_INSTALL, { command: { kind: "installed" }, on_path: true, skill: "installed" });
    return settingsPage("CLI");
  },
  "settings-cli-path": () => {
    Object.assign(CLI_INSTALL, { command: { kind: "installed" }, on_path: false, skill: "installed" });
    return settingsPage("CLI");
  },
  "settings-tailnet-devices": async () => {
    await settingsPage("Integrações");
    const title = await waitFor(() => byText("h2", /^Aparelhos pareados$/));
    title.scrollIntoView({ block: "start" });
  },
  "connections-tailnet": async () => {
    const button = await waitFor(() => byText("button", /^Conexões( SSH)?$/));
    button.click();
  },
  "settings-profiles": async () => {
    await settingsPage("Perfis");
    (await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Abrir o detalhe do perfil"]'))).click();
  },
  "settings-profiles-new": async () => {
    await settingsPage("Perfis");
    (await waitFor(() => byText("button", /^Novo perfil$/))).click();
  },
  "new-session-profiles": () => {
    PREFS["pref.default_session_dir"] = "~/acme/billing-api";
    PREFS["pref.last_session_dir"] = "~/personal/blog";
    return menu("newSession");
  },
  "new-session-profile-pinned": () => newSessionPick(/^Client$/),
  "new-session-profile-default": () => newSessionPick(/^Padrão \(sem perfil\)$/),
  "profile-popover": () => openProfileDot(),
  "profile-popover-pinned": () => openProfileDot(),
  "profile-confirm": async () => {
    await openProfileDot();
    (await waitFor(() => byText('[role="menuitem"]', /^Personal$/))).click();
  },
  "profile-context-menu": async () => {
    const tab = await waitFor(() => document.querySelector<HTMLElement>('button[title^="~/tyba-service/api"]'));
    const pill = tab.parentElement as HTMLElement;
    const rect = pill.getBoundingClientRect();
    pill.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, clientX: rect.left + 20, clientY: rect.bottom - 4, button: 2 }),
    );
    const sub = await waitFor(() => byText('[role="menuitem"]', /^Perfil da sessão/));
    await sleep(300);
    sub.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse" }));
    sub.click();
    await sleep(300);
  },
  "pane-remote-offer": () =>
    emit("remote-daemon://offer", { session_id: ID.prod, host_id: "host-build", target: "linux_x86_64" }),
  "pane-remote-installed": () =>
    emit("remote-daemon://changed", {
      host_id: "host-build",
      daemon: REMOTE_DAEMONS["host-build"],
      installed_in: ID.prod,
    }),
  "settings-appearance": () => settingsPage("Aparência"),
  "settings-terminal": () => settingsPage("Terminal"),
  "settings-agents": () => settingsPage("Agentes"),
  "settings-notifications": () => settingsPage("Notificações"),
  "settings-integrations": () => settingsPage("Integrações"),
  "settings-security": () => settingsPage("Segurança"),
  "settings-about": () => settingsPage("Sobre"),
  // Quadro PermissoesMac: M1 e M4 (a volta dos Ajustes com o disco concedido).
  "settings-permissions": () => settingsPage("Permissões do Mac"),
  "settings-permissions-granted": async () => {
    await settingsPage("Permissões do Mac");
    await waitFor(() => byText("span", /^Acesso total ao disco$/));
    PERMISSIONS.items[0].state = "granted";
    PERMISSIONS.stale_panes = [ID.dev, ID.prod, ID.staging];
    // A ida e a volta dos Ajustes: em tarefas separadas, senão o React junta.
    window.dispatchEvent(new Event("blur"));
    await sleep(100);
    window.dispatchEvent(new Event("focus"));
  },
  // Quadro Orbit: a sessão ao vivo com o painel Variáveis aberto.
  orbit: async () => {
    await menu("toggleOrbit");
    const vars = await waitFor(() => byText("button", /^Variáveis$/));
    vars.click();
  },
  // Quadro CompositorOrbit C1: o Revisor selecionado e o compositor aberto (⌘⇧G).
  "orbit-compose": () => openComposer(),
  // C2: o @pla com o menu aberto.
  "orbit-compose-c2": () => {
    const text = "Escreva o teste do 503 seguindo @pla";
    seedDraft("n-rev", { text, mentions: [], caret: text.length });
    return openComposer();
  },
  // C3: menções viraram chips e a linha do que chega.
  "orbit-compose-c3": () => {
    const text =
      "Escreva o teste do 503 seguindo @plano.md e compare com @api/routes/health.ts. Veja a tela do @Terminal · api.";
    seedDraft("n-rev", {
      text,
      caret: text.length,
      mentions: [
        { kind: "note", label: "plano.md", nodeId: "n-plan" },
        { kind: "file", label: "api/routes/health.ts", path: "api/routes/health.ts" },
        { kind: "node", label: "Terminal · api", nodeId: "n-term" },
      ],
    });
    return openComposer();
  },
  // C6: texto com segredo, o primeiro ⌘↵ só avisa.
  "orbit-compose-c6": async () => {
    const text = "Use o token sk-exemplo-0000 para chamar @api/routes/health.ts em produção.";
    seedDraft("n-rev", {
      text,
      caret: text.length,
      mentions: [{ kind: "file", label: "api/routes/health.ts", path: "api/routes/health.ts" }],
    });
    await openComposer();
    await sleep(300);
    document
      .querySelector('[role="dialog"] textarea')
      ?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", metaKey: true, ctrlKey: true, bubbles: true }));
  },
  // Quadro GruposOrbit. G1: os quatro revisores selecionados e a placa Agrupar ⌘G.
  "orbit-groups-g1": async () => {
    seedGroups({ loose: "agents" });
    await openGroups();
    await selectAll();
  },
  // G1 com a nota junto: o Agrupar apagado com a dica.
  "orbit-groups-g1-mixed": async () => {
    seedGroups({ loose: true });
    await openGroups();
    await selectAll();
  },
  // G1 arrastando: o revisor-b sobre o revisor-a, "Soltar para agrupar".
  "orbit-groups-g1-drag": async () => {
    seedGroups({ loose: true });
    await openGroups();
    const a = document.querySelector<HTMLElement>('.react-flow__node[data-id="g-a"]')!;
    const b = document.querySelector<HTMLElement>('.react-flow__node[data-id="g-b"]')!;
    const ra = a.getBoundingClientRect();
    const rb = b.getBoundingClientRect();
    const from = { clientX: rb.left + 60, clientY: rb.top + 20 };
    b.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0, view: window, ...from }));
    for (let i = 1; i <= 8; i++) {
      const at = {
        clientX: from.clientX + ((ra.left + 100 - from.clientX) * i) / 8,
        clientY: from.clientY + ((ra.top + 60 - from.clientY) * i) / 8,
      };
      window.dispatchEvent(new MouseEvent("mousemove", { bubbles: true, buttons: 1, view: window, ...at }));
      await sleep(30);
    }
  },
  // G1 depois do ⌘G: o grupo nasce no lugar do primeiro, com o nome em edição.
  "orbit-groups-g1-created": async () => {
    seedGroups({ loose: "agents" });
    await openGroups();
    await selectAll();
    (document.activeElement as HTMLElement | null)?.blur();
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "g", metaKey: true, bubbles: true }));
    await sleep(300);
  },
  // G2 + G3: o card com um rodando, um esperando, um pronto e um que falhou;
  // a tarefa entra no card e "contexto · 4" sai para o sintetizador.
  "orbit-groups-g2": () => {
    seedGroups({ run: "all" });
    return openGroups();
  },
  // G3 sem run: as ligações do grupo, ainda sem valor.
  "orbit-groups-g3": () => {
    seedGroups({ run: "g3" });
    return openGroups();
  },
  // G4: ⤢ no cabeçalho abre a gaveta do grupo.
  "orbit-groups-g4": async () => {
    seedGroups({ run: "all" });
    await selectGroup();
    (await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Abrir o grupo"]'))).click();
  },
  // G4 + "Novo agente no grupo": o agente novo entra como quinto membro (o
  // core do preview recusa membro que não está no grafo salvo).
  "orbit-groups-g4-new": async () => {
    seedGroups({});
    await selectGroup();
    (await waitFor(() => document.querySelector<HTMLElement>('button[aria-label="Abrir o grupo"]'))).click();
    const add = await waitFor(() =>
      [...document.querySelectorAll<HTMLElement>("button")].find((b) => b.textContent === "Adicionar agente"),
    );
    add.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }));
    const item = await waitFor(() =>
      [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((b) =>
        b.textContent?.includes("Novo agente no grupo"),
      ),
    );
    item.click();
  },
  // G5: o grupo selecionado e o compositor com "Enviar para 2 de 4".
  "orbit-groups-g5": async () => {
    seedGroups({ run: "g5" });
    const text = "Revise o diff da branch seguindo @tarefa.md. Cada um olha só o seu tema e responde em até dez linhas.";
    seedDraft("grp-revisao", {
      text,
      caret: text.length,
      mentions: [{ kind: "note", label: "tarefa.md", nodeId: "g-task" }],
    });
    await selectGroup();
    await menu("richInput");
  },
  // G5 com o menu Para aberto (a seção Grupos).
  "orbit-groups-g5-to": async () => {
    seedGroups({ run: "g5" });
    await selectGroup();
    await menu("richInput");
    const to = await waitFor(() =>
      document.querySelector<HTMLElement>('[role="dialog"] button[aria-haspopup="menu"]'),
    );
    to.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }));
  },
  // G5 enviado: quem ficou, o motivo e o rascunho de cada um.
  "orbit-groups-g5-sent": async () => {
    seedGroups({ run: "g5" });
    const text = "Revise o diff da branch. Cada um no seu tema.";
    seedDraft("grp-revisao", { text, caret: text.length, mentions: [] });
    await selectGroup();
    await menu("richInput");
    (await waitFor(() => byText('[role="dialog"] button', /^Enviar para/))).click();
  },
  // G6: "↻ o que falhou (1)" roda só o d de novo; os prontos ficam.
  "orbit-groups-g6": async () => {
    seedGroups({ run: "g6" });
    await openGroups();
  },
  // G6 depois do "↻ o que falhou (1)": quem subiu de novo.
  "orbit-groups-g6-rerun": async () => {
    seedGroups({ run: "all" });
    await openGroups();
    (await waitFor(() => byText("button", /o que falhou \(1\)/))).click();
  },
  // Quadro MoldesOrbit. M2: a biblioteca com o primeiro molde aberto.
  "orbit-molds": () => openMolds(),
  // V: a biblioteca vazia.
  "orbit-molds-empty": () => {
    seedMolds({ empty: true });
    return openMolds();
  },
  // M1: o clique direito na seleção, e o formulário na gaveta.
  "orbit-molds-ctx": () => moldContextMenu(),
  "orbit-molds-new": () => newMold(),
  // M4: o core recusa a pasta fora da pasta do grafo; o erro fica no formulário.
  "orbit-molds-error": () => {
    seedMolds({
      saveError: 'nó "Revisor": a pasta fica fora da pasta do grafo e o molde não leva caminho absoluto',
    });
    return newMold(true);
  },
  // M3: Aplicar no centro, o aviso com as variáveis e os nós novos selecionados.
  "orbit-molds-applied": async () => {
    await openMolds();
    (await waitFor(() => byText("button", /^Aplicar no centro$/))).click();
  },
  // ⌘Z do aviso: os nós saem, a comum intocada sai, a secreta fica (com aviso).
  "orbit-molds-undo": async () => {
    await openMolds();
    (await waitFor(() => byText("button", /^Aplicar no centro$/))).click();
    (await waitFor(() => byText("button", /desfazer$/))).click();
  },
  // Grafo novo, ainda fora do banco: o aplicar salva antes e dá certo.
  "orbit-molds-unsaved": async () => {
    seedMolds({ unsaved: true });
    await openMolds();
    (await waitFor(() => byText("button", /^Aplicar no centro$/))).click();
  },
  // M4: aplicar num grafo sem pasta, no aviso vermelho do canvas.
  "orbit-molds-apply-error": async () => {
    seedMolds({ applyError: "o grafo não tem pasta padrão: escolha uma antes de usar molde" });
    await openMolds();
    (await waitFor(() => byText("button", /^Aplicar no centro$/))).click();
  },
  // M3 (1): a paleta acha o molde.
  "orbit-molds-palette": async () => {
    await menu("toggleOrbit");
    const pane = await waitFor(() => document.querySelector<HTMLElement>(".react-flow__pane"));
    await sleep(300);
    const r = pane.getBoundingClientRect();
    pane.dispatchEvent(
      new MouseEvent("dblclick", { bubbles: true, clientX: r.left + r.width - 420, clientY: r.top + 140 }),
    );
    const input = await waitFor(() => document.querySelector<HTMLInputElement>('input[aria-label="Adicionar nó"]'));
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    set.call(input, "noturna");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  },
  // Quadro DesignModeOrbit. D1 antes: o tooltip do Marcar na linha do endereço.
  "orbit-design-d1-tip": async () => {
    seedDesign({});
    await openBrowserNode();
    await hoverMark();
  },
  // D1 no modo: o print parado, a ferramenta Elemento passando o mouse.
  "orbit-design-d1": async () => {
    seedDesign({});
    const layer = await enterDesign();
    const r = layer.getBoundingClientRect();
    layer.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        pointerId: 1,
        clientX: r.left + (120 / DESIGN_PAGE.w) * r.width,
        clientY: r.top + (190 / DESIGN_PAGE.h) * r.height,
      }),
    );
  },
  // D2: elemento, caixa e seta, o balão da 3 aberto e a lista ao lado.
  "orbit-design-d2": async () => {
    seedDesign({});
    await markThree(await enterDesign(), false);
  },
  // D3: o recorte no rascunho do front, o anexo no compositor.
  "orbit-design-d3": async () => {
    seedDesign({});
    await sendDesign();
  },
  // D1 (dono): trocar o destino no Para leva o recorte e o texto ao back
  // (rascunho dele vazio); o front fica sem nada.
  "orbit-design-d3-carry": async () => {
    seedDesign({});
    await sendDesign();
    await sleep(400);
    const to = await waitFor(() =>
      [...document.querySelectorAll<HTMLElement>('[role="dialog"] button')].find((b) =>
        b.querySelector("svg") && /front/.test(b.textContent ?? ""),
      ),
    );
    to.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }));
    (await waitFor(() => byText('[role="menuitem"]', /^back/))).click();
  },
  // D3 sem destino padrão: o compositor abre com o Para aberto.
  "orbit-design-d3-pick": async () => {
    seedDesign({ target: null });
    const layer = await enterDesign();
    await markThree(layer);
    designKey("Enter", { metaKey: true });
  },
  // D4: nada para marcar (sem página) e o Marcar apagado com o motivo.
  "orbit-design-d4-empty": async () => {
    seedDesign({ page: "empty" });
    await openBrowserNode();
    await hoverMark();
  },
  // D4: o sistema sem o navegador nativo (iframe).
  "orbit-design-d4-iframe": async () => {
    seedDesign({ native: false });
    await openBrowserNode();
  },
  // D4: o front esperando você; o recorte fica guardado no rascunho.
  "orbit-design-d4-waiting": async () => {
    seedDesign({ waiting: true });
    await sendDesign();
  },
  // D4: o recorte passou de 8 MB; a oferta "Só a área das marcas".
  "orbit-design-d4-toobig": async () => {
    seedDesign({ tooBig: true });
    const layer = await enterDesign();
    await markThree(layer);
    designKey("Enter", { metaKey: true });
  },
  // D2: fechar o Orbit com marcas pergunta antes, com a mesma barra.
  "orbit-design-sair-orbit": async () => {
    seedDesign({});
    const layer = await enterDesign();
    await markThree(layer);
    await menu("toggleOrbit");
  },
  // Sair com marcas: a barra pergunta antes (Descartar / Continuar marcando).
  "orbit-design-sair": async () => {
    seedDesign({});
    const layer = await enterDesign();
    await markThree(layer);
    designKey("Escape");
  },
  handoff: () => requestHandoff({ sessionId: ID.claudeApi, from: "claude", turn: TURN_HANDOFF }),
  inbox: async () => {
    const button = await waitFor(() =>
      document.querySelector<HTMLElement>('button[aria-label^="Notificações"], button[aria-label="Inbox"]'),
    );
    button.click();
  },
  // Os avisos do quadro Main: o turno do claude em core termina (toast
  // "Turno terminou") e o codex em api pede permissão (faixa "precisa de você").
  opening: () => {},
  "shell-resume": () => {},
  toasts: async () => {
    const core = SESSIONS.find((x) => x.id === ID.core);
    await emit("agent://asks", [{ session_id: ID.api, agent: "Codex", project: "api", branch: "main" }]);
    await emit(`session://status/${ID.core}`, {
      ...core,
      status: { state: "idle", summary: null },
      attention: true,
      turn_open: false,
      last_turn: { ...TURN_HANDOFF, files_total: 3, insertions: 42, deletions: 7 },
    });
  },
  "session-menu": async () => {
    const row = await waitFor(() => byText("button", /^core/));
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        clientX: rect.left + 40,
        clientY: rect.top + 20,
        button: 2,
      }),
    );
    const sub = await waitFor(() => byText('[role="menuitem"]', /^Cor e grupo/));
    sub.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse" }));
    sub.click();
  },
};

export async function runScenario(name: string): Promise<void> {
  const run = SCENARIOS[name];
  if (!run) {
    console.warn(`[preview] tela desconhecida: ${name}. Opções: ${Object.keys(SCENARIOS).join(", ")}`);
    return;
  }
  // A tela inicial não tem sessão para esperar.
  if (SCENARIO_SETUP[name]?.start) {
    await run();
    return;
  }
  // O app pronto: a barra lateral já listou as sessões.
  await waitFor(() => byText("button", /^api/), 8000);
  // Como no quadro Sidebar: as SSH e o grupo Clientes fechados.
  for (const name of ["prod-01", "staging", "Clientes"]) {
    document.querySelector<HTMLElement>(`button[aria-label="${name}"][aria-expanded="true"]`)?.click();
  }
  await sleep(150);
  await run();
}
