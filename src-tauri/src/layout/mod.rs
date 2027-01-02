use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tyba_registry::{Hole, Layout, Registry, RegistryError};
use uuid::Uuid;

use crate::session::store::Store;
use crate::session::SessionId;

pub mod arrange;
mod owners;
pub mod screens;
#[cfg(test)]
mod separate_tests;
mod sqlite;
mod target;
mod view;
mod windows;

pub use owners::{ClosePlan, CloseResolution, WindowEntry, FIRST_WINDOW};
pub use windows::{in_window, InWindow};

/// Janela separada (item 21 da 2.2): cada janela mostra só as suas sessões,
/// a ⌘⇧N nasce vazia, as janelas voltam com as suas e a ação de fora foca a
/// janela dona. Ligada com a fatia 2 (a UI). Desligada, vale a decisão 5
/// (todas as sessões em todas as janelas) e o core só conta o dono de cada
/// sessão — os testes da decisão 5 a desligam à mão.
pub const SEPARATE_WINDOWS: bool = true;

/// O evento com a [`WindowsView`] de cada janela (`emit_to` a janela).
pub const EVENT_WINDOWS_CHANGED: &str = "windows://changed";
/// Fechar a janela com sessões pede a resposta do dono (Q5): vai à janela
/// que fecha, com o [`ClosePlan`]. Só com [`SEPARATE_WINDOWS`].
pub const EVENT_WINDOW_CLOSE_ASKED: &str = "windows://close-asked";

pub use tyba_registry::SplitKind;

pub const EVENT_CHANGED: &str = "layout://changed";

/// A flag `[experimental] sessions_in_daemon` (S2b), pelo valor do
/// `config.toml`. Só `"true"` liga; ausente = desligada.
pub fn sessions_in_daemon_enabled(value: Option<&str>) -> bool {
    value == Some("true")
}

const KEY_ACTIVE_WORKSPACE: &str = "layout.active_workspace";
/// JSON `{ <workspace id>: FilesScreen }` — a tela de Arquivos de cada
/// workspace, que não cabe nas linhas de layout.
const KEY_FILE_SCREENS: &str = "layout.file_screens";
/// JSON `{ <tab id>: <pane id> }` — o pane maximizado de cada aba
/// (`Tab::zoomed`), que não cabe nas linhas de layout.
const KEY_ZOOMED_PANES: &str = "layout.zoomed_panes";
/// Marca de que o layout deste banco já foi para o registro do daemon (S2b).
const KEY_IN_DAEMON_REGISTRY: &str = "layout.in_daemon_registry";
/// JSON [`owners::Saved`]: as janelas e o dono de cada sessão (item 21).
/// Posição e tamanho ficam com o `tauri-plugin-window-state`, pelo label.
const KEY_WINDOWS: &str = "layout.windows";
const MIN_RATIO: f64 = 0.1;
const MAX_RATIO: f64 = 0.9;

pub type WorkspaceId = Uuid;
pub type TabId = Uuid;
pub type PaneId = Uuid;

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("sessão não encontrada: {0}")]
    WorkspaceNotFound(WorkspaceId),
    #[error("nenhuma sessão ativa")]
    NoActiveWorkspace,
    #[error("tab não encontrada: {0}")]
    TabNotFound(TabId),
    #[error("pane não encontrado: {0}")]
    PaneNotFound(PaneId),
    #[error("pane não é um split: {0}")]
    NotASplit(PaneId),
    #[error("o pane não pode ir para junto dele mesmo: {0}")]
    SamePane(PaneId),
    #[error("a aba ativa não é de terminal")]
    NotATerminalTab,
    #[error("é o último pane do workspace; mover fecharia o workspace: {0}")]
    LastPaneOfWorkspace(PaneId),
    #[error("processo já aberto em um pane: {0}")]
    SessionAlreadyBound(SessionId),
    #[error("sessão sem pane no workspace ativo: {0}")]
    SessionNotVisible(SessionId),
    #[error("a árvore de panes já tem {max} níveis: {0}", max = tyba_registry::tree::MAX_PANE_DEPTH)]
    TooDeep(PaneId),
    #[error("proporção inválida: {0}")]
    InvalidRatio(f64),
    #[error("o nome do workspace passa do limite de {0} bytes")]
    NameTooLong(usize),
    #[error(transparent)]
    Storage(tyba_registry::StorageError),
    #[error("store: {0}")]
    Store(#[from] crate::session::store::StoreError),
    #[error("{0}")]
    Registry(String),
    #[error(transparent)]
    Window(owners::OwnersError),
}

/// As recusas do registro com o nome que o app (e a tela) já usam.
impl From<RegistryError> for LayoutError {
    fn from(e: RegistryError) -> Self {
        match e {
            RegistryError::SessionNotFound(id) => LayoutError::WorkspaceNotFound(id),
            RegistryError::NoActiveSession => LayoutError::NoActiveWorkspace,
            RegistryError::TabNotFound(id) => LayoutError::TabNotFound(id),
            RegistryError::PaneNotFound(id) => LayoutError::PaneNotFound(id),
            RegistryError::NotASplit(id) => LayoutError::NotASplit(id),
            RegistryError::SamePane(id) => LayoutError::SamePane(id),
            RegistryError::PtyAlreadyBound(id) => LayoutError::SessionAlreadyBound(id),
            RegistryError::PtyNotVisible(id) => LayoutError::SessionNotVisible(id),
            RegistryError::LastPaneOfSession(id) => LayoutError::LastPaneOfWorkspace(id),
            RegistryError::TooDeep(id) => LayoutError::TooDeep(id),
            RegistryError::InvalidRatio(r) => LayoutError::InvalidRatio(r),
            RegistryError::Storage(e) => LayoutError::Storage(e),
            // Só do `replace`/`update_at`/`apply` e do registro no arquivo;
            // pelo daemon (S2b) chegam como texto, em `Storage`.
            e @ (RegistryError::Stale { .. }
            | RegistryError::OtherGroup(_)
            | RegistryError::TreeTooDeep(_)
            | RegistryError::FieldTooLong { .. }
            | RegistryError::DuplicateId(_)
            | RegistryError::TooBig { .. }
            | RegistryError::Recreated
            | RegistryError::AlreadyWritten) => LayoutError::Registry(e.to_string()),
        }
    }
}

fn split_str(kind: SplitKind) -> &'static str {
    match kind {
        SplitKind::H => "h",
        SplitKind::V => "v",
    }
}

fn parse_split(s: &str) -> Option<SplitKind> {
    match s {
        "h" => Some(SplitKind::H),
        "v" => Some(SplitKind::V),
        _ => None,
    }
}

/// A árvore de panes como a tela, a CLI e o `tyba events` a recebem. O
/// modelo é o do registro ([`tyba_registry::PaneNode`], com `pty`); esta é a
/// forma serializada de sempre, com `session_id`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PaneNode {
    Leaf {
        id: PaneId,
        session_id: SessionId,
    },
    Split {
        id: PaneId,
        split: SplitKind,
        ratio: f64,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    fn first_leaf(&self) -> PaneId {
        match self {
            PaneNode::Leaf { id, .. } => *id,
            PaneNode::Split { first, .. } => first.first_leaf(),
        }
    }

    fn contains(&self, pane: PaneId) -> bool {
        match self {
            PaneNode::Leaf { id, .. } => *id == pane,
            PaneNode::Split {
                id, first, second, ..
            } => *id == pane || first.contains(pane) || second.contains(pane),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn leaf_session(&self, pane: PaneId) -> Option<SessionId> {
        match self {
            PaneNode::Leaf { id, session_id } if *id == pane => Some(*session_id),
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => first
                .leaf_session(pane)
                .or_else(|| second.leaf_session(pane)),
        }
    }

    pub(crate) fn leaf_sessions(&self, out: &mut Vec<SessionId>) {
        match self {
            PaneNode::Leaf { session_id, .. } => out.push(*session_id),
            PaneNode::Split { first, second, .. } => {
                first.leaf_sessions(out);
                second.leaf_sessions(out);
            }
        }
    }

    fn retain_sessions(self, valid: &HashSet<SessionId>) -> Option<PaneNode> {
        match self {
            PaneNode::Leaf { session_id, .. } if !valid.contains(&session_id) => None,
            leaf @ PaneNode::Leaf { .. } => Some(leaf),
            PaneNode::Split {
                id,
                split,
                ratio,
                first,
                second,
            } => {
                let first = first.retain_sessions(valid);
                let second = second.retain_sessions(valid);
                match (first, second) {
                    (Some(a), Some(b)) => Some(PaneNode::Split {
                        id,
                        split,
                        ratio,
                        first: Box::new(a),
                        second: Box::new(b),
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }
}

/// Identidade que o workspace já nasce com (nome travado, cor, grupo) em vez de
/// receber por mutações em sequência.
#[derive(Debug, Clone, Default)]
pub struct Tag {
    pub lock_name: bool,
    pub color: Option<String>,
    pub group: Option<String>,
}

/// Aba do workspace Docker antigo (projetos compose), aposentada pela seção
/// Compose da tela de Docker. Só existe para migrar layout salvo: ao carregar,
/// a aba some e quem estava nela cai na seção Compose.
const RETIRED_VIEW_CONTAINERS: &str = "containers";
/// Tela "Quadro de agentes", removida (a seção Agentes da barra lateral e a
/// fila cobrem). Só existe para migrar layout salvo: ao carregar, a aba some,
/// e o workspace que só tinha ela some junto.
const RETIRED_VIEW_AGENT_BOARD: &str = "agent-board";
pub const VIEW_SETTINGS: &str = "settings";
pub const VIEW_WORKSPACE: &str = "workspace";
pub const VIEW_CONNECTIONS: &str = "connections";
pub const VIEW_STATS: &str = "stats";
pub const VIEW_DIFF_PREFIX: &str = "diff:";
/// Painel lateral antigo de túneis SSH: os túneis moram agora na seção Túneis
/// da tela de Serviços. Só existe para migrar layout salvo.
pub const VIEW_TUNNELS_PREFIX: &str = "tunnels:";
/// Tela de Serviços e portas da sessão (portas, processos, túneis).
pub const VIEW_SERVICES_PREFIX: &str = "services:";
pub const VIEW_FILES_PREFIX: &str = "files:";
pub const VIEW_AGENTS_PREFIX: &str = "agents:";
/// Painel Git da sessão (branch, à frente/atrás, alterações, commit).
pub const VIEW_GIT_PREFIX: &str = "git:";
/// Painel Docker da sessão: os containers do alvo dela (local, ou o servidor
/// numa sessão SSH) — por isso é da sessão e morre com ela.
pub const VIEW_DOCKER_PREFIX: &str = "docker:";
/// Painel Histórico da sessão: as execuções gravadas (OSC 633).
pub const VIEW_HISTORY_PREFIX: &str = "history:";
/// A fila de agentes, como painel lateral.
///
/// Único `side_view` **sem sessão**: os outros (`diff:`, `files:`, `agents:`)
/// pertencem a uma sessão e morrem com ela. Este é do workspace inteiro, e a
/// limpeza de layout já o preserva de graça — o filtro usa `is_none_or`, ou
/// seja, view sem sessão sobrevive por desenho.
pub const VIEW_AGENT_QUEUE: &str = "agent-queue";
/// Aba de conteúdo: um arquivo aberto no editor, `editor:<sessão>:<caminho
/// relativo à raiz de arquivos da sessão>`. Pertence à sessão — a raiz, o LSP e
/// o watcher são dela — e morre com ela.
pub const VIEW_EDITOR_PREFIX: &str = "editor:";
/// Aba de conteúdo: logs estruturados de um container, `container-logs:<id>`.
pub const VIEW_CONTAINER_LOGS_PREFIX: &str = "container-logs:";
/// Painel lateral: arquivos de um container (só leitura), `container-files:<id>`.
pub const VIEW_CONTAINER_FILES_PREFIX: &str = "container-files:";
/// Aba de conteúdo: o diff da sessão como aba (não painel), `session-diff:<sessão>`.
/// Prefixo próprio porque `diff:` em aba é a forma antiga, descartada no load.
pub const VIEW_SESSION_DIFF_PREFIX: &str = "session-diff:";
/// Aba de conteúdo: histórico (log + grafo) do repo da sessão, `git-log:<sessão>`.
pub const VIEW_GIT_LOG_PREFIX: &str = "git-log:";
/// Aba de conteúdo: lista de PRs do repo da sessão, `prs:<sessão>`.
pub const VIEW_PR_LIST_PREFIX: &str = "prs:";
/// Aba de conteúdo: um PR do repo da sessão, `pr:<sessão>:<número>`.
pub const VIEW_PR_PREFIX: &str = "pr:";
pub const DOCKER_WORKSPACE_NAME: &str = "Docker";
pub const FALLBACK_WORKSPACE_NAME: &str = "tyba";

const DEFAULT_SIDE_RATIO: f64 = 0.5;
/// Linha do antigo pane de viewer de subagente (A5.3), trocado pela gaveta
/// Fila/Agentes e pelo detalhe na lateral. Layout salvo antes ainda pode
/// trazê-la: ao carregar ela some e o split dela vira o irmão.
const RETIRED_AGENT_VIEWER_ROW: &str = "agent";

pub fn diff_view(session: SessionId) -> String {
    format!("{VIEW_DIFF_PREFIX}{session}")
}

pub fn tunnels_view(session: SessionId) -> String {
    format!("{VIEW_TUNNELS_PREFIX}{session}")
}

pub fn services_view(session: SessionId) -> String {
    format!("{VIEW_SERVICES_PREFIX}{session}")
}

pub fn files_view(session: SessionId) -> String {
    format!("{VIEW_FILES_PREFIX}{session}")
}

pub fn agents_view(session: SessionId) -> String {
    format!("{VIEW_AGENTS_PREFIX}{session}")
}

pub fn git_view(session: SessionId) -> String {
    format!("{VIEW_GIT_PREFIX}{session}")
}

pub fn docker_view(session: SessionId) -> String {
    format!("{VIEW_DOCKER_PREFIX}{session}")
}

pub fn history_view(session: SessionId) -> String {
    format!("{VIEW_HISTORY_PREFIX}{session}")
}

/// Aba só leitura da tela de Arquivos com um arquivo compose de qualquer
/// projeto: `compose-file:<sessão>:<projeto>:<índice>:<nome>`. Não volta no
/// reinício (o projeto é do retrato de containers desta execução).
pub const VIEW_COMPOSE_FILE_PREFIX: &str = "compose-file:";

pub fn compose_file_view(session: SessionId, project: &str, index: usize, name: &str) -> String {
    format!("{VIEW_COMPOSE_FILE_PREFIX}{session}:{project}:{index}:{name}")
}

pub fn editor_view(session: SessionId, rel: &str) -> String {
    format!("{VIEW_EDITOR_PREFIX}{session}:{rel}")
}

/// Sessão dona de uma aba de editor. `None` para qualquer outra view.
pub fn editor_view_session(view: &str) -> Option<SessionId> {
    let rest = view.strip_prefix(VIEW_EDITOR_PREFIX)?;
    let (sid, _) = rest.split_once(':')?;
    Uuid::parse_str(sid).ok()
}

/// Sessão dona de uma aba da tela de Arquivos: editor ou compose só leitura.
pub fn screen_file_session(view: &str) -> Option<SessionId> {
    editor_view_session(view).or_else(|| {
        let rest = view.strip_prefix(VIEW_COMPOSE_FILE_PREFIX)?;
        let (sid, _) = rest.split_once(':')?;
        Uuid::parse_str(sid).ok()
    })
}

/// Sessões cujo detalhe de subagente (`agents:<sessão>`) está EMBAIXO dos
/// panes da aba em que a própria sessão tem pane: painel aberto e não
/// ampliado, a aba ativa do workspace dividida em 2+ panes sem zoom (a conta
/// do `agentsBelow` do webview), e a sessão nessa aba. O painel é do
/// workspace e desce em qualquer aba dividida dele, mas só na aba da sessão
/// a gaveta do rodapé repete a cascata; é ela que recolhe quando a sessão
/// entra aqui.
pub fn agents_panels_below_own_tab(state: &LayoutState) -> HashSet<SessionId> {
    state
        .workspaces
        .iter()
        .filter(|w| !w.side_expanded)
        .filter_map(|w| {
            let session: SessionId = w
                .side_view
                .as_deref()?
                .strip_prefix(VIEW_AGENTS_PREFIX)?
                .parse()
                .ok()?;
            let tab = w.tabs.iter().find(|t| Some(t.id) == w.active_tab)?;
            let root @ PaneNode::Split { .. } = tab.root.as_ref()? else {
                return None;
            };
            let mut panes = Vec::new();
            root.leaf_sessions(&mut panes);
            (tab.zoomed.is_none() && panes.contains(&session)).then_some(session)
        })
        .collect()
}

/// Containers com aba de logs aberta em algum workspace — o que pode ter um
/// `docker logs -f` vivo.
pub fn open_log_containers(state: &LayoutState) -> HashSet<String> {
    let tabs = state
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .filter_map(|t| t.view.as_deref()?.strip_prefix(VIEW_CONTAINER_LOGS_PREFIX));
    // A tela de Docker aberta na seção Logs também segura o seguidor.
    let screens = state
        .workspaces
        .iter()
        .filter(|w| {
            w.side_view
                .as_deref()
                .is_some_and(|v| v.starts_with(VIEW_DOCKER_PREFIX))
        })
        .filter_map(|w| w.screens.docker.following());
    tabs.chain(screens).map(str::to_string).collect()
}

pub fn session_diff_view(session: SessionId) -> String {
    format!("{VIEW_SESSION_DIFF_PREFIX}{session}")
}

pub fn git_log_view(session: SessionId) -> String {
    format!("{VIEW_GIT_LOG_PREFIX}{session}")
}

pub fn pr_list_view(session: SessionId) -> String {
    format!("{VIEW_PR_LIST_PREFIX}{session}")
}

pub fn pr_view(session: SessionId, number: u64) -> String {
    format!("{VIEW_PR_PREFIX}{session}:{number}")
}

fn pr_view_session(view: &str) -> Option<SessionId> {
    let (sid, _) = view.strip_prefix(VIEW_PR_PREFIX)?.split_once(':')?;
    Uuid::parse_str(sid).ok()
}

/// Sessão dona de uma aba de conteúdo (editor, diff, histórico ou PRs da sessão).
pub fn content_view_session(view: &str) -> Option<SessionId> {
    editor_view_session(view)
        .or_else(|| pr_view_session(view))
        .or_else(|| {
            view.strip_prefix(VIEW_SESSION_DIFF_PREFIX)
                .or_else(|| view.strip_prefix(VIEW_GIT_LOG_PREFIX))
                .or_else(|| view.strip_prefix(VIEW_PR_LIST_PREFIX))
                .and_then(|s| Uuid::parse_str(s).ok())
        })
}

fn diff_view_session(view: &str) -> Option<SessionId> {
    view.strip_prefix(VIEW_DIFF_PREFIX)
        .and_then(|s| Uuid::parse_str(s).ok())
}

fn side_view_session(view: &str) -> Option<SessionId> {
    view.strip_prefix(VIEW_DIFF_PREFIX)
        .or_else(|| view.strip_prefix(VIEW_TUNNELS_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_FILES_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_AGENTS_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_GIT_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_DOCKER_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_HISTORY_PREFIX))
        .or_else(|| view.strip_prefix(VIEW_SERVICES_PREFIX))
        .and_then(|s| Uuid::parse_str(s).ok())
}

#[derive(Debug, Clone, Serialize)]
pub struct Tab {
    pub id: TabId,
    pub title: Option<String>,
    pub view: Option<String>,
    pub active_pane: Option<PaneId>,
    pub root: Option<PaneNode>,
    /// O pane maximizado na aba (`tyba zoom`): ocupa a aba inteira, sem
    /// mexer nos ratios guardados. Sempre o `active_pane`; sair dele (foco
    /// em outro pane, split, fechar) desfaz o zoom (`arrange::normalize_zoom`).
    pub zoomed: Option<PaneId>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceKind {
    User,
    Docker,
}

impl WorkspaceKind {
    fn as_str(self) -> &'static str {
        match self {
            WorkspaceKind::User => "user",
            WorkspaceKind::Docker => "docker",
        }
    }

    fn parse(s: Option<&str>) -> Self {
        match s {
            Some("docker") => WorkspaceKind::Docker,
            _ => WorkspaceKind::User,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    /// true = o dono nomeou de propósito (rename); false = nome automático,
    /// a UI pode exibir o cwd vivo no lugar.
    pub name_locked: bool,
    pub repo_root: Option<String>,
    pub color: Option<String>,
    pub group: Option<String>,
    pub kind: WorkspaceKind,
    pub launch_config_id: Option<Uuid>,
    pub active_tab: Option<TabId>,
    pub tabs: Vec<Tab>,
    /// Painel lateral do workspace (ex.: "diff:<session>") — vive AO LADO
    /// da coluna de tabs, não dentro de um tab.
    pub side_view: Option<String>,
    pub side_ratio: f64,
    pub side_expanded: bool,
    /// Abas usadas antes da ativa, da mais antiga para a mais recente — o
    /// "voltar" (⌘[) e o destino de fechar a ativa. Memória de uso, não
    /// persiste (ver [`history`]).
    #[serde(skip)]
    pub history: Vec<TabId>,
    /// Telas cheias de Arquivos e Docker: abas internas, seleção. Vai no
    /// evento; a de Arquivos persiste à parte (`KEY_FILE_SCREENS`), a de
    /// Docker não.
    pub screens: screens::Screens,
    pub created_at: DateTime<Utc>,
}

/// Onde [`LayoutManager::place_unfocused`] põe a sessão: ao lado de um
/// pane, ou numa aba nova (da sessão dada, ou da ativa).
#[derive(Debug, Clone, Copy)]
pub enum Placement {
    Split(PaneId, SplitKind),
    Tab(Option<WorkspaceId>),
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutState {
    pub workspaces: Vec<Workspace>,
    pub active_workspace: Option<WorkspaceId>,
}

/// Uma janela na lista ("Mover para janela", o diálogo de fechar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowSummary {
    pub id: String,
    pub name: String,
    /// Quantas sessões ela tem.
    pub sessions: usize,
}

/// As janelas como a janela `id` as vê (item 21): o evento
/// [`EVENT_WINDOWS_CHANGED`] e o `windows_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowsView {
    /// O label desta janela.
    pub id: String,
    /// O nome desta janela; `None` se ela não está na conta (o splash).
    pub name: Option<String>,
    /// O nome vai no cabeçalho: só com 2+ janelas (Q2).
    pub show_name: bool,
    /// As sessões que a lateral desta janela lista, na ordem da lateral.
    /// Com [`SEPARATE_WINDOWS`] desligada, todas.
    pub sessions: Vec<WorkspaceId>,
    /// Todas as janelas, na ordem em que abriram.
    pub windows: Vec<WindowSummary>,
    /// O label da janela dona de cada sessão (a seção Agentes, global,
    /// mostra o nome).
    pub owners: std::collections::BTreeMap<WorkspaceId, String>,
    /// [`SEPARATE_WINDOWS`].
    pub separate: bool,
}

#[derive(Debug, Clone)]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    pub name_locked: Option<i64>,
    pub repo_root: Option<String>,
    pub color: Option<String>,
    pub group_name: Option<String>,
    pub kind: Option<String>,
    pub launch_config_id: Option<String>,
    pub position: i64,
    pub active_tab: Option<String>,
    pub side_view: Option<String>,
    pub side_ratio: Option<f64>,
    pub side_expanded: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct TabRow {
    pub id: String,
    pub workspace_id: Option<String>,
    pub title: Option<String>,
    pub view: Option<String>,
    pub position: i64,
    pub active_pane: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct PaneRow {
    pub id: String,
    pub tab_id: String,
    pub parent_id: Option<String>,
    pub split: Option<String>,
    pub ratio: Option<f64>,
    pub position: Option<i64>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LayoutRows {
    pub workspaces: Vec<WorkspaceRow>,
    pub tabs: Vec<TabRow>,
    pub panes: Vec<PaneRow>,
}

/// O que é só do app, ao lado do layout do registro: as telas cheias de cada
/// workspace, o "voltar o foco" e a régua do zoom. Muda junto com o layout,
/// sempre por [`LayoutManager::mutate`].
#[derive(Clone, Default)]
struct Extras {
    /// Telas cheias de Arquivos e Docker por workspace. A de Arquivos persiste
    /// à parte (`KEY_FILE_SCREENS`), a de Docker não.
    screens: HashMap<WorkspaceId, screens::Screens>,
    /// Panes focados antes do atual, do mais antigo ao mais recente: o
    /// "voltar o foco" ([`LayoutManager::focus_back`]). Memória de uso, não
    /// persiste, como o histórico de abas.
    focus_history: Vec<PaneId>,
    /// O pane com foco na última mutação: a régua para ver, a cada mutação,
    /// se o foco mudou (e registrar no histórico), venha a mudança de onde
    /// vier (split, fechar, trocar de aba, swap…).
    last_focused: Option<PaneId>,
    /// As folhas de cada aba com zoom no momento do zoom: se o conjunto muda
    /// (pane entrou ou saiu), o zoom cai.
    zoom_leaves: HashMap<TabId, Vec<PaneId>>,
    /// Os workspaces que estiveram no layout desta execução. A gravação das
    /// telas de Arquivos só descarta a entrada de quem passou por aqui e
    /// saiu (fechado); a de quem esta execução nunca viu fica — é de um
    /// workspace que só o registro do daemon tem, e uma execução com a
    /// cópia antiga do SQLite não pode apagá-la (gate da S2b-1).
    known: HashSet<WorkspaceId>,
    /// Os workspaces que chegaram pela releitura do registro (outra
    /// instância os criou) e cujas telas esta execução nunca teve: a
    /// gravação das telas de Arquivos não escreve a entrada deles — a que
    /// está gravada é da instância dona (gate da S2b-2a). Sai daqui quando
    /// esta execução mexe nas telas deles ou quando eles saem do layout.
    foreign: HashSet<WorkspaceId>,
    /// As mutações da memória que não chegaram ao destino, na ordem: o
    /// arrasto em curso (sem `commit`), a gravação que falhou ou a que está
    /// saindo. Com alguma aqui, a releitura do registro não sobrescreve a
    /// tela (gate da S2b-2a); com o registro do daemon, a próxima gravação
    /// as manda como `Change` — ou refeitas em cima da versão nova que
    /// chegou de fora (S2b-2b).
    pending: Vec<Pending>,
    /// Quantas do começo de `pending` uma gravação em curso está levando:
    /// essas não são juntadas com a seguinte.
    in_flight: usize,
}

/// Uma mutação local ainda não gravada: a [`tyba_registry::Change`] que a
/// descreve, ou `None` (só a troca inteira a leva — criar sessão, aba ou
/// split, em que o daemon gera os ids; e o que é só do app).
type Pending = Option<tyba_registry::Change>;

/// Mais que isto à espera (o daemon fora por muito tempo) vira uma troca
/// inteira só.
const MAX_PENDING: usize = 256;

impl Extras {
    /// A memória tem mudança que não chegou ao destino.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    fn unsaved(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Mais uma mutação à espera. A que só ajusta o mesmo valor da anterior
    /// (o arrasto do divisor, a proporção do painel) toma o lugar dela, se
    /// a anterior não está saindo agora.
    fn record(&mut self, next: Pending) {
        use tyba_registry::Change as C;
        let fresh = self.pending.len() > self.in_flight;
        if let (Some(new), Some(Some(last)), true) = (&next, self.pending.last(), fresh) {
            let same_slot = match (last, new) {
                (C::SetSplitRatio { split: a, .. }, C::SetSplitRatio { split: b, .. }) => a == b,
                (C::SetPaneShare { pane: a, .. }, C::SetPaneShare { pane: b, .. }) => a == b,
                (C::SetSidePanel { session: a, .. }, C::SetSidePanel { session: b, .. }) => a == b,
                (C::RenameSession { session: a, .. }, C::RenameSession { session: b, .. }) => {
                    a == b
                }
                _ => false,
            };
            if same_slot {
                if let Some(slot) = self.pending.last_mut() {
                    *slot = next;
                }
                return;
            }
        }
        if self.pending.len() >= MAX_PENDING {
            self.pending.truncate(self.in_flight);
            self.pending.push(None);
            return;
        }
        self.pending.push(next);
    }

    /// As `count` primeiras chegaram ao destino.
    fn settle(&mut self, count: usize) {
        let count = count.min(self.pending.len());
        self.pending.drain(..count);
        self.in_flight = self.in_flight.saturating_sub(count);
    }
}

/// Sessão em foco no workspace: a do pane ativo — ou, numa aba de editor, a
/// dona do arquivo (o diff e o painel de arquivos daquela sessão continuam
/// valendo).
fn focused_session(ws: &tyba_registry::Session) -> Option<SessionId> {
    let tab = ws.tabs.iter().find(|t| Some(t.id) == ws.active_tab)?;
    if let Some(view) = tab.view.as_deref() {
        return content_view_session(view);
    }
    tab.root.as_ref()?.leaf_pty(tab.active_pane?)
}

/// O painel de diff mostra staged/unstaged do repo da SESSÃO — aberto com o
/// foco em outra sessão, induz stage/descarte no repo errado. Toda mutação
/// que muda o foco varre os workspaces e fecha o painel que ficou órfão.
fn drop_stale_diff_views(layout: &mut Layout) {
    for ws in layout.sessions.iter_mut() {
        let Some(target) = ws.side_view.as_deref().and_then(diff_view_session) else {
            continue;
        };
        if focused_session(ws) != Some(target) {
            ws.side_view = None;
            ws.side_expanded = false;
        }
    }
}

fn session_ids(layout: &Layout) -> Vec<WorkspaceId> {
    layout.sessions.iter().map(|s| s.id).collect()
}

/// `f` (uma mutação) com a regra das janelas (S3, gate da S3a): a ativação
/// que o registro faz de efeito colateral nunca muda a sessão de outra
/// janela. Ver [`windows::Windows::settle`].
fn settle_windows<R>(
    windows: &mut windows::Windows,
    layout: &mut Layout,
    f: impl FnOnce(&mut Layout) -> Result<R, LayoutError>,
) -> Result<R, LayoutError> {
    windows.sync(&session_ids(layout));
    let before = layout.active_session;
    let out = f(layout)?;
    layout.active_session = windows.settle(
        windows::origin().as_deref(),
        before,
        layout.active_session,
        &session_ids(layout),
    );
    Ok(out)
}

/// A [`WindowsView`] da janela `label`.
fn windows_view_of(windows: &windows::Windows, label: &str, ids: &[WorkspaceId]) -> WindowsView {
    let list: Vec<WindowSummary> = windows
        .owners
        .windows()
        .iter()
        .map(|w| WindowSummary {
            id: w.id.clone(),
            name: w.name.clone(),
            sessions: windows.owners.sessions_of(&w.id, ids).len(),
        })
        .collect();
    let name = windows.owners.window(label).map(|w| w.name.clone());
    let sessions = if windows.separate && name.is_some() {
        windows.owners.sessions_of(label, ids)
    } else {
        ids.to_vec()
    };
    WindowsView {
        id: label.to_string(),
        show_name: list.len() > 1,
        name,
        sessions,
        windows: list,
        owners: windows
            .owners
            .owners()
            .iter()
            .map(|(s, w)| (*s, w.clone()))
            .collect(),
        separate: windows.separate,
    }
}

/// Depois de o dono de uma sessão mudar (movida, janela fechada): a janela
/// da vez só mostra sessão dela. Devolve se o layout mudou.
fn confine_current(windows: &windows::Windows, layout: &mut Layout) -> bool {
    if !windows.separate {
        return false;
    }
    let Some(current) = windows.current() else {
        return false;
    };
    let want = windows.active_of(current, layout.active_session);
    if want == layout.active_session {
        return false;
    }
    layout.active_session = want;
    true
}

/// A releitura do registro nunca muda o foco desta janela (gate da
/// S2b-2a): workspace, aba e pane ativos de `old` ficam em `next` enquanto
/// existem. Se o pane focado sumiu (outro cliente o fechou), a aba fica sem
/// pane ativo; se a aba ou o workspace ativo sumiu, o que fica no lugar
/// também vem sem pane ativo. Nenhum terminal ganha o teclado sozinho no
/// meio da digitação: o dono clica. Fora do que tem o foco, vale o que veio
/// do registro.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn keep_focus(next: &mut Layout, old: &Layout) {
    let focused = old.focused_pane();
    let exists =
        |next: &Layout, id: Option<WorkspaceId>| id.is_some_and(|id| next.session(id).is_some());
    if exists(next, old.active_session) {
        next.active_session = old.active_session;
    } else if let Some(gone) = old.active_session {
        // A sessão da janela da vez sumiu: a vizinha, a mesma regra das
        // outras janelas (gate da S3a).
        next.active_session = windows::neighbor(&session_ids(old), gone, &session_ids(next));
    } else if !exists(next, next.active_session) {
        next.active_session = next.sessions.first().map(|s| s.id);
    }
    for ws in next.sessions.iter_mut() {
        let Some(before) = old.session(ws.id) else {
            continue;
        };
        if before
            .active_tab
            .is_some_and(|id| ws.tabs.iter().any(|t| t.id == id))
        {
            ws.active_tab = before.active_tab;
        }
        for tab in ws.tabs.iter_mut() {
            let Some(was) = before.tabs.iter().find(|t| t.id == tab.id) else {
                continue;
            };
            let alive = |p: &PaneId| tab.root.as_ref().is_some_and(|r| r.is_leaf(*p));
            if was.active_pane.is_some_and(|p| alive(&p)) {
                tab.active_pane = was.active_pane;
            }
        }
    }
    // Se o pane com o teclado agora seria outro (o focado sumiu, ou a aba
    // ou o workspace dele), nenhum fica com o teclado.
    if next.focused_pane().is_some_and(|now| Some(now) != focused) {
        let place = next
            .active_session
            .and_then(|id| next.sessions.iter().position(|s| s.id == id));
        if let Some(ws) = place.map(|i| &mut next.sessions[i]) {
            let active = ws.active_tab;
            if let Some(tab) = ws.tabs.iter_mut().find(|t| Some(t.id) == active) {
                tab.active_pane = None;
            }
        }
    }
}

/// O painel lateral do workspace como `Change` (S2b-2b).
fn side_panel_change(layout: &Layout, workspace: WorkspaceId) -> Option<tyba_registry::Change> {
    layout
        .session(workspace)
        .map(|s| tyba_registry::Change::SetSidePanel {
            session: workspace,
            side_view: s.side_view.clone(),
            side_ratio: s.side_ratio,
            side_expanded: s.side_expanded,
        })
}

/// A `Change` que sai do processo, com o texto redigido como o layout que
/// vai ao destino (princípio 10: a redação completa é do app).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn redact_change(change: &tyba_registry::Change) -> tyba_registry::Change {
    use tyba_registry::Change as C;
    let redact = |s: &str| crate::session::redact::redact(s).into_owned();
    let mut change = change.clone();
    match &mut change {
        C::CreateSession { label, .. }
        | C::RenameSession { label, .. }
        | C::OpenViewSession { label, .. } => *label = redact(label),
        _ => {}
    }
    change
}

/// O layout que vem do daemon é entrada não confiável: teto de
/// profundidade e a validação do crate.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn checked(layout: &Layout) -> Result<(), String> {
    let depth = layout.max_pane_depth();
    if depth > tyba_registry::tree::MAX_PANE_DEPTH {
        return Err(RegistryError::TreeTooDeep(depth).public_message());
    }
    layout.validate().map_err(|e| e.public_message())
}

fn session_mut(
    layout: &mut Layout,
    id: WorkspaceId,
) -> Result<&mut tyba_registry::Session, LayoutError> {
    layout
        .sessions
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or(LayoutError::WorkspaceNotFound(id))
}

/// O layout do app: a árvore sessão → aba → pane vive no
/// [`tyba_registry::Registry`] (que grava no SQLite de sempre, com nome de
/// workspace e título de aba redigidos); em volta dela fica o que é só do app
/// — painel de diff órfão, zoom, telas cheias, abas aposentadas, workspace
/// Docker, o boot com as migrações e os painéis (`view`/`side_view`).
pub struct LayoutManager {
    store: Arc<Store>,
    registry: Registry,
    /// Para onde o `registry` grava: o SQLite, ou o registro do daemon (S2b,
    /// [`Self::attach_daemon_registry`]).
    target: Arc<target::Target>,
    /// Tomado SEMPRE antes do lock do registro (que o `update` toma por
    /// dentro): toda escrita no registro acontece com este lock de escrita, e
    /// quem lê os dois recebe um par coerente.
    extras: RwLock<Extras>,
    /// As sessões que este app tem (o `known` dos avisos), para a releitura
    /// que não vem do aviso: a volta do daemon e a mudança refeita em cima
    /// da versão nova (S2b-2b).
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    known: RwLock<Option<KnownSessions>>,
    /// Quem avisa o dono do que aconteceu com o layout salvo (o daemon
    /// caiu, voltou com outro layout, a tela venceu uma disputa).
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    notice: RwLock<Option<Notice>>,
    /// A sessão ativa de cada janela (S3). Tomado antes do lock do registro
    /// (nunca o contrário) e nunca durante uma gravação.
    windows: Mutex<windows::Windows>,
    /// A gravação no daemon em segundo plano (S3b,
    /// [`Self::write_in_background`]): ligada, o comando de layout volta (e
    /// emite) sem esperar a resposta do daemon.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    background: Background,
    /// Quem recebe a conexão nova quando o daemon cai e volta (S3b: o
    /// `PtyPool`, para os PTYs seguintes nascerem no daemon novo).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    reconnected: RwLock<Option<Reconnected>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
type Reconnected = Box<dyn Fn(&Arc<crate::daemon::client::DaemonClient>) + Send + Sync>;

/// Os pedidos de gravação à thread de segundo plano (S3b): `asked` conta os
/// pedidos, `done` até qual deles a thread já gravou.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
struct Background {
    writes: Mutex<Writes>,
    wake: parking_lot::Condvar,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
struct Writes {
    on: bool,
    asked: u64,
    done: u64,
}

/// O evento com o aviso ao dono sobre o layout salvo no daemon (S2b-2b):
/// o texto pronto, em pt-BR, para o toast.
pub const EVENT_REGISTRY_NOTICE: &str = "layout://registry-notice";

type KnownSessions = Arc<dyn Fn() -> HashSet<SessionId> + Send + Sync>;
type Notice = Box<dyn Fn(&str) + Send + Sync>;

/// O daemon caiu no meio de uma gravação (S2b-2b).
pub const NOTICE_DAEMON_DOWN: &str = "O daemon de sessões parou de responder. O layout continua na tela e volta a ser gravado quando ele voltar.";
/// O daemon voltou com o layout salvo diferente do que a tela gravou por
/// último, e as mudanças à espera não couberam por cima dele. Não se sabe
/// quem mudou: outro cliente, ou a última gravação desta tela que entrou sem
/// resposta.
pub const NOTICE_REGISTRY_WON: &str = "O daemon de sessões voltou com um layout salvo diferente do desta tela, e as mudanças feitas com ele fora não couberam nele. A tela passou a mostrar o salvo.";
/// A mudança de fora e a desta tela não se juntaram.
pub const NOTICE_SCREEN_WON: &str =
    "O layout salvo mudou enquanto esta janela tinha mudanças não gravadas; ficou o desta tela.";
/// O daemon voltou com o registro recriado (vazio): a tela vence e é
/// gravada como migração (gate da S2b-2b).
pub const NOTICE_REGISTRY_EMPTY: &str =
    "O daemon de sessões voltou com o layout salvo vazio. Ficou o desta tela, gravado de novo.";
/// O daemon recusou uma mudança da fila.
pub const NOTICE_CHANGE_REFUSED: &str =
    "O daemon de sessões recusou uma mudança no layout; ela foi desfeita na tela.";

pub type SharedLayout = Arc<LayoutManager>;

impl LayoutManager {
    pub fn new(store: Arc<Store>) -> Self {
        let target = Arc::new(target::Target::default());
        let storage = target::Routed {
            sqlite: sqlite::SqliteStorage::new(Arc::clone(&store)),
            target: Arc::clone(&target),
        };
        // Princípio 10: nome de workspace e título de aba podem trazer
        // segredo (colado no rename, OSC 0/2) e só saem para o disco redigidos.
        let redact: tyba_registry::Redact =
            Box::new(|s| crate::session::redact::redact(s).into_owned());
        Self {
            // Começa vazio: quem enche é o `load_remapped` do boot.
            registry: Registry::new(Layout::default(), Box::new(storage), redact),
            store,
            target,
            extras: RwLock::new(Extras::default()),
            known: RwLock::new(None),
            notice: RwLock::new(None),
            windows: Mutex::new(windows::Windows::default()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            background: Background::default(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            reconnected: RwLock::new(None),
        }
    }

    /// Quem avisa o dono (no app, um toast) do que aconteceu com o layout
    /// salvo no daemon (S2b-2b).
    pub fn on_registry_notice(&self, notice: impl Fn(&str) + Send + Sync + 'static) {
        *self.notice.write() = Some(Box::new(notice));
    }

    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    fn notify(&self, message: &str) {
        eprintln!("[tyba] {message}");
        if let Some(notice) = self.notice.read().as_ref() {
            notice(message);
        }
    }

    /// S2b, com `[experimental] sessions_in_daemon`: daqui em diante o layout
    /// grava no registro do daemon local, e não mais no SQLite (que fica como
    /// estava: a cópia legada, lida só quando o daemon falta). Chamado no
    /// boot, antes do [`Self::load_remapped_from`]. Devolve o layout do
    /// registro para o boot ler; `None` com o registro nunca gravado: o boot
    /// lê o SQLite e a primeira gravação é a migração. Erro (daemon sem
    /// registro, remoto, sem resposta): nada muda, o layout segue no SQLite.
    ///
    /// `trusted`: o boot confia no que leu (o banco é o do disco e as sessões
    /// dele foram lidas — a mesma régua do `kill_orphan_ptys`). Sem isso o
    /// registro nem é tocado: a migração levaria um layout vazio e a poda
    /// do boot apagaria as abas de lá (gate da S2b-1). A execução fica no
    /// SQLite, como antes da flag.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn attach_daemon_registry(
        &self,
        client: Arc<crate::daemon::client::DaemonClient>,
        trusted: bool,
    ) -> Result<Option<Layout>, String> {
        use crate::daemon::client::RegistryBase;
        if !trusted {
            return Err("o boot não confia no banco de sessões que leu".into());
        }
        if client.is_remote() {
            return Err("o registro de sessões só vale no daemon local".into());
        }
        let (version, layout) = client.registry_get()?;
        let (base, from) = if version.generation == 0 {
            (RegistryBase::Migrate, None)
        } else {
            (RegistryBase::Version(version), Some(layout))
        };
        self.target.attach(Arc::new(target::DaemonRegistry::new(
            client,
            base,
            from.clone(),
        )?));
        Ok(from)
    }

    /// Como reabrir a conexão com o daemon local quando ele cai e volta
    /// (S2b-2b; no app, o `connect_or_start`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn reconnect_daemon_registry_with(&self, reconnect: target::Reconnect) {
        if let Some(daemon) = self.target.daemon() {
            daemon.set_reconnect(reconnect);
        }
    }

    /// Quem recebe a conexão nova com o daemon que voltou (S3b; no app, o
    /// `PtyPool`): chamado na volta do daemon, quando o registro troca de
    /// cliente.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn on_daemon_reconnected(
        &self,
        reconnected: impl Fn(&Arc<crate::daemon::client::DaemonClient>) + Send + Sync + 'static,
    ) {
        *self.reconnected.write() = Some(Box::new(reconnected));
    }

    /// S3b: daqui em diante a gravação no registro do daemon sai numa
    /// thread própria, e o comando de layout volta (e emite o layout) sem
    /// esperar a resposta do daemon. A ordem e as regras são as do
    /// [`Self::flush`] (uma gravação por vez, a fila, o rebase, os avisos):
    /// cada pedido acorda a thread, que grava a fila inteira de uma vez.
    /// `changed`: a gravação mudou a tela (a `Change` recusada desfeita, a
    /// mudança de fora trazida no rebase) — quem chama emite o layout.
    /// Acaba quando o `LayoutManager` some.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn write_in_background(self: &Arc<Self>, changed: impl Fn() + Send + 'static) {
        let me = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("tyba-layout-registry-write".into())
            .spawn(move || loop {
                let Some(me) = me.upgrade() else {
                    return;
                };
                let asked = {
                    let mut writes = me.background.writes.lock();
                    if writes.asked == writes.done {
                        // Acorda de tempos em tempos para sair quando o
                        // `LayoutManager` some.
                        me.background
                            .wake
                            .wait_for(&mut writes, std::time::Duration::from_secs(1));
                    }
                    writes.asked
                };
                if asked != me.background.writes.lock().done {
                    let before = me.registry.snapshot().0;
                    me.flush_logged();
                    if me.registry.snapshot().0 != before {
                        changed();
                    }
                    let mut writes = me.background.writes.lock();
                    writes.done = asked;
                    me.background.wake.notify_all();
                }
            });
        // Sem a thread, a gravação segue síncrona (como antes da S3b): nunca
        // uma fila que ninguém grava (gate da S3b).
        match spawned {
            Ok(_) => self.background.writes.lock().on = true,
            Err(e) => eprintln!(
                "[tyba] gravação do layout em segundo plano não abriu ({e}); segue síncrona"
            ),
        }
    }

    /// Grava agora o que ainda está à espera, esperando a gravação em curso
    /// (o ⌘Q: a thread de segundo plano não sobrevive ao processo).
    pub fn flush_now(&self) {
        // Daemon já fora (inclusive a gravação em curso, que esperamos aqui,
        // acabou de achá-lo fora): nada a ganhar, e cada tentativa esperaria
        // o prazo inteiro do cliente com o ⌘Q parado (gate da S3b).
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(daemon) = self.target.daemon() {
            let _writer = daemon.writer();
            if daemon.is_down() {
                return;
            }
        }
        self.flush_logged();
    }

    /// Espera a thread de segundo plano gravar todos os pedidos feitos até
    /// aqui (os testes).
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn wait_written(&self) {
        let mut writes = self.background.writes.lock();
        let asked = writes.asked;
        while writes.done < asked {
            self.background.wake.wait(&mut writes);
        }
    }

    /// S2b-2: relê o registro do daemon e põe na tela o que outro cliente
    /// (outra instância, a CLI) mudou. `told` é a versão do aviso: se não é
    /// mais nova que a que a tela tem (a gravação deste próprio app, ou um
    /// aviso atrasado), nada a fazer — nem o `Get`. `known`: as sessões que
    /// este app tem. `true` quando a tela mudou. As regras estão em
    /// [`Self::apply_registry`].
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn refresh_from_daemon_registry(
        &self,
        told: Option<crate::daemon::protocol::RegistryVersion>,
        known: &HashSet<SessionId>,
    ) -> Result<bool, String> {
        match self.fetch_registry(told)? {
            Some(fetched) => {
                // Depois da gravação em curso: a releitura nunca troca a
                // base no meio de uma.
                let daemon = Arc::clone(&fetched.daemon);
                let _writer = daemon.writer();
                if fetched.version.generation == 0 {
                    self.screen_over_empty(&daemon)?;
                    return Ok(false);
                }
                self.apply_registry(fetched, known)
            }
            None => Ok(false),
        }
    }

    /// A metade de fora do lock da releitura: o `Get` e a lista de PTYs que
    /// o daemon segura. O layout que vem do daemon é entrada não confiável:
    /// passa pelo teto de profundidade e pela validação do crate aqui, e
    /// pelas linhas e poda do boot no [`Self::apply_registry`].
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn fetch_registry(
        &self,
        told: Option<crate::daemon::protocol::RegistryVersion>,
    ) -> Result<Option<target::Fetched>, String> {
        use crate::daemon::client::RegistryBase;
        let Some(daemon) = self.target.daemon() else {
            return Ok(None);
        };
        let seen = daemon.base();
        if told.is_some_and(|v| !target::is_news(v, seen)) {
            return Ok(None);
        }
        let (version, layout) = daemon.reread().map_err(|e| e.to_string())?;
        if RegistryBase::Version(version) == seen {
            return Ok(None);
        }
        checked(&layout)?;
        // Os PTYs que o daemon segura, de qualquer instância: pane de um
        // deles nunca é podado (gate da S2b-2a).
        let held = daemon.client().list()?.into_iter().map(|p| p.id).collect();
        Ok(Some(target::Fetched {
            daemon,
            seen,
            version,
            layout,
            held,
        }))
    }

    /// Grava no registro do daemon as mutações à espera, FORA do lock do
    /// layout (S2b-2b): uma gravação por vez (a trava do `writer`), e a tela
    /// segue lendo e mudando na memória enquanto o daemon responde.
    ///
    /// - **`Change` quando é exata.** Se as mutações à espera, aplicadas à
    ///   base, dão exatamente a tela, vão como `Change` em cima da versão da
    ///   base; senão (ids que o daemon geraria, ajustes do app, mutação sem
    ///   `Change`), a troca inteira.
    /// - **`Stale` resolve.** Outro cliente gravou no meio: relê e refaz as
    ///   mutações em cima da versão nova (as `Change`); o que não dá para
    ///   refazer vai inteiro — a tela vence e o dono é avisado.
    /// - **Queda não relê.** Sem daemon, o erro volta (a mudança fica na
    ///   tela, à espera) e o dono é avisado uma vez; a volta é do
    ///   [`Self::recover_daemon_registry`].
    /// - **Recusa não trava a fila (gate da S2b-2b).** A `Change` recusada
    ///   sai da cabeça da fila, a tela volta ao registro para ela (as
    ///   seguintes são refeitas por cima) e o dono é avisado.
    /// - **Registro recriado não entra por cima da tela.** A releitura que
    ///   acha o registro vazio grava a tela como migração.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn flush(&self) -> Result<(), LayoutError> {
        use crate::daemon::client::RegistryBase;
        use target::WriteError;
        let Some(daemon) = self.target.daemon() else {
            return Ok(());
        };
        let _writer = daemon.writer();
        let mut reread = false;
        loop {
            let (pending, screen) = {
                let mut extras = self.extras.write();
                if extras.pending.is_empty() {
                    return Ok(());
                }
                extras.in_flight = extras.pending.len();
                let pending: Vec<Pending> = extras
                    .pending
                    .iter()
                    .map(|c| c.as_ref().map(redact_change))
                    .collect();
                (pending, self.registry.snapshot_redacted().1)
            };
            let sent = self.flush_once(&daemon, &pending, &screen);
            self.extras.write().in_flight = 0;
            let why = match sent {
                Ok(()) => {
                    daemon.mark_up();
                    return Ok(());
                }
                Err(WriteError::Conflict(why)) if !reread => why,
                Err(WriteError::RefusedChange(why)) => {
                    eprintln!(
                        "[tyba] o registro do daemon recusou uma mudança ({why}); desfeita na tela"
                    );
                    let rest = {
                        let mut extras = self.extras.write();
                        extras.settle(1);
                        extras.pending.len()
                    };
                    self.notify(NOTICE_CHANGE_REFUSED);
                    let synced = daemon.synced();
                    if rest == 0 {
                        if let (RegistryBase::Version(version), Some(layout)) =
                            (synced.base, synced.layout)
                        {
                            self.adopt(&daemon, version, layout);
                        }
                        return Ok(());
                    }
                    // As seguintes são refeitas em cima do registro, que não
                    // tem a recusada; o resultado volta à tela.
                    daemon.set_synced(synced.base, synced.layout, true);
                    continue;
                }
                Err(WriteError::Down(why)) => {
                    if daemon.mark_down() {
                        self.notify(NOTICE_DAEMON_DOWN);
                    }
                    return Err(LayoutError::Registry(format!("registro do daemon: {why}")));
                }
                Err(e) => return Err(LayoutError::Registry(format!("registro do daemon: {e}"))),
            };
            // Outro cliente gravou no meio: a versão nova vira a base, e a
            // volta seguinte refaz as mutações em cima dela.
            reread = true;
            eprintln!("[tyba] registro do daemon mudou por fora ({why}); refazendo em cima");
            let (version, layout) = daemon
                .reread()
                .map_err(|e| LayoutError::Registry(format!("registro do daemon: {e}")))?;
            checked(&layout).map_err(LayoutError::Registry)?;
            if version.generation == 0 {
                return self
                    .screen_over_empty(&daemon)
                    .map_err(LayoutError::Registry);
            }
            daemon.set_synced(RegistryBase::Version(version), Some(layout), true);
        }
    }

    /// O registro do daemon recriado (vazio: `generation == 0`, inclusive
    /// pelo procedimento de recuperação de mover o `registry.json`) nunca
    /// entra por cima da tela (gate da S2b-2b): a tela é gravada como
    /// migração, como no boot, e o dono é avisado. Com a trava do `writer`
    /// na mão.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn screen_over_empty(&self, daemon: &target::DaemonRegistry) -> Result<(), String> {
        use crate::daemon::client::RegistryBase;
        let (count, screen) = {
            let extras = self.extras.read();
            (extras.pending.len(), self.registry.snapshot_redacted().1)
        };
        let version = daemon
            .replace(&screen, RegistryBase::Migrate)
            .map_err(|e| format!("registro do daemon: {e}"))?;
        daemon.set_synced(RegistryBase::Version(version), Some(screen), false);
        self.extras.write().settle(count);
        self.notify(NOTICE_REGISTRY_EMPTY);
        Ok(())
    }

    /// Uma volta do [`Self::flush`]: manda e acerta a base e as mutações à
    /// espera que chegaram.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn flush_once(
        &self,
        daemon: &Arc<target::DaemonRegistry>,
        pending: &[Pending],
        screen: &Layout,
    ) -> Result<(), target::WriteError> {
        use crate::daemon::client::RegistryBase;
        let synced = daemon.synced();
        let RegistryBase::Version(base) = synced.base else {
            // A migração do boot que não saiu: só a troca inteira.
            let version = daemon.replace(screen, synced.base)?;
            daemon.set_synced(RegistryBase::Version(version), Some(screen.clone()), false);
            self.extras.write().settle(pending.len());
            return Ok(());
        };
        if let Some(changes) = target::exact(synced.layout.as_ref(), pending, screen) {
            self.send_changes(
                daemon,
                base,
                synced.layout.unwrap_or_default(),
                &changes,
                false,
            )?;
            return Ok(());
        }
        // A tela não tem o que chegou de fora: refaz em cima e traz o
        // resultado para a tela.
        let rebased = match (&synced.layout, synced.behind) {
            (Some(layout), true) => target::replay(layout, pending),
            _ => None,
        };
        if let (Some(merged), Some(layout)) = (rebased, synced.layout.clone()) {
            let changes: Vec<_> = pending.iter().flatten().cloned().collect();
            let version = self.send_changes(daemon, base, layout, &changes, true)?;
            self.adopt(daemon, version, merged);
            return Ok(());
        }
        let version = daemon.replace(screen, RegistryBase::Version(base))?;
        daemon.set_synced(RegistryBase::Version(version), Some(screen.clone()), false);
        self.extras.write().settle(pending.len());
        if synced.behind {
            self.notify(NOTICE_SCREEN_WON);
        }
        Ok(())
    }

    /// Manda as `changes`, uma por vez, cada uma em cima da versão da
    /// anterior; cada uma que entra sai da espera e vira a base. Devolve a
    /// última versão.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn send_changes(
        &self,
        daemon: &target::DaemonRegistry,
        mut expect: crate::daemon::protocol::RegistryVersion,
        mut layout: Layout,
        changes: &[tyba_registry::Change],
        behind: bool,
    ) -> Result<crate::daemon::protocol::RegistryVersion, target::WriteError> {
        use crate::daemon::client::RegistryBase;
        for change in changes {
            let version = daemon.change(change, expect).map_err(|e| match e {
                target::WriteError::Refused(why) => target::WriteError::RefusedChange(why),
                e => e,
            })?;
            let _ = layout.apply(change.clone());
            daemon.set_synced(RegistryBase::Version(version), Some(layout.clone()), behind);
            self.extras.write().settle(1);
            expect = version;
        }
        Ok(expect)
    }

    /// Traz para a tela o layout do registro em `version` (a mudança local
    /// refeita em cima da de fora, ou o registro que venceu na volta do
    /// daemon), pelas regras da releitura.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn adopt(
        &self,
        daemon: &Arc<target::DaemonRegistry>,
        version: crate::daemon::protocol::RegistryVersion,
        layout: Layout,
    ) -> bool {
        let held = match daemon.client().list() {
            Ok(list) => list.into_iter().map(|p| p.id).collect(),
            Err(e) => {
                eprintln!("[tyba] registro do daemon: lista de PTYs falhou ({e})");
                return false;
            }
        };
        let fetched = target::Fetched {
            daemon: Arc::clone(daemon),
            seen: daemon.base(),
            version,
            layout,
            held,
        };
        match self.apply_registry(fetched, &self.known_sessions()) {
            Ok(applied) => applied,
            Err(e) => {
                eprintln!("[tyba] registro do daemon não releu ({e})");
                false
            }
        }
    }

    /// As sessões deste app: as dos avisos, ou, sem eles, as que a tela
    /// mostra.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn known_sessions(&self) -> HashSet<SessionId> {
        if let Some(known) = self.known.read().as_ref() {
            return known();
        }
        self.read(|l| l.sessions.iter().flat_map(|s| s.ptys()).collect())
    }

    /// A volta do daemon (S2b-2b): se o registro do daemon não responde,
    /// abre uma conexão nova com o que serve agora e relê.
    ///
    /// - **Não mudou** desde a última gravação desta tela: a tela vence (as
    ///   mutações à espera vão).
    /// - **Mudou** (outro cliente gravou, ou a última gravação daqui entrou
    ///   sem resposta): as mutações à espera são refeitas por cima da versão
    ///   de agora, como no `Stale`. Só se não couberem o registro vence, a
    ///   fila sai e o dono é avisado.
    /// - **Recriado** (vazio): a tela vence e é gravada como migração.
    ///
    /// `true` quando a tela mudou (quem chama emite o layout).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn recover_daemon_registry(&self) -> Result<bool, String> {
        use crate::daemon::client::RegistryBase;
        use target::WriteError;
        let Some(daemon) = self.target.daemon() else {
            return Ok(false);
        };
        let writer = daemon.writer();
        let (version, layout) = match daemon.reread() {
            Ok(_) if !daemon.is_down() => return Ok(false),
            Ok(got) => got,
            Err(WriteError::Down(_)) => {
                daemon.reconnect()?;
                // O daemon que serve agora também é o dos PTYs seguintes
                // (S3b): sem isto o `PtyPool` seguia com o cliente do que
                // caiu, e a aba nova nascia no app.
                if let Some(reconnected) = self.reconnected.read().as_ref() {
                    reconnected(&daemon.client());
                }
                daemon.reread().map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        checked(&layout)?;
        daemon.mark_up();
        if version.generation == 0 {
            self.screen_over_empty(&daemon)?;
            return Ok(false);
        }
        if daemon.base() != RegistryBase::Version(version) {
            let pending: Vec<Pending> = {
                let extras = self.extras.read();
                extras
                    .pending
                    .iter()
                    .map(|c| c.as_ref().map(redact_change))
                    .collect()
            };
            if pending.is_empty() {
                return Ok(self.adopt(&daemon, version, layout));
            }
            if target::replay(&layout, &pending).is_none() {
                self.extras.write().pending.clear();
                let applied = self.adopt(&daemon, version, layout);
                self.notify(NOTICE_REGISTRY_WON);
                return Ok(applied);
            }
            eprintln!("[tyba] o daemon de sessões voltou com o registro mudado; a fila é refeita por cima");
            daemon.set_synced(RegistryBase::Version(version), Some(layout), true);
        } else {
            eprintln!("[tyba] o daemon de sessões voltou; o registro não mudou e a tela segue");
        }
        drop(writer);
        // A gravação pode trazer à tela o que estava no registro (a fila
        // refeita por cima): a geração da memória diz se a tela mudou.
        let before = self.registry.snapshot().0;
        let flushed = self.flush();
        let changed = self.registry.snapshot().0 != before;
        match flushed {
            Ok(()) => Ok(changed),
            Err(e) if changed => {
                eprintln!("[tyba] layout não gravado na volta do daemon ({e})");
                Ok(true)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Põe na tela o que [`Self::fetch_registry`] trouxe. Nada é gravado: a
    /// tela só alcança o registro. Regras (gate da S2b-2a):
    ///
    /// - **Validação, não reabertura.** Linhas, poda e zoom do boot
    ///   (`rows_to_workspaces`), sem as regras que só valem ao reabrir: a
    ///   lateral `agents:` (a rodada segue viva) fica, e o histórico de abas
    ///   desta tela (que não vai ao registro) também.
    /// - **Sem poda de pane alheio.** `valid` é o que este app tem mais o
    ///   que o daemon segura: o pane de outra instância fica no layout e
    ///   volta intacto na próxima gravação; a tela mostra "aberto em outra
    ///   janela". Workspace que a poda deixaria sem aba fica como veio.
    /// - **O foco desta janela não muda.** Workspace, aba e pane ativos
    ///   ficam enquanto existem. Se o pane focado sumiu, a aba fica sem pane
    ///   ativo — nenhum terminal ganha o teclado sozinho; o dono clica.
    /// - **Mudança local não gravada vence.** Com o arrasto em curso ou a
    ///   gravação que falhou, não aplica (a próxima gravação que der certo
    ///   leva a tela inteira, em cima da versão nova). Se a tela gravou entre
    ///   o `Get` e aqui, também não: o aviso dessa gravação traz a versão.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn apply_registry(
        &self,
        fetched: target::Fetched,
        known: &HashSet<SessionId>,
    ) -> Result<bool, String> {
        use crate::daemon::client::RegistryBase;
        let target::Fetched {
            daemon,
            seen,
            version,
            layout,
            held,
        } = fetched;
        let raw = layout.clone();
        let valid: HashSet<SessionId> = known.union(&held).copied().collect();
        let views: Vec<Workspace> = layout
            .sessions
            .iter()
            .map(|s| view::workspace(s, Default::default()))
            .collect();
        let mut workspaces = rows_to_workspaces_with(&workspaces_to_rows(&views), &valid, false);
        for ws in workspaces.iter_mut().filter(|w| w.tabs.is_empty()) {
            let Some(raw) = views.iter().find(|v| v.id == ws.id && !v.tabs.is_empty()) else {
                continue;
            };
            let mut all = valid.clone();
            all.extend(layout.session(ws.id).map(|s| s.ptys()).unwrap_or_default());
            all.extend(
                raw.tabs
                    .iter()
                    .filter_map(|t| t.view.as_deref().and_then(content_view_session)),
            );
            let whole = rows_to_workspaces_with(
                &workspaces_to_rows(std::slice::from_ref(raw)),
                &all,
                false,
            );
            if let Some(whole) = whole.into_iter().next() {
                *ws = whole;
            }
        }
        arrange::restore_zoom(
            &mut workspaces,
            Some(arrange::zoomed_panes_json(&layout).as_str()),
        );

        let mut extras = self.extras.write();
        let still = self
            .target
            .daemon()
            .is_some_and(|now| Arc::ptr_eq(&now, &daemon));
        if !still || daemon.base() != seen {
            return Ok(false);
        }
        if extras.unsaved() {
            // A tela vence agora; a gravação seguinte refaz as mudanças dela
            // em cima desta versão (S2b-2b) — ou, se não der, grava a tela
            // e avisa.
            eprintln!(
                "[tyba] o registro do daemon mudou por fora; a tela tem mudança não gravada, que entra por cima na próxima gravação"
            );
            daemon.set_synced(RegistryBase::Version(version), Some(raw), true);
            return Ok(false);
        }
        let old = self.read(Layout::clone);
        let mut screens = HashMap::new();
        let mut arrived = Vec::new();
        let mut sessions = Vec::with_capacity(workspaces.len());
        for ws in workspaces {
            let (session, fresh) = view::session(ws);
            let kept = extras.screens.get(&session.id).cloned();
            screens.insert(session.id, kept.unwrap_or(fresh));
            if old.session(session.id).is_none() {
                arrived.push(session.id);
            }
            sessions.push(session);
        }
        let mut next = Layout {
            sessions,
            active_session: layout.active_session,
        };
        keep_focus(&mut next, &old);
        next.carry_history_from(&old);
        drop_stale_diff_views(&mut next);
        self.mutate_locked(&mut extras, |l, x| {
            *l = next;
            x.screens = screens;
            x.foreign.extend(arrived);
            arrange::remember_zoom_leaves(l, x);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        daemon.set_synced(RegistryBase::Version(version), Some(raw), false);
        Ok(true)
    }

    /// S2b-2: ouve os avisos do registro do daemon numa thread e, a cada
    /// mudança de outro cliente, relê e põe na tela
    /// ([`Self::refresh_from_daemon_registry`]); `changed` avisa quem emite
    /// o layout ao webview. Os avisos acumulados viram uma releitura só, da
    /// versão mais nova. A conexão do aviso que cai é reaberta (com espera
    /// crescente, que só volta ao começo depois de uma conexão que durou) e,
    /// ao voltar, relê uma vez — o que mudou enquanto ela estava fora entra
    /// aí. Acaba quando o registro sai ou o `LayoutManager` some.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn watch_daemon_registry(
        self: &Arc<Self>,
        known: impl Fn() -> HashSet<SessionId> + Send + Sync + 'static,
        changed: impl Fn() + Send + Sync + 'static,
    ) {
        self.watch_registry_with(|daemon| daemon.client().registry_watch(), known, changed);
    }

    /// [`Self::watch_daemon_registry`] com quem abre a inscrição (`open`):
    /// os testes trocam a conexão.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn watch_registry_with(
        self: &Arc<Self>,
        open: impl Fn(&target::DaemonRegistry) -> Result<crate::daemon::client::RegistryWatch, String>
            + Send
            + 'static,
        known: impl Fn() -> HashSet<SessionId> + Send + Sync + 'static,
        changed: impl Fn() + Send + Sync + 'static,
    ) {
        let known: KnownSessions = Arc::new(known);
        *self.known.write() = Some(Arc::clone(&known));
        let changed = Arc::new(changed);
        let me = Arc::downgrade(self);
        let told_changed = Arc::clone(&changed);
        let refresh = move |told| {
            let Some(me) = me.upgrade() else {
                return false;
            };
            match me.refresh_from_daemon_registry(told, &known()) {
                Ok(true) => told_changed(),
                Ok(false) => {}
                Err(e) => eprintln!("[tyba] registro do daemon não releu ({e})"),
            }
            me.target.daemon().is_some()
        };
        // A inscrição caiu ou não abriu: se foi o daemon que caiu, reconecta
        // ao que serve agora e relê (S2b-2b) — os avisos seguintes já são
        // dele.
        let me_recover = Arc::downgrade(self);
        let recover = move |told_failure: &mut bool| {
            let Some(me) = me_recover.upgrade() else {
                return;
            };
            match me.recover_daemon_registry() {
                Ok(true) => changed(),
                Ok(false) => {}
                Err(e) if !*told_failure => {
                    eprintln!("[tyba] o daemon de sessões ainda não voltou ({e})");
                    *told_failure = true;
                }
                Err(_) => {}
            }
        };
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("tyba-layout-registry-watch".into())
            .spawn(move || {
                let mut wait = target::FIRST_WAIT;
                let mut told_failure = false;
                loop {
                    let Some(daemon) = me.upgrade().and_then(|me| me.target.daemon()) else {
                        return;
                    };
                    let opened = open(&daemon);
                    drop(daemon);
                    match opened {
                        Ok(watch) => {
                            let since = std::time::Instant::now();
                            told_failure = false;
                            if !refresh(None) {
                                return;
                            }
                            while let Some(version) = watch.next() {
                                if !refresh(Some(version)) {
                                    return;
                                }
                            }
                            wait = target::next_wait(wait, Some(since.elapsed()));
                            eprintln!("[tyba] avisos do registro do daemon caíram; reabrindo");
                        }
                        Err(e) => {
                            wait = target::next_wait(wait, None);
                            if !told_failure {
                                eprintln!(
                                    "[tyba] avisos do registro do daemon indisponíveis ({e})"
                                );
                                told_failure = true;
                            }
                        }
                    }
                    recover(&mut told_failure);
                    std::thread::sleep(wait);
                }
            });
    }

    /// Muda o layout e as coisas do app em volta dele, e grava. `f` trabalha
    /// em cópias: com erro dela nada muda. Antes de gravar, o zoom que perdeu
    /// o sentido cai e a troca de foco vai para o histórico do "voltar".
    fn mutate<R>(
        &self,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
    ) -> Result<R, LayoutError> {
        self.mutate_as(|_| None, f)
    }

    /// [`Self::mutate`] com a `Change` que descreve a mutação (`hint`, do
    /// layout depois dela): com o registro do daemon, ela vai no lugar da
    /// troca inteira quando leva a base exatamente à tela (S2b-2b).
    ///
    /// Muda a memória sob o lock do layout; a gravação no daemon sai depois,
    /// fora dele ([`Self::flush`]). Com erro da gravação no daemon (fora,
    /// conflito, recusa) a mudança fica na memória (o dono segue abrindo aba
    /// e fechando pane), marcada como não gravada, e o erro vai para o log e
    /// o aviso — quem chamou recebe `Ok` e emite o layout (gate da S2b-2b).
    /// Só a recusa da própria mudança, antes de aplicar, volta como erro.
    fn mutate_as<R>(
        &self,
        hint: impl FnOnce(&Layout) -> Option<tyba_registry::Change>,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
    ) -> Result<R, LayoutError> {
        self.mutate_in_windows(
            hint,
            |layout, extras, windows| settle_windows(windows, layout, |l| f(l, extras)),
            |_| true,
        )
    }

    /// A mutação com o lock das janelas (S3) na mão, tomado antes do lock do
    /// layout e solto antes da gravação no daemon: `f` acerta as janelas e o
    /// layout juntos. Grava só se `changed(&saída)`.
    fn mutate_in_windows<R>(
        &self,
        hint: impl FnOnce(&Layout) -> Option<tyba_registry::Change>,
        f: impl FnOnce(&mut Layout, &mut Extras, &mut windows::Windows) -> Result<R, LayoutError>,
        changed: impl FnOnce(&R) -> bool,
    ) -> Result<R, LayoutError> {
        let (out, saved) = {
            let mut windows = self.windows.lock();
            let mut extras = self.extras.write();
            let out = self.mutate_locked(&mut extras, |l, x| f(l, x, &mut windows))?;
            if !changed(&out) {
                return Ok(out);
            }
            extras.record(self.read(hint));
            let saved = self.save_locked(&mut extras);
            (out, saved)
        };
        self.flush_soon();
        saved?;
        Ok(out)
    }

    /// Como [`Self::mutate`], sem gravar e sem marcar nada como não gravado
    /// (o boot, que grava em seguida).
    fn mutate_unsaved<R>(
        &self,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
    ) -> Result<R, LayoutError> {
        let mut extras = self.extras.write();
        self.mutate_locked(&mut extras, f)
    }

    /// Muda só a memória, com o lock de `extras` já na mão.
    fn mutate_locked<R>(
        &self,
        extras: &mut Extras,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
    ) -> Result<R, LayoutError> {
        let mut staged = extras.clone();
        let out = self.registry.update_unsaved(|layout: &mut Layout| {
            let out = f(layout, &mut staged)?;
            arrange::normalize_zoom(layout, &mut staged);
            arrange::track_focus(layout, &mut staged);
            staged.screens.retain(|id, _| layout.session(*id).is_some());
            staged.foreign.retain(|id| layout.session(*id).is_some());
            staged.known.extend(layout.sessions.iter().map(|s| s.id));
            Ok::<_, LayoutError>(out)
        })?;
        *extras = staged;
        Ok(out)
    }

    /// Muda sem gravar e, se `changed(&saída)`, grava. Mudar e marcar como
    /// não gravado acontecem com o lock de `extras` na mão: a releitura do
    /// registro (que toma o mesmo lock) nunca entra entre a mudança e a
    /// gravação e a apaga (gate da S2b-2a). Para quem só sabe depois se
    /// mudou algo.
    fn mutate_saving_if<R>(
        &self,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
        changed: impl FnOnce(&R) -> bool,
    ) -> Result<R, LayoutError> {
        self.mutate_in_windows(
            |_| None,
            |layout, extras, windows| settle_windows(windows, layout, |l| f(l, extras)),
            changed,
        )
    }

    /// O arrasto do divisor: sem `commit`, a memória muda e não grava — e
    /// fica marcada como não gravada até o `commit` (a releitura não a
    /// sobrescreve no meio do arrasto).
    fn mutate_drag<R>(
        &self,
        commit: bool,
        hint: impl FnOnce(&Layout) -> Option<tyba_registry::Change>,
        f: impl FnOnce(&mut Layout, &mut Extras) -> Result<R, LayoutError>,
    ) -> Result<R, LayoutError> {
        let (out, saved) = {
            let mut extras = self.extras.write();
            let out = self.mutate_locked(&mut extras, f)?;
            extras.record(self.read(hint));
            if !commit {
                return Ok(out);
            }
            let saved = self.save_locked(&mut extras);
            (out, saved)
        };
        self.flush_soon();
        saved?;
        Ok(out)
    }

    /// A parte da gravação que acontece sob o lock do layout: no SQLite, o
    /// layout (rápido e local; erro deixa a mudança marcada); e sempre as
    /// telas de Arquivos (no SQLite). O registro do daemon grava depois,
    /// fora do lock ([`Self::flush`]).
    fn save_locked(&self, extras: &mut Extras) -> Result<(), LayoutError> {
        if !self.target.attached() {
            self.registry.save()?;
            extras.settle(extras.pending.len());
        }
        self.save_file_screens(extras)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn flush(&self) -> Result<(), LayoutError> {
        Ok(())
    }

    /// A gravação no daemon depois de uma mutação: com a thread de segundo
    /// plano ligada (S3b), só o pedido — a mutação volta sem esperar o
    /// daemon; sem ela, a gravação aqui mesmo.
    fn flush_soon(&self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut writes = self.background.writes.lock();
            if writes.on {
                writes.asked += 1;
                self.background.wake.notify_all();
                return;
            }
        }
        self.flush_logged();
    }

    /// A gravação no daemon depois de uma mutação: o erro não volta a quem
    /// chamou (a mudança já está na memória e tem de chegar à tela); vai
    /// para o log, e a queda e a recusa avisam o dono no [`Self::flush`].
    fn flush_logged(&self) {
        if let Err(e) = self.flush() {
            eprintln!("[tyba] layout não gravado ({e}); a mudança segue na tela, à espera");
        }
    }

    /// Mescla com o que está gravado: a entrada de um workspace que esta
    /// execução nunca viu ([`Extras::known`]) fica como está. Fora do
    /// registro depois da migração (a cópia antiga do SQLite), nem a do
    /// workspace fechado aqui sai: o registro ainda pode tê-lo.
    fn save_file_screens(&self, extras: &Extras) -> Result<(), LayoutError> {
        let mut saved: HashMap<String, serde_json::Value> = self
            .store
            .get_setting(KEY_FILE_SCREENS)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if self.target.attached() || !self.migrated_to_daemon() {
            saved.retain(|id, _| {
                Uuid::parse_str(id)
                    .is_ok_and(|id| !extras.known.contains(&id) || extras.foreign.contains(&id))
            });
        }
        let json = self.registry.read(|layout| {
            for s in layout
                .sessions
                .iter()
                .filter(|s| !extras.foreign.contains(&s.id))
            {
                let files = extras
                    .screens
                    .get(&s.id)
                    .map(|x| x.files.clone())
                    .unwrap_or_default();
                saved.insert(
                    s.id.to_string(),
                    serde_json::to_value(files).unwrap_or_default(),
                );
            }
            serde_json::to_string(&saved).unwrap_or_default()
        });
        self.store.set_setting(KEY_FILE_SCREENS, &json)?;
        Ok(())
    }

    fn read<R>(&self, f: impl FnOnce(&Layout) -> R) -> R {
        self.registry.read(f)
    }

    pub fn load(&self, valid_sessions: &HashSet<SessionId>) {
        self.load_remapped(valid_sessions, &HashMap::new());
    }

    /// `remap` liga a sessão morta do processo anterior à que acabou de nascer no
    /// mesmo cwd. Sem isso o pane aponta pra um id que não existe mais, o filtro
    /// de `valid_sessions` o descarta, e a tab abre vazia — é exatamente o que
    /// fazia o reopen perder as tabs (#50).
    pub fn load_remapped(
        &self,
        valid_sessions: &HashSet<SessionId>,
        remap: &HashMap<SessionId, SessionId>,
    ) {
        self.load_remapped_from(valid_sessions, remap, None);
    }

    /// [`Self::load_remapped`] a partir do layout do registro do daemon
    /// (`from`, S2b) ou, sem ele, do SQLite. O do daemon passa pelas mesmas
    /// linhas, migrações e poda que o do SQLite. Se a gravação do boot no
    /// registro do daemon falha (a migração recusada, o daemon parou), o
    /// layout volta ao SQLite nesta execução: degradação explícita, nunca
    /// tela vazia.
    pub fn load_remapped_from(
        &self,
        valid_sessions: &HashSet<SessionId>,
        remap: &HashMap<SessionId, SessionId>,
        from: Option<Layout>,
    ) {
        let (mut rows, saved_active, saved_zoom) = match from {
            Some(layout) => {
                let views: Vec<Workspace> = layout
                    .sessions
                    .iter()
                    .map(|s| view::workspace(s, Default::default()))
                    .collect();
                (
                    workspaces_to_rows(&views),
                    layout.active_session,
                    Some(arrange::zoomed_panes_json(&layout)),
                )
            }
            None => (
                self.store.load_layout().unwrap_or_default(),
                self.store
                    .get_setting(KEY_ACTIVE_WORKSPACE)
                    .ok()
                    .flatten()
                    .and_then(|s| Uuid::parse_str(&s).ok()),
                self.store.get_setting(KEY_ZOOMED_PANES).ok().flatten(),
            ),
        };
        if !remap.is_empty() {
            for pane in rows.panes.iter_mut() {
                let Some(old) = pane
                    .session_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                else {
                    continue;
                };
                if let Some(new) = remap.get(&old) {
                    pane.session_id = Some(new.to_string());
                }
            }
        }
        if !remap.is_empty() {
            for tab in rows.tabs.iter_mut() {
                let Some(view) = tab.view.as_deref() else {
                    continue;
                };
                let Some(old) = content_view_session(view) else {
                    continue;
                };
                if let Some(new) = remap.get(&old) {
                    tab.view = Some(view.replacen(&old.to_string(), &new.to_string(), 1));
                }
            }
        }
        let mut workspaces = rows_to_workspaces(&rows, valid_sessions);
        let saved_files: HashMap<String, screens::FilesScreen> = self
            .store
            .get_setting(KEY_FILE_SCREENS)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for ws in workspaces.iter_mut() {
            let Some(mut files) = saved_files.get(&ws.id.to_string()).cloned() else {
                continue;
            };
            files.map_views(|view| remap_editor_view(view, remap));
            files.retain(|view| {
                editor_view_session(view).is_some_and(|s| valid_sessions.contains(&s))
            });
            // As abas de editor de layout antigo (migradas em
            // `rows_to_workspaces`) entram depois das salvas.
            let migrated = std::mem::replace(&mut ws.screens.files, files);
            ws.screens.files.absorb(migrated);
        }

        let active = saved_active
            .filter(|id| workspaces.iter().any(|w| w.id == *id))
            .or_else(|| workspaces.first().map(|w| w.id));
        // Quem fechou o app no painel antigo de containers volta para a
        // seção Compose da tela de Docker, onde os projetos moram agora.
        if on_retired_dashboard(&rows, saved_active) {
            if let Some(ws) = workspaces.iter_mut().find(|w| Some(w.id) == active) {
                ws.screens.docker.section = screens::DockerSection::Compose;
            }
        }

        arrange::restore_zoom(&mut workspaces, saved_zoom.as_deref());

        let mut sessions = Vec::with_capacity(workspaces.len());
        let mut screens = HashMap::new();
        for ws in workspaces {
            let (session, ws_screens) = view::session(ws);
            screens.insert(session.id, ws_screens);
            sessions.push(session);
        }
        let _ = self.mutate_unsaved(|layout, extras| {
            *layout = Layout {
                sessions,
                active_session: active,
            };
            // O painel de diff salvo com o foco em outra sessão (gate da
            // S2b-2a): a mesma conferência de toda mutação.
            drop_stale_diff_views(layout);
            *extras = Extras {
                screens,
                ..Extras::default()
            };
            arrange::remember_zoom_leaves(layout, extras);
            Ok(())
        });
        // A gravação do layout e a das telas, separadas: só a falha da
        // primeira (o `Replace` no daemon) solta o registro; erro do SQLite
        // nas telas não tem nada com o daemon (gate da S2b-1).
        let extras = self.extras.write();
        if let Err(e) = self.registry.save() {
            if self.target.detach() {
                eprintln!("[tyba] registro do daemon não gravou o layout ({e}); segue no SQLite");
                if let Err(e) = self.registry.save() {
                    eprintln!("[tyba] layout não gravou no SQLite: {e}");
                }
            } else {
                eprintln!("[tyba] layout não gravou no SQLite: {e}");
            }
        }
        if let Err(e) = self.save_file_screens(&extras) {
            eprintln!("[tyba] telas de Arquivos não gravaram no SQLite: {e}");
        }
        if self.target.attached() {
            if let Err(e) = self.store.set_setting(KEY_IN_DAEMON_REGISTRY, "1") {
                eprintln!("[tyba] marca do registro do daemon não gravou: {e}");
            }
        }
    }

    /// O layout já foi para o registro do daemon nalgum boot deste banco
    /// (a marca que o [`Self::load_remapped_from`] grava). Com isso e o
    /// registro solto, o que está na tela é a cópia antiga do SQLite.
    pub fn migrated_to_daemon(&self) -> bool {
        self.store
            .get_setting(KEY_IN_DAEMON_REGISTRY)
            .ok()
            .flatten()
            .is_some()
    }

    /// O layout grava no registro do daemon (S2b).
    pub fn in_daemon_registry(&self) -> bool {
        self.target.attached()
    }

    pub fn state(&self) -> LayoutState {
        self.versioned_state().1
    }

    /// O estado e a geração dele, lidos juntos: geração maior é estado mais
    /// novo. É o que deixa o `tyba events` descartar um layout lido antes de
    /// outro mais novo.
    pub fn versioned_state(&self) -> (u64, LayoutState) {
        let extras = self.extras.read();
        let (generation, layout) = self.registry.snapshot();
        (generation, view::state(&layout, &extras.screens))
    }

    pub fn create_workspace(
        &self,
        name: &str,
        repo_root: Option<String>,
        session: SessionId,
    ) -> Result<WorkspaceId, LayoutError> {
        self.create_workspace_tagged(name, repo_root, session, Tag::default())
    }

    /// Nasce com nome travado, cor e grupo de uma vez: criar e depois mutar em
    /// três chamadas persiste e emite layout a cada passo, e a sidebar pisca
    /// entre os estados intermediários antes de assentar.
    pub fn create_workspace_tagged(
        &self,
        name: &str,
        repo_root: Option<String>,
        session: SessionId,
        tag: Tag,
    ) -> Result<WorkspaceId, LayoutError> {
        let tag = tyba_registry::Tag {
            lock_label: tag.lock_name,
            color: tag.color,
            group: tag.group,
        };
        self.mutate(|layout, _| Ok(layout.create_session(name, repo_root, session, tag)?))
    }

    pub fn docker_workspace(&self) -> Result<WorkspaceId, LayoutError> {
        self.mutate(|layout, _| Ok(ensure_docker_workspace(layout)))
    }

    /// Uma view (ex.: Configurações) é uma página, não uma sessão: vive no seu
    /// próprio workspace dedicado (aparece na sidebar, sem tab), nunca como aba
    /// de um workspace de terminal.
    pub fn open_view_tab(&self, view: &str) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            layout.open_view_session(FALLBACK_WORKSPACE_NAME, view);
            Ok(())
        })
    }

    pub fn close_workspace(&self, id: WorkspaceId) -> Result<Vec<SessionId>, LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::CloseSession { session: id }),
            |layout, _| Ok(layout.close_session(id)?),
        )
    }

    pub fn workspace_of_launch_config(&self, config: Uuid) -> Option<WorkspaceId> {
        self.read(|layout| {
            layout
                .sessions
                .iter()
                .find(|w| w.launch_config_id == Some(config))
                .map(|w| w.id)
        })
    }

    pub fn insert_workspace(&self, workspace: Workspace) -> Result<WorkspaceId, LayoutError> {
        let (session, screens) = view::session(workspace);
        let id = session.id;
        self.mutate(|layout, extras| {
            layout.sessions.push(session);
            layout.active_session = Some(id);
            extras.screens.insert(id, screens);
            Ok(id)
        })
    }

    /// A janela `label` ganhou foco: vira a da vez (S3) e o layout passa a
    /// ter a sessão ativa dela. Devolve se o layout mudou (emitir). Lê a
    /// sessão ativa e aplica a troca sob o mesmo lock das janelas: dois focos
    /// seguidos nunca se cruzam (gate da S3a).
    pub fn window_focused(&self, label: &str) -> Result<bool, LayoutError> {
        self.mutate_in_windows(
            |layout| {
                layout
                    .active_session
                    .map(|session| tyba_registry::Change::ActivateSession { session })
            },
            |layout, _, windows| {
                windows.sync(&session_ids(layout));
                match windows.focus_to(label, layout.active_session) {
                    Some(Some(id)) => {
                        layout.activate_session(id)?;
                        Ok(true)
                    }
                    // A janela vazia (item 21): sem sessão ativa.
                    Some(None) => {
                        layout.active_session = None;
                        Ok(true)
                    }
                    None => Ok(false),
                }
            },
            |changed| *changed,
        )
    }

    /// O dono escolheu a sessão `id` na janela `label` (a lateral): só essa
    /// janela muda de sessão, e ela vira a da vez (S3).
    pub fn activate_workspace_in(&self, label: &str, id: WorkspaceId) -> Result<(), LayoutError> {
        self.mutate_in_windows(
            |_| Some(tyba_registry::Change::ActivateSession { session: id }),
            |layout, _, windows| {
                windows.sync(&session_ids(layout));
                if layout.session(id).is_none() {
                    return Err(RegistryError::SessionNotFound(id).into());
                }
                // Item 21: a sessão de outra janela (a busca do ⌘P, a seção
                // Agentes) vai para a janela dona, que ganha foco; esta não
                // muda.
                if windows.route(Some(label), id) {
                    return Ok(());
                }
                if windows.separate {
                    if let Some(owner) = windows.owners.owner_of(id).map(str::to_string) {
                        if owner != label && windows.current() == Some(owner.as_str()) {
                            layout.activate_session(id)?;
                            windows.request_focus(&owner);
                            return Ok(());
                        }
                    }
                }
                let before = layout.active_session;
                layout.activate_session(id)?;
                windows.focus(label, before);
                Ok(())
            },
            |_| true,
        )
    }

    /// A janela `label` fechou (S3). Um foco dela que chegue depois é
    /// ignorado. O dono das sessões dela não muda aqui: no `Destroyed` do
    /// fim do app a janela volta com as suas (Q6). Quem fecha de propósito
    /// passa antes por [`Self::close_window`].
    pub fn window_closed(&self, label: &str) {
        self.windows.lock().closed(label);
    }

    /// Janela separada ligada ([`SEPARATE_WINDOWS`]).
    pub fn separate_windows(&self) -> bool {
        self.windows.lock().separate
    }

    /// A janela `label` está na conta (item 21).
    pub fn window_is_open(&self, label: &str) -> bool {
        self.windows.lock().owners.is_open(label)
    }

    /// As janelas na conta, na ordem em que abriram.
    pub fn open_windows(&self) -> Vec<String> {
        self.windows
            .lock()
            .owners
            .windows()
            .iter()
            .map(|w| w.id.clone())
            .collect()
    }

    /// O boot (item 21): as janelas salvas e o dono de cada sessão, com as
    /// sessões que o layout acabou de ler. Sem nada salvo (o upgrade), tudo
    /// na Janela 1. Devolve os labels das janelas a reabrir além da `main`
    /// — nenhum com a janela separada desligada, que junta tudo na `main`.
    /// Chamar depois do `load_remapped_from`.
    pub fn restore_windows(&self) -> Vec<String> {
        let saved: Option<owners::Saved> = self
            .store
            .get_setting(KEY_WINDOWS)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok());
        let reopen = {
            let ids = self.read(session_ids);
            let mut windows = self.windows.lock();
            let saved = if windows.separate { saved } else { None };
            windows.owners = owners::Owners::restore(saved, &ids);
            windows
                .owners
                .windows()
                .iter()
                .map(|w| w.id.clone())
                .filter(|id| id != FIRST_WINDOW)
                .collect()
        };
        self.save_windows_if_changed();
        reopen
    }

    /// A janela `label` abriu (a `main` no boot, a ⌘⇧N, a reaberta): entra
    /// na conta com "Janela N".
    pub fn window_opened(&self, label: &str) -> WindowEntry {
        let entry = {
            let mut windows = self.windows.lock();
            // A `main` do macOS volta com o mesmo label depois de fechada:
            // o foco dela deixa de ser ignorado.
            windows.reopened(label);
            let entry = windows.owners.open(label).clone();
            let ids = self.read(session_ids);
            windows.sync(&ids);
            entry
        };
        self.save_windows_if_changed();
        entry
    }

    /// Grava as janelas, se mudaram. Fora do lock das janelas; o nome vai
    /// redigido (princípio 10), como o da sessão.
    pub fn save_windows_if_changed(&self) {
        let saved = {
            let mut windows = self.windows.lock();
            if !windows.owners.take_dirty() {
                return;
            }
            windows.owners.saved()
        };
        let mut saved = saved;
        for w in saved.windows.iter_mut() {
            w.name = crate::session::redact::redact(&w.name).into_owned();
        }
        match serde_json::to_string(&saved) {
            Ok(json) => {
                if let Err(e) = self.store.set_setting(KEY_WINDOWS, &json) {
                    eprintln!("[tyba] janelas não gravadas: {e}");
                }
            }
            Err(e) => eprintln!("[tyba] janelas não gravadas: {e}"),
        }
    }

    /// As janelas como a janela `label` as vê.
    pub fn windows_view(&self, label: &str) -> WindowsView {
        let ids = self.read(session_ids);
        let mut windows = self.windows.lock();
        windows.sync(&ids);
        windows_view_of(&windows, label, &ids)
    }

    /// [`Self::windows_view`] de cada janela de `labels`, com um retrato só.
    pub fn windows_views(
        &self,
        labels: impl IntoIterator<Item = String>,
    ) -> Vec<(String, WindowsView)> {
        let ids = self.read(session_ids);
        let mut windows = self.windows.lock();
        windows.sync(&ids);
        labels
            .into_iter()
            .map(|label| {
                let view = windows_view_of(&windows, &label, &ids);
                (label, view)
            })
            .collect()
    }

    /// A janela dona da sessão `id`.
    pub fn window_of(&self, id: WorkspaceId) -> Option<String> {
        let ids = self.read(session_ids);
        let mut windows = self.windows.lock();
        windows.sync(&ids);
        windows.owners.owner_of(id).map(str::to_string)
    }

    /// A janela dona do pane (sessão de PTY) `session`: a do workspace
    /// onde ele está.
    pub fn window_of_session(&self, session: SessionId) -> Option<String> {
        self.window_of(self.workspace_of_session(session)?)
    }

    /// A janela que recebe o toast "Desfazer" do pane `session` que vai
    /// fechar (item 21): a dona dele, com a janela separada ligada. Ler
    /// antes de fechar — o último pane leva a sessão junto. `None` (flag
    /// desligada, todas as janelas mostram todas as sessões): o toast vai a
    /// todas, como antes.
    pub fn undo_window_of_session(&self, session: SessionId) -> Option<String> {
        if !self.separate_windows() {
            return None;
        }
        self.window_of_session(session)
    }

    /// A janela da vez (S3): a última que ganhou foco ou agiu.
    pub fn current_window(&self) -> Option<String> {
        self.windows.lock().current().map(str::to_string)
    }

    /// A sessão que a janela `label` mostra agora.
    pub fn active_workspace_in(&self, label: &str) -> Option<WorkspaceId> {
        self.state_for_window(label).active_workspace
    }

    /// O pane em foco da sessão que a janela `label` mostra: o que o dono
    /// vê nela (o aviso do sistema se cala para ele).
    pub fn focused_session_in(&self, label: &str) -> Option<SessionId> {
        let ws = self.active_workspace_in(label)?;
        self.read(|layout| layout.session(ws).and_then(focused_session))
    }

    /// A janela que tem de ganhar foco (Q7), uma vez.
    pub fn take_focus_request(&self) -> Option<String> {
        self.windows.lock().take_focus_request()
    }

    /// Renomeia a janela (Q3). Nome em branco volta ao "Janela N".
    pub fn rename_window(&self, label: &str, name: &str) -> Result<(), LayoutError> {
        {
            let mut windows = self.windows.lock();
            if name.trim().is_empty() {
                windows.owners.reset_name(label)
            } else {
                windows.owners.rename(label, name)
            }
            .map_err(LayoutError::Window)?;
        }
        self.save_windows_if_changed();
        Ok(())
    }

    /// "Mover para janela" (Q4): a sessão `id` passa a ser da janela `to`,
    /// sem tirar o foco de ninguém. A janela de onde saiu vai à vizinha
    /// entre as suas; a de destino vazia passa a mostrá-la.
    pub fn move_session_to_window(&self, id: WorkspaceId, to: &str) -> Result<(), LayoutError> {
        self.mutate_in_windows(
            |layout| {
                layout
                    .active_session
                    .map(|session| tyba_registry::Change::ActivateSession { session })
            },
            |layout, _, windows| {
                let ids = session_ids(layout);
                windows.sync(&ids);
                windows
                    .owners
                    .move_session(id, to)
                    .map_err(LayoutError::Window)?;
                windows.sync(&ids);
                Ok(confine_current(windows, layout))
            },
            |changed| *changed,
        )?;
        self.save_windows_if_changed();
        Ok(())
    }

    /// O que fechar a janela `label` pede (Q5). O destino sugerido (o
    /// primeiro) é a última janela usada.
    pub fn close_window_plan(&self, label: &str) -> Result<ClosePlan, LayoutError> {
        let ids = self.read(session_ids);
        let mut windows = self.windows.lock();
        windows.sync(&ids);
        let mut plan = windows
            .owners
            .close_plan(label, &ids)
            .map_err(LayoutError::Window)?;
        windows.by_recent(&mut plan.targets, |t| t.id.as_str());
        Ok(plan)
    }

    /// A janela `label` fecha de propósito: sai da conta, e as sessões que
    /// ainda tem vão para `to` ou, sem ele, para a primeira janela que
    /// sobrou. "Encerrar" fecha as sessões antes (quem chama, pelo caminho
    /// de fechar sessão de sempre). A última janela não passa por aqui:
    /// ela volta com as suas (Q6).
    pub fn close_window(&self, label: &str, to: Option<&str>) -> Result<(), LayoutError> {
        self.mutate_in_windows(
            |layout| {
                layout
                    .active_session
                    .map(|session| tyba_registry::Change::ActivateSession { session })
            },
            |layout, _, windows| {
                let ids = session_ids(layout);
                windows.sync(&ids);
                windows
                    .owners
                    .close(label, to)
                    .map_err(LayoutError::Window)?;
                windows.closed(label);
                windows.sync(&ids);
                Ok(confine_current(windows, layout))
            },
            |changed| *changed,
        )?;
        self.save_windows_if_changed();
        Ok(())
    }

    /// O aviso do sistema clicado trouxe a janela `label` para a frente
    /// (item 21, Q7): se a sessão do aviso é de outra janela, aquela ganha
    /// foco. Devolve se pediu foco.
    pub fn reveal_owner_of(&self, label: &str, session: SessionId) -> bool {
        let Some(ws) = self.workspace_of_session(session) else {
            return false;
        };
        let ids = self.read(session_ids);
        let mut windows = self.windows.lock();
        if !windows.separate {
            return false;
        }
        windows.sync(&ids);
        match windows.owners.owner_of(ws).map(str::to_string) {
            Some(owner) if owner != label => {
                windows.request_focus(&owner);
                true
            }
            _ => false,
        }
    }

    /// O layout como cada janela de `labels` o vê: o de todas, com a sessão
    /// ativa de cada uma (S3). O estado é lido sob o lock das janelas: a
    /// lista de sessões com que elas se acertam é sempre a de agora, nunca
    /// um retrato anterior (gate da S3a).
    pub fn states_for_windows(
        &self,
        labels: impl IntoIterator<Item = String>,
    ) -> Vec<(String, LayoutState)> {
        let mut windows = self.windows.lock();
        let state = self.state();
        windows.sync(&state.workspaces.iter().map(|w| w.id).collect::<Vec<_>>());
        labels
            .into_iter()
            .map(|label| {
                let mut view = state.clone();
                view.active_workspace = windows.active_of(&label, state.active_workspace);
                (label, view)
            })
            .collect()
    }

    /// O layout como a janela `label` o vê (S3).
    pub fn state_for_window(&self, label: &str) -> LayoutState {
        let mut windows = self.windows.lock();
        let mut state = self.state();
        windows.sync(&state.workspaces.iter().map(|w| w.id).collect::<Vec<_>>());
        state.active_workspace = windows.active_of(label, state.active_workspace);
        state
    }

    pub fn activate_workspace(&self, id: WorkspaceId) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::ActivateSession { session: id }),
            |layout, _| Ok(layout.activate_session(id)?),
        )
    }

    pub fn rename_workspace(&self, id: WorkspaceId, name: &str) -> Result<(), LayoutError> {
        if name.trim().is_empty() {
            return Ok(());
        }
        // O teto do registro (gate da S2b-2b): recusado antes de aplicar, e
        // não depois, pelo daemon, com a mudança já na tela.
        if name.len() > tyba_registry::layout::MAX_LABEL_BYTES {
            return Err(LayoutError::NameTooLong(
                tyba_registry::layout::MAX_LABEL_BYTES,
            ));
        }
        self.mutate_as(
            |_| {
                Some(tyba_registry::Change::RenameSession {
                    session: id,
                    label: name.to_string(),
                })
            },
            |layout, _| Ok(layout.rename_session(id, name)?),
        )
    }

    /// O título de uma aba (`tyba rename -t`): vence o rótulo que a barra
    /// deduz da pasta ou do pane. Vazio limpa o título: a aba volta ao rótulo
    /// automático (pasta, container, conta).
    pub fn rename_tab(&self, tab: TabId, title: &str) -> Result<(), LayoutError> {
        let title = title.trim();
        if title.len() > tyba_registry::layout::MAX_LABEL_BYTES {
            return Err(LayoutError::NameTooLong(
                tyba_registry::layout::MAX_LABEL_BYTES,
            ));
        }
        self.mutate(|layout, _| {
            let found = layout
                .sessions
                .iter_mut()
                .flat_map(|s| s.tabs.iter_mut())
                .find(|t| t.id == tab)
                .ok_or(LayoutError::TabNotFound(tab))?;
            found.title = (!title.is_empty()).then(|| title.to_string());
            Ok(())
        })
    }

    /// O pane com o foco na tela (sessão ativa → aba ativa → pane ativo).
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.read(|layout| layout.focused_pane())
    }

    pub fn set_workspace_color(
        &self,
        id: WorkspaceId,
        color: Option<String>,
    ) -> Result<(), LayoutError> {
        let hint = tyba_registry::Change::SetSessionColor {
            session: id,
            color: color.clone(),
        };
        self.mutate_as(
            |_| Some(hint),
            |layout, _| Ok(layout.set_session_color(id, color)?),
        )
    }

    pub fn set_workspace_group(
        &self,
        id: WorkspaceId,
        group: Option<String>,
    ) -> Result<(), LayoutError> {
        let hint = tyba_registry::Change::SetSessionGroup {
            session: id,
            group: group.clone(),
        };
        self.mutate_as(
            |_| Some(hint),
            |layout, _| Ok(layout.set_session_group(id, group)?),
        )
    }

    pub fn create_tab(
        &self,
        session: SessionId,
        workspace: Option<WorkspaceId>,
    ) -> Result<TabId, LayoutError> {
        self.mutate(|layout, _| {
            let tab = layout.create_tab(session, workspace)?;
            drop_stale_diff_views(layout);
            Ok(tab)
        })
    }

    /// Põe a sessão `session` no layout sem mudar o que o dono olha: a sessão
    /// ativa, a aba ativa (e o histórico) de cada sessão e o pane em foco de
    /// cada aba ficam como estavam, numa mutação só. É o pane que a CLI
    /// remota abre (revisão do ede81d94, B1): vale também com o foco numa
    /// aba de tela (diff, git, CI), que não tem pane para voltar.
    pub fn place_unfocused(&self, session: SessionId, place: Placement) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            let active = layout.active_session;
            let views: Vec<_> = layout
                .sessions
                .iter()
                .map(|s| {
                    let panes: Vec<_> = s.tabs.iter().map(|t| (t.id, t.active_pane)).collect();
                    (s.id, s.active_tab, s.history.clone(), panes)
                })
                .collect();
            match place {
                Placement::Split(pane, kind) => {
                    layout.split_pane(pane, kind, session)?;
                }
                Placement::Tab(workspace) => {
                    layout.create_tab(session, workspace)?;
                }
            }
            layout.active_session = active;
            for (id, active_tab, history, panes) in views {
                let Some(s) = layout.sessions.iter_mut().find(|s| s.id == id) else {
                    continue;
                };
                s.active_tab = active_tab;
                s.history = history;
                for (tab, pane) in panes {
                    if let Some(t) = s.tabs.iter_mut().find(|t| t.id == tab) {
                        t.active_pane = pane;
                    }
                }
            }
            drop_stale_diff_views(layout);
            Ok(())
        })
    }

    pub fn close_tab(&self, tab: TabId) -> Result<Vec<SessionId>, LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::CloseTab { tab }),
            |layout, _| {
                let bound = layout.close_tab(tab)?;
                drop_stale_diff_views(layout);
                Ok(bound)
            },
        )
    }

    pub fn activate_tab(&self, tab: TabId) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::ActivateTab { tab }),
            |layout, _| {
                layout.activate_tab(tab)?;
                drop_stale_diff_views(layout);
                Ok(())
            },
        )
    }

    pub fn move_tab(&self, tab: TabId, to: usize) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::MoveTab { tab, to }),
            |layout, _| Ok(layout.move_tab(tab, to)?),
        )
    }

    /// A ordem da lista lateral: `id` vai para antes de `anchor` (depois,
    /// com `after`), só no mesmo grupo.
    pub fn move_workspace(
        &self,
        id: WorkspaceId,
        anchor: WorkspaceId,
        after: bool,
    ) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| {
                Some(tyba_registry::Change::MoveSession {
                    session: id,
                    anchor,
                    after,
                })
            },
            |layout, _| Ok(layout.move_session(id, anchor, after)?),
        )
    }

    pub fn workspace_of_session(&self, session: SessionId) -> Option<WorkspaceId> {
        self.read(|layout| layout.locate_pty(session).map(|(ws, _, _)| ws))
    }

    pub fn tab_of_session(&self, session: SessionId) -> Option<TabId> {
        self.read(|layout| layout.locate_pty(session).map(|(_, tab, _)| tab))
    }

    pub fn pane_of_session(&self, session: SessionId) -> Option<PaneId> {
        self.read(|layout| layout.locate_pty(session).map(|(_, _, pane)| pane))
    }

    pub fn open_session(&self, session: SessionId) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            match layout.locate_pty(session) {
                Some((_, _, pane)) => layout.focus_pane(pane)?,
                None => {
                    layout.create_tab(session, None)?;
                }
            }
            drop_stale_diff_views(layout);
            Ok(())
        })
    }

    pub fn split_pane(
        &self,
        pane: PaneId,
        kind: SplitKind,
        session: SessionId,
    ) -> Result<PaneId, LayoutError> {
        self.mutate(|layout, _| {
            let new_pane = layout.split_pane(pane, kind, session)?;
            drop_stale_diff_views(layout);
            Ok(new_pane)
        })
    }

    /// A sessão `new` assume o pane de terminal de `old` (o `ssh` digitado
    /// que vira sessão integrada): mesmo pane, mesma posição no split, e o
    /// foco vai para ele. `old` sai do layout sem fechar nada — quem a
    /// encerra é quem pediu a troca.
    pub fn replace_session(&self, old: SessionId, new: SessionId) -> Result<PaneId, LayoutError> {
        self.mutate(|layout, _| {
            let pane = layout.replace_pty(old, new)?;
            drop_stale_diff_views(layout);
            Ok(pane)
        })
    }

    /// Fechar também reparte por igual a fileira que perdeu o painel (dono,
    /// 2026-11-22): três terços viram duas metades.
    pub fn close_pane(&self, pane: PaneId) -> Result<Vec<SessionId>, LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::ClosePane { pane }),
            |layout, _| {
                let bound = layout.close_pane(pane)?;
                drop_stale_diff_views(layout);
                Ok(bound)
            },
        )
    }

    /// [`Self::close_pane`] que guarda o lugar para o "Desfazer".
    pub fn park_pane(&self, pane: PaneId) -> Result<(Vec<SessionId>, Hole), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::ClosePane { pane }),
            |layout, _| {
                let out = layout.take_pane(pane)?;
                drop_stale_diff_views(layout);
                Ok(out)
            },
        )
    }

    /// [`Self::close_tab`] que guarda o lugar para o "Desfazer".
    pub fn park_tab(&self, tab: TabId) -> Result<(Vec<SessionId>, Hole), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::CloseTab { tab }),
            |layout, _| {
                let out = layout.take_tab(tab)?;
                drop_stale_diff_views(layout);
                Ok(out)
            },
        )
    }

    /// O "Desfazer": recoloca o pane ou a aba ([`Layout::put_back`]).
    pub fn put_back(&self, hole: Hole) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            layout.put_back(hole)?;
            drop_stale_diff_views(layout);
            Ok(())
        })
    }

    pub fn focus_pane(&self, pane: PaneId) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::FocusPane { pane }),
            |layout, _| {
                layout.focus_pane(pane)?;
                drop_stale_diff_views(layout);
                Ok(())
            },
        )
    }

    /// Foca o pane da sessão (workspace, aba e pane). `false` quando ela não
    /// está em pane nenhum — nada muda.
    pub fn focus_session(&self, session: SessionId) -> Result<bool, LayoutError> {
        match self.pane_of_session(session) {
            Some(pane) => self.focus_pane(pane).map(|()| true),
            None => Ok(false),
        }
    }

    /// O pane `pane` passa a ocupar `share` (0.1–0.9) do split em volta
    /// dele. Pane sozinho na aba não tem o que dividir: `NotASplit`.
    pub fn set_pane_share(&self, pane: PaneId, share: f64) -> Result<(), LayoutError> {
        self.mutate_as(
            |_| Some(tyba_registry::Change::SetPaneShare { pane, share }),
            |layout, _| Ok(layout.set_pane_share(pane, share)?),
        )
    }

    pub fn set_split_ratio(
        &self,
        pane: PaneId,
        ratio: f64,
        commit: bool,
    ) -> Result<(), LayoutError> {
        self.mutate_drag(
            commit,
            |_| Some(tyba_registry::Change::SetSplitRatio { split: pane, ratio }),
            |layout, _| Ok(layout.set_split_ratio(pane, ratio)?),
        )
    }

    /// Abre (ou foca) o painel lateral do workspace que contém a sessão.
    /// O painel vive AO LADO da coluna de tabs (altura total), nunca dentro
    /// de um tab — fechar o painel não toca nas sessões.
    pub fn open_workspace_side_view(
        &self,
        session: SessionId,
        view: &str,
    ) -> Result<WorkspaceId, LayoutError> {
        self.mutate(|layout, _| {
            let Some((ws_id, tab_id, pane_id)) = layout.locate_pty(session) else {
                return Err(LayoutError::NoActiveWorkspace);
            };
            let ws = session_mut(layout, ws_id)?;
            ws.side_view = Some(view.to_string());
            // Aba de editor da mesma sessão em foco: o painel abre ao lado dela,
            // sem arrancar o usuário do arquivo para o terminal.
            let editing_same = focused_session(ws) == Some(session)
                && ws
                    .tabs
                    .iter()
                    .any(|t| Some(t.id) == ws.active_tab && t.view.is_some());
            if !editing_same {
                ws.set_active_tab(tab_id);
                if let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.active_pane = Some(pane_id);
                }
            }
            layout.active_session = Some(ws_id);
            Ok(ws_id)
        })
    }

    /// Abre (ou fecha) a fila de agentes no workspace ativo.
    ///
    /// Alterna em vez de só abrir: o atalho que a chama é o mesmo que o usuário
    /// aperta para "ver quem me espera", e apertar de novo tem de devolver a
    /// tela — senão o painel vira uma coisa que só se fecha com o mouse.
    pub fn toggle_agent_queue(&self) -> Result<WorkspaceId, LayoutError> {
        self.mutate(|layout, _| {
            let ws_id = layout
                .active_session
                .ok_or(LayoutError::NoActiveWorkspace)?;
            let ws = session_mut(layout, ws_id)?;
            if ws.side_view.as_deref() == Some(VIEW_AGENT_QUEUE) {
                ws.side_view = None;
                ws.side_expanded = false;
            } else {
                ws.side_view = Some(VIEW_AGENT_QUEUE.to_string());
            }
            Ok(ws_id)
        })
    }

    pub fn close_side_view(&self, workspace: WorkspaceId) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            let ws = session_mut(layout, workspace)?;
            ws.side_view = None;
            ws.side_expanded = false;
            Ok(())
        })
    }

    /// Abre o painel lateral ao lado da sessão SEM tirar o dono de onde ele
    /// está (o detalhe do subagente que abre sozinho na rodada). Só abre se a
    /// aba da sessão é a ativa do workspace dela e o lado está livre (ou já é
    /// este painel): nunca troca um diff ou arquivos que o dono abriu.
    /// `true` se mudou.
    pub fn open_side_view_beside(
        &self,
        session: SessionId,
        view: &str,
    ) -> Result<bool, LayoutError> {
        self.mutate_saving_if(
            |layout, _| {
                let Some((ws_id, tab_id, _)) = layout.locate_pty(session) else {
                    return Ok(false);
                };
                let ws = session_mut(layout, ws_id)?;
                if ws.active_tab != Some(tab_id) || ws.side_view.is_some() {
                    return Ok(false);
                }
                ws.side_view = Some(view.to_string());
                Ok(true)
            },
            |changed| *changed,
        )
    }

    /// Sessões com o detalhe de subagente (`agents:<sessão>`) aberto na lateral.
    pub fn agents_side_view_sessions(&self) -> Vec<SessionId> {
        self.read(|layout| {
            layout
                .sessions
                .iter()
                .filter_map(|w| w.side_view.as_deref()?.strip_prefix(VIEW_AGENTS_PREFIX))
                .filter_map(|s| s.parse().ok())
                .collect()
        })
    }

    /// Fecha o painel lateral que ainda é `view` (o dono pode ter trocado por
    /// outro, e esse fica). `true` se fechou.
    pub fn close_side_view_if(&self, view: &str) -> Result<bool, LayoutError> {
        self.mutate_saving_if(
            |layout, _| {
                let Some(ws) = layout
                    .sessions
                    .iter_mut()
                    .find(|w| w.side_view.as_deref() == Some(view))
                else {
                    return Ok(false);
                };
                ws.side_view = None;
                ws.side_expanded = false;
                Ok(true)
            },
            |changed| *changed,
        )
    }

    pub fn set_side_view_expanded(
        &self,
        workspace: WorkspaceId,
        expanded: bool,
    ) -> Result<(), LayoutError> {
        self.mutate_as(
            |l| side_panel_change(l, workspace),
            |layout, _| {
                session_mut(layout, workspace)?.side_expanded = expanded;
                Ok(())
            },
        )
    }

    pub fn set_side_view_ratio(
        &self,
        workspace: WorkspaceId,
        ratio: f64,
        commit: bool,
    ) -> Result<(), LayoutError> {
        self.mutate_drag(
            commit,
            |l| side_panel_change(l, workspace),
            |layout, _| {
                session_mut(layout, workspace)?.side_ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
                Ok(())
            },
        )
    }

    pub fn session_disposed(&self, session: SessionId) -> Result<(), LayoutError> {
        while let Some(pane) = self.pane_of_session(session) {
            self.close_pane(pane)?;
        }
        self.mutate_saving_if(
            |layout, extras| {
                let mut changed = false;
                // Todo painel de sessão (diff, arquivos, agentes, túneis, git,
                // docker) referencia a sessão; sem ela vira casca órfã.
                for ws in layout.sessions.iter_mut() {
                    if ws.side_view.as_deref().and_then(side_view_session) == Some(session) {
                        ws.side_view = None;
                        ws.side_expanded = false;
                        changed = true;
                    }
                }
                // Abas de editor da sessão: a raiz de arquivos e o LSP eram dela.
                for screens in extras.screens.values_mut() {
                    screens
                        .files
                        .retain(|view| screen_file_session(view) != Some(session));
                }
                let dead_tabs: Vec<TabId> = layout
                    .sessions
                    .iter()
                    .flat_map(|w| w.tabs.iter())
                    .filter(|t| t.view.as_deref().and_then(content_view_session) == Some(session))
                    .map(|t| t.id)
                    .collect();
                for tab in dead_tabs {
                    layout.close_tab(tab)?;
                    changed = true;
                }
                // Workspace que ficou (ou já estava) sem aba some.
                while let Some(empty) = layout
                    .sessions
                    .iter()
                    .find(|w| w.tabs.is_empty())
                    .map(|w| w.id)
                {
                    layout.close_session(empty)?;
                }
                Ok(changed)
            },
            |changed| *changed,
        )?;
        Ok(())
    }

    /// Abre (ou foca, se já existe no workspace) uma aba de conteúdo — editor
    /// de arquivo, logs de container. Vive ao lado das abas de terminal do
    /// workspace, não num workspace dedicado como as páginas (Configurações).
    pub fn open_content_tab(
        &self,
        workspace: Option<WorkspaceId>,
        view: &str,
    ) -> Result<TabId, LayoutError> {
        self.mutate(|layout, _| {
            let tab = layout.open_content_tab(workspace, view)?;
            drop_stale_diff_views(layout);
            Ok(tab)
        })
    }

    /// ⌘[ — volta para a aba usada antes da atual no workspace ativo. `false`
    /// quando não há para onde voltar.
    pub fn back_tab(&self) -> Result<bool, LayoutError> {
        self.mutate_saving_if(
            |layout, _| {
                let moved = layout.back_tab()?;
                drop_stale_diff_views(layout);
                Ok(moved)
            },
            |moved| *moved,
        )
    }

    /// Sessão em foco no workspace ativo (pane ativo ou dona da aba de editor).
    pub fn active_session(&self) -> Option<SessionId> {
        self.active_sessions().first().copied()
    }

    /// Sessões do workspace ativo em ordem de preferência para resolver um
    /// arquivo: a em foco, as das abas usadas por último, depois as demais.
    /// Com a aba de logs em foco, "a sessão" é a do terminal de onde se veio.
    pub fn active_sessions(&self) -> Vec<SessionId> {
        self.read(|layout| {
            let Some(ws) = layout.active_session.and_then(|id| layout.session(id)) else {
                return Vec::new();
            };
            let tab_session = |tab: &tyba_registry::Tab| match tab.view.as_deref() {
                Some(view) => content_view_session(view),
                None => tab
                    .root
                    .as_ref()
                    .and_then(|r| tab.active_pane.and_then(|p| r.leaf_pty(p))),
            };
            let mut out: Vec<SessionId> = focused_session(ws).into_iter().collect();
            let recent = ws
                .history
                .iter()
                .rev()
                .filter_map(|id| ws.tabs.iter().find(|t| t.id == *id))
                .filter_map(tab_session);
            for s in recent.chain(ws.ptys()) {
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            out
        })
    }

    /// Há aba de editor aberta para a sessão em algum workspace? O painel de
    /// arquivos da sessão (watcher, LSP) não pode morrer enquanto houver.
    pub fn has_editor_tabs(&self, session: SessionId) -> bool {
        let of_session = |view: &str| editor_view_session(view) == Some(session);
        let extras = self.extras.read();
        extras.screens.values().any(|s| s.files.has(of_session))
            || self.read(|layout| {
                layout
                    .sessions
                    .iter()
                    .flat_map(|w| w.tabs.iter())
                    .any(|t| t.view.as_deref().is_some_and(of_session))
            })
    }

    /// Abre a tela de Arquivos da sessão com o arquivo `view` (`editor:…`) na
    /// aba interna. Devolve o workspace dela.
    pub fn open_file_screen(
        &self,
        session: SessionId,
        view: &str,
        preview: bool,
    ) -> Result<WorkspaceId, LayoutError> {
        let ws = self.open_workspace_side_view(session, &files_view(session))?;
        self.with_screens(ws, |s| s.files.open(view, preview))?;
        Ok(ws)
    }

    /// Muda o estado das telas cheias do workspace. Grava a tela de Arquivos
    /// (a de Docker não persiste, ver [`screens`]).
    pub fn with_screens<R>(
        &self,
        workspace: WorkspaceId,
        f: impl FnOnce(&mut screens::Screens) -> R,
    ) -> Result<R, LayoutError> {
        let mut extras = self.extras.write();
        let out = self.mutate_locked(&mut extras, |layout, extras| {
            if layout.session(workspace).is_none() {
                return Err(LayoutError::WorkspaceNotFound(workspace));
            }
            // Mexeu nas telas aqui: a entrada gravada passa a ser desta
            // execução.
            extras.foreign.remove(&workspace);
            Ok(f(extras.screens.entry(workspace).or_default()))
        })?;
        self.save_file_screens(&extras)?;
        Ok(out)
    }

    /// Painel lateral sem sessão dona (ex.: arquivos de um container) no
    /// workspace ativo.
    pub fn open_active_side_view(&self, view: &str) -> Result<WorkspaceId, LayoutError> {
        self.mutate(|layout, _| {
            let ws_id = layout
                .active_session
                .ok_or(LayoutError::NoActiveWorkspace)?;
            session_mut(layout, ws_id)?.side_view = Some(view.to_string());
            Ok(ws_id)
        })
    }
}

/// `editor:<antiga>:<rel>` → `editor:<nova>:<rel>` quando a sessão reabriu.
fn remap_editor_view(view: &str, remap: &HashMap<SessionId, SessionId>) -> String {
    match editor_view_session(view).and_then(|old| remap.get(&old).map(|new| (old, new))) {
        Some((old, new)) => view.replacen(&old.to_string(), &new.to_string(), 1),
        None => view.to_string(),
    }
}

/// O workspace Docker: onde cai a aba de container sem workspace ativo. Nasce
/// vazio — quem pede cria a aba em seguida — e some quando a última fecha.
fn ensure_docker_workspace(layout: &mut Layout) -> WorkspaceId {
    if let Some(ws) = layout
        .sessions
        .iter()
        .find(|w| w.kind == tyba_registry::SessionKind::Docker)
    {
        return ws.id;
    }
    let workspace = tyba_registry::Session {
        id: Uuid::new_v4(),
        label: DOCKER_WORKSPACE_NAME.to_string(),
        label_locked: true,
        repo_root: None,
        color: None,
        group: None,
        kind: tyba_registry::SessionKind::Docker,
        launch_config_id: None,
        active_tab: None,
        tabs: Vec::new(),
        side_view: None,
        side_ratio: DEFAULT_SIDE_RATIO,
        side_expanded: false,
        history: Vec::new(),
        created_at: Utc::now(),
    };
    let id = workspace.id;
    layout.sessions.push(workspace);
    id
}

fn push_pane_rows(
    node: &PaneNode,
    tab_id: &str,
    parent: Option<String>,
    position: Option<i64>,
    out: &mut Vec<PaneRow>,
) {
    match node {
        PaneNode::Leaf { id, session_id } => out.push(PaneRow {
            id: id.to_string(),
            tab_id: tab_id.to_string(),
            parent_id: parent,
            split: None,
            ratio: None,
            position,
            session_id: Some(session_id.to_string()),
        }),
        PaneNode::Split {
            id,
            split,
            ratio,
            first,
            second,
        } => {
            let id_str = id.to_string();
            out.push(PaneRow {
                id: id_str.clone(),
                tab_id: tab_id.to_string(),
                parent_id: parent,
                split: Some(split_str(*split).to_string()),
                ratio: Some(*ratio),
                position,
                session_id: None,
            });
            push_pane_rows(first, tab_id, Some(id_str.clone()), Some(0), out);
            push_pane_rows(second, tab_id, Some(id_str), Some(1), out);
        }
    }
}

pub fn pane_rows(root: &PaneNode, tab_id: &str) -> Vec<PaneRow> {
    let mut out = Vec::new();
    push_pane_rows(root, tab_id, None, None, &mut out);
    out
}

pub fn workspaces_to_rows(workspaces: &[Workspace]) -> LayoutRows {
    let mut rows = LayoutRows::default();
    for (wi, ws) in workspaces.iter().enumerate() {
        let ws_id = ws.id.to_string();
        rows.workspaces.push(WorkspaceRow {
            id: ws_id.clone(),
            name: ws.name.clone(),
            name_locked: Some(ws.name_locked as i64),
            repo_root: ws.repo_root.clone(),
            color: ws.color.clone(),
            group_name: ws.group.clone(),
            kind: Some(ws.kind.as_str().to_string()),
            launch_config_id: ws.launch_config_id.map(|id| id.to_string()),
            position: wi as i64,
            active_tab: ws.active_tab.map(|id| id.to_string()),
            side_view: ws.side_view.clone(),
            side_ratio: Some(ws.side_ratio),
            side_expanded: Some(ws.side_expanded as i64),
            created_at: ws.created_at.to_rfc3339(),
        });
        for (ti, tab) in ws.tabs.iter().enumerate() {
            let tab_id = tab.id.to_string();
            rows.tabs.push(TabRow {
                id: tab_id.clone(),
                workspace_id: Some(ws_id.clone()),
                title: tab.title.clone(),
                view: tab.view.clone(),
                position: ti as i64,
                active_pane: tab.active_pane.map(|id| id.to_string()),
                created_at: tab.created_at.to_rfc3339(),
            });
            if let Some(root) = &tab.root {
                push_pane_rows(root, &tab_id, None, None, &mut rows.panes);
            }
        }
    }
    rows
}

/// Uma subárvore lida do store: viva, ou vazia depois da poda das linhas
/// aposentadas (com os ids podados, para o foco achar quem ficou no lugar).
type Built = Result<PaneNode, Vec<PaneId>>;

/// `None` é linha malformada. Viewer aposentado vira subárvore vazia; split
/// com um filho vazio vira o outro, e com os dois vazios fica vazio e sobe.
/// `moved` recebe, de cada pane podado, a folha que tomou o lugar dele.
/// `depth`: o nível do nó (a raiz é 1). Acima do teto do registro a aba não
/// volta, como uma árvore ilegível: sem o teto, um laço de `parent_id` ou uma
/// árvore funda demais estourava a pilha no boot, e a migração para o daemon
/// seria recusada (`TreeTooDeep`).
fn build_node(
    id: &str,
    panes: &[PaneRow],
    moved: &mut HashMap<PaneId, PaneId>,
    depth: usize,
) -> Option<Built> {
    if depth > tyba_registry::tree::MAX_PANE_DEPTH {
        return None;
    }
    let row = panes.iter().find(|p| p.id == id)?;
    let pane_id = Uuid::parse_str(&row.id).ok()?;
    match row.split.as_deref() {
        None => {
            let session = row.session_id.as_deref()?;
            Some(Ok(PaneNode::Leaf {
                id: pane_id,
                session_id: Uuid::parse_str(session).ok()?,
            }))
        }
        Some(RETIRED_AGENT_VIEWER_ROW) => Some(Err(vec![pane_id])),
        Some(kind) => {
            let kind = parse_split(kind)?;
            let mut children: Vec<&PaneRow> = panes
                .iter()
                .filter(|p| p.parent_id.as_deref() == Some(id))
                .collect();
            children.sort_by_key(|p| p.position.unwrap_or(0));
            if children.len() != 2 {
                return None;
            }
            let first = build_node(&children[0].id, panes, moved, depth + 1)?;
            let second = build_node(&children[1].id, panes, moved, depth + 1)?;
            Some(match (first, second) {
                (Ok(first), Ok(second)) => Ok(PaneNode::Split {
                    id: pane_id,
                    split: kind,
                    ratio: row.ratio.unwrap_or(0.5).clamp(MIN_RATIO, MAX_RATIO),
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Ok(only), Err(pruned)) | (Err(pruned), Ok(only)) => {
                    let heir = only.first_leaf();
                    moved.extend(pruned.into_iter().map(|p| (p, heir)));
                    Ok(only)
                }
                (Err(mut a), Err(b)) => {
                    a.extend(b);
                    a.push(pane_id);
                    Err(a)
                }
            })
        }
    }
}

fn build_tab(row: &TabRow, panes: &[PaneRow], valid: &HashSet<SessionId>) -> Option<Tab> {
    let tab_id = Uuid::parse_str(&row.id).ok()?;
    let created_at = DateTime::parse_from_rfc3339(&row.created_at)
        .ok()?
        .with_timezone(&Utc);
    if let Some(view) = &row.view {
        // Tabs de diff eram a forma antiga (pré-painel lateral); ao carregar,
        // somem — o diff hoje é side_view do workspace.
        if view.starts_with(VIEW_DIFF_PREFIX) {
            return None;
        }
        // O painel antigo de containers virou a seção Compose da tela de
        // Docker (ver `load_remapped`).
        if view == RETIRED_VIEW_CONTAINERS {
            return None;
        }
        if view == RETIRED_VIEW_AGENT_BOARD {
            return None;
        }
        // Editor de sessão que não voltou: sem a raiz dela, o arquivo não abre.
        if content_view_session(view).is_some_and(|s| !valid.contains(&s)) {
            return None;
        }
        return Some(Tab {
            id: tab_id,
            title: row.title.clone(),
            view: Some(view.clone()),
            active_pane: None,
            root: None,
            zoomed: None,
            created_at,
        });
    }
    let root_row = panes
        .iter()
        .find(|p| p.tab_id == row.id && p.parent_id.is_none())?;
    let mut moved = HashMap::new();
    let root = build_node(&root_row.id, panes, &mut moved, 1)?
        .ok()?
        .retain_sessions(valid)?;
    let active_pane = row
        .active_pane
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
        .map(|id| moved.get(&id).copied().unwrap_or(id))
        .filter(|id| root.contains(*id))
        .unwrap_or_else(|| root.first_leaf());
    Some(Tab {
        id: tab_id,
        title: row.title.clone(),
        view: None,
        active_pane: Some(active_pane),
        root: Some(root),
        zoomed: None,
        created_at,
    })
}

/// O workspace ativo salvo estava com a aba aposentada de containers em foco?
fn on_retired_dashboard(rows: &LayoutRows, active: Option<WorkspaceId>) -> bool {
    let Some(active) = active.map(|id| id.to_string()) else {
        return false;
    };
    rows.workspaces
        .iter()
        .filter(|w| w.id == active)
        .filter_map(|w| w.active_tab.as_deref())
        .any(|tab| {
            rows.tabs
                .iter()
                .any(|t| t.id == tab && t.view.as_deref() == Some(RETIRED_VIEW_CONTAINERS))
        })
}

pub fn rows_to_workspaces(rows: &LayoutRows, valid: &HashSet<SessionId>) -> Vec<Workspace> {
    rows_to_workspaces_with(rows, valid, true)
}

/// [`rows_to_workspaces`]; `reopen` liga as regras que só valem ao reabrir
/// o app (o detalhe do subagente, que é da rodada, não volta). A releitura
/// do registro (gate da S2b-2a) passa só pela validação e pelas migrações
/// de formato antigo: a rodada continua viva.
fn rows_to_workspaces_with(
    rows: &LayoutRows,
    valid: &HashSet<SessionId>,
    reopen: bool,
) -> Vec<Workspace> {
    let mut ws_rows: Vec<&WorkspaceRow> = rows.workspaces.iter().collect();
    ws_rows.sort_by_key(|w| w.position);
    ws_rows
        .into_iter()
        .filter_map(|w| {
            let ws_id = Uuid::parse_str(&w.id).ok()?;
            let mut tab_rows: Vec<&TabRow> = rows
                .tabs
                .iter()
                .filter(|t| t.workspace_id.as_deref() == Some(w.id.as_str()))
                .collect();
            tab_rows.sort_by_key(|t| t.position);
            // O workspace próprio do quadro de agentes: sem a tela, sobraria
            // vazio na barra lateral.
            if !tab_rows.is_empty()
                && tab_rows
                    .iter()
                    .all(|t| t.view.as_deref() == Some(RETIRED_VIEW_AGENT_BOARD))
            {
                return None;
            }
            let (editor_tabs, tabs): (Vec<Tab>, Vec<Tab>) = tab_rows
                .into_iter()
                .filter_map(|t| build_tab(t, &rows.panes, valid))
                .partition(|t| t.view.as_deref().and_then(editor_view_session).is_some());
            // Aba de editor de layout antigo: o arquivo volta, mas dentro da
            // tela de Arquivos — a barra de cima é só de terminal e agente.
            let mut screens = screens::Screens::default();
            for tab in &editor_tabs {
                if let Some(view) = tab.view.as_deref() {
                    screens.files.open(view, false);
                }
            }
            let active_tab = w
                .active_tab
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|id| tabs.iter().any(|t| t.id == *id))
                .or_else(|| tabs.first().map(|t| t.id));
            let kind = WorkspaceKind::parse(w.kind.as_deref());
            // Workspace Docker sem aba (era só o painel de containers): some.
            if kind == WorkspaceKind::Docker && tabs.is_empty() {
                return None;
            }
            let created_at = DateTime::parse_from_rfc3339(&w.created_at)
                .ok()?
                .with_timezone(&Utc);
            // O painel antigo de túneis volta como a tela de Serviços, na seção
            // Túneis.
            let side_view =
                w.side_view
                    .as_deref()
                    .map(|view| match view.strip_prefix(VIEW_TUNNELS_PREFIX) {
                        Some(session) => {
                            screens.services.section = screens::ServicesSection::Tunnels;
                            format!("{VIEW_SERVICES_PREFIX}{session}")
                        }
                        None => view.to_string(),
                    });
            // O detalhe do subagente é da rodada: ao reabrir não há rodada nem
            // foco no tracker, e ele voltaria vazio para sempre.
            let side_view = side_view.filter(|view| {
                !(reopen && view.starts_with(VIEW_AGENTS_PREFIX))
                    && side_view_session(view).is_none_or(|s| valid.contains(&s))
            });
            Some(Workspace {
                id: ws_id,
                name: w.name.clone(),
                name_locked: w.name_locked.unwrap_or(0) != 0,
                repo_root: w.repo_root.clone(),
                color: w.color.clone(),
                group: w.group_name.clone(),
                kind,
                launch_config_id: w
                    .launch_config_id
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok()),
                active_tab,
                tabs,
                side_view,
                side_ratio: w
                    .side_ratio
                    .unwrap_or(DEFAULT_SIDE_RATIO)
                    .clamp(MIN_RATIO, MAX_RATIO),
                side_expanded: w.side_expanded.unwrap_or(0) != 0,
                history: Vec::new(),
                screens,
                created_at,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Tab {
        fn from_view(view: &str) -> Self {
            view::tab(&tyba_registry::Tab::from_view(view))
        }

        fn from_session(session: SessionId) -> Self {
            view::tab(&tyba_registry::Tab::from_pty(session))
        }
    }

    impl PaneNode {
        fn id(&self) -> PaneId {
            match self {
                PaneNode::Leaf { id, .. } | PaneNode::Split { id, .. } => *id,
            }
        }
    }

    fn manager() -> LayoutManager {
        LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()))
    }

    /// Disco que recusa toda gravação (cheio, E/S do SQLite).
    struct FailingStorage;

    impl tyba_registry::Storage for FailingStorage {
        fn load(&self) -> Result<Option<Layout>, tyba_registry::StorageError> {
            Ok(None)
        }
        fn save(&self, _: &Layout) -> Result<(), tyba_registry::StorageError> {
            Err(tyba_registry::StorageError::Io(std::io::Error::other(
                "disco cheio",
            )))
        }
    }

    /// Com a gravação falhando, a mudança vale na memória (o dono segue
    /// abrindo aba, dividindo e fechando pane) e o erro volta a quem chamou.
    #[test]
    fn a_failed_save_keeps_the_change_in_memory() {
        let mgr = LayoutManager {
            store: Arc::new(Store::open_in_memory().unwrap()),
            registry: Registry::new(
                Layout::default(),
                Box::new(FailingStorage),
                Box::new(|s| s.to_string()),
            ),
            target: Default::default(),
            extras: RwLock::new(Extras::default()),
            known: RwLock::new(None),
            notice: RwLock::new(None),
            windows: Mutex::new(windows::Windows::default()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            background: Background::default(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            reconnected: RwLock::new(None),
        };
        let s0 = sid();
        assert!(matches!(
            mgr.create_workspace("dev", None, s0),
            Err(LayoutError::Storage(_))
        ));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        let pane = mgr.pane_of_session(s0).unwrap();
        let s1 = sid();
        assert!(mgr.split_pane(pane, SplitKind::V, s1).is_err());
        let pane1 = mgr.pane_of_session(s1).expect("split na memória");
        assert!(mgr.close_pane(pane1).is_err());
        assert!(mgr.pane_of_session(s1).is_none());
    }

    fn sid() -> SessionId {
        Uuid::new_v4()
    }

    /// S3: duas janelas, cada uma com a sua sessão ativa. A lateral (a lista
    /// de sessões) é a mesma nas duas; o layout guarda a da janela da vez.
    #[test]
    fn each_window_shows_its_own_active_session() {
        let mgr = manager();
        let a = mgr.create_workspace("a", None, sid()).unwrap();
        let b = mgr.create_workspace("b", None, sid()).unwrap();
        assert!(!mgr.window_focused("main").unwrap());
        mgr.activate_workspace_in("main", a).unwrap();
        // ⌘⇧N: a janela nova começa na sessão de quem a abriu…
        assert_eq!(mgr.state_for_window("nova").active_workspace, Some(a));
        assert!(!mgr.window_focused("nova").unwrap());
        // …e escolhe outra só para ela.
        mgr.activate_workspace_in("nova", b).unwrap();
        assert_eq!(mgr.state_for_window("nova").active_workspace, Some(b));
        assert_eq!(mgr.state_for_window("main").active_workspace, Some(a));
        assert_eq!(mgr.state_for_window("main").workspaces.len(), 2);
        // A volta do foco devolve ao layout a sessão da janela.
        assert!(mgr.window_focused("main").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(a));
        assert_eq!(mgr.state_for_window("nova").active_workspace, Some(b));
        // A sessão criada na janela da vez é dela, não da outra.
        let c = mgr.create_workspace("c", None, sid()).unwrap();
        assert_eq!(mgr.state_for_window("main").active_workspace, Some(c));
        assert_eq!(mgr.state_for_window("nova").active_workspace, Some(b));
    }

    /// S3: a sessão ativa de uma janela fechada em outra janela: a primeira
    /// passa à vizinha; a da vez não muda.
    #[test]
    fn closing_the_active_session_of_another_window_moves_it_to_the_neighbor() {
        let mgr = manager();
        // Decisão 5 (janela separada desligada).
        mgr.windows.lock().separate = false;
        let a = mgr.create_workspace("a", None, sid()).unwrap();
        let b = mgr.create_workspace("b", None, sid()).unwrap();
        let c = mgr.create_workspace("c", None, sid()).unwrap();
        mgr.activate_workspace_in("um", b).unwrap();
        mgr.activate_workspace_in("dois", a).unwrap();
        mgr.close_workspace(b).unwrap();
        assert_eq!(mgr.state_for_window("um").active_workspace, Some(c));
        assert_eq!(mgr.state_for_window("dois").active_workspace, Some(a));
        // E a volta à janela "um" ativa a vizinha no layout.
        assert!(mgr.window_focused("um").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(c));
    }

    /// S3: a janela da vez fecha a própria sessão ativa: a regra de sempre
    /// (a vizinha), e a outra janela fica onde estava.
    #[test]
    fn closing_the_own_active_session_keeps_the_other_window() {
        let mgr = manager();
        let a = mgr.create_workspace("a", None, sid()).unwrap();
        let b = mgr.create_workspace("b", None, sid()).unwrap();
        let c = mgr.create_workspace("c", None, sid()).unwrap();
        mgr.activate_workspace_in("um", a).unwrap();
        mgr.activate_workspace_in("dois", b).unwrap();
        mgr.close_workspace(b).unwrap();
        // A da vez vai à vizinha (a seguinte); a outra fica onde estava.
        assert_eq!(mgr.state_for_window("dois").active_workspace, Some(c));
        assert_eq!(mgr.state_for_window("um").active_workspace, Some(a));
    }

    /// Duas janelas: "a" (a da vez) em `sa`, "b" em `sb`. Devolve as
    /// sessões e o PTY do pane de cada uma.
    fn two_windows(mgr: &LayoutManager) -> (WorkspaceId, WorkspaceId, SessionId, SessionId) {
        let (pa, pb) = (sid(), sid());
        let sa = mgr.create_workspace("a", None, pa).unwrap();
        let sb = mgr.create_workspace("b", None, pb).unwrap();
        mgr.activate_workspace_in("b", sb).unwrap();
        mgr.activate_workspace_in("a", sa).unwrap();
        (sa, sb, pa, pb)
    }

    fn shown(mgr: &LayoutManager, label: &str) -> Option<WorkspaceId> {
        mgr.state_for_window(label).active_workspace
    }

    /// Gate da S3a (F1): a CLI/agente (sem janela) divide, foca ou abre aba
    /// na sessão que outra janela mostra: cada janela continua na sua.
    #[test]
    fn a_command_from_outside_never_takes_the_current_window() {
        let mgr = manager();
        // Decisão 5 (janela separada desligada).
        mgr.windows.lock().separate = false;
        let (sa, sb, _, pb) = two_windows(&mgr);
        let pane = mgr.pane_of_session(pb).unwrap();
        mgr.split_pane(pane, SplitKind::V, sid()).unwrap();
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
        mgr.focus_pane(pane).unwrap();
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
        mgr.create_tab(sid(), Some(sb)).unwrap();
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
        // E o foco de volta à "b" mostra o que a CLI fez lá.
        assert!(mgr.window_focused("b").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(sb));
    }

    /// Gate da S3a (F1): o clique no terminal da janela "b" antes de o foco
    /// chegar (o mesmo para soltar arquivo e abrir aba): "b" vira a da vez,
    /// mostra a sua, e "a" fica na dela.
    #[test]
    fn a_command_from_another_window_changes_only_that_window() {
        let mgr = manager();
        let (sa, sb, _, pb) = two_windows(&mgr);
        let pane = mgr.pane_of_session(pb).unwrap();
        {
            let _b = in_window("b");
            mgr.focus_pane(pane).unwrap();
        }
        assert_eq!(mgr.state().active_workspace, Some(sb));
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
        // O foco que chega depois não troca nada.
        assert!(!mgr.window_focused("b").unwrap());
        {
            let _a = in_window("a");
            mgr.split_pane(
                mgr.pane_of_session(sid_of(&mgr, sa)).unwrap(),
                SplitKind::H,
                sid(),
            )
            .unwrap();
        }
        assert_eq!(mgr.state().active_workspace, Some(sa));
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
        // Fora do escopo, a mutação volta a ser "de fora".
        assert_eq!(windows::origin(), None);
    }

    /// O PTY do primeiro pane da sessão `ws`.
    fn sid_of(mgr: &LayoutManager, ws: WorkspaceId) -> SessionId {
        mgr.read(|l| l.session(ws).unwrap().ptys()[0])
    }

    /// Gate da S3a (F1): com uma janela só, a CLI que age em outra sessão
    /// leva a janela para lá, como antes da S3. E sem janela que mostre a
    /// sessão, a janela da vez também vai.
    #[test]
    fn with_one_window_a_command_from_outside_moves_it_as_before() {
        let mgr = manager();
        let (pa, pb) = (sid(), sid());
        let sa = mgr.create_workspace("a", None, pa).unwrap();
        let sb = mgr.create_workspace("b", None, pb).unwrap();
        mgr.activate_workspace_in("a", sa).unwrap();
        let pane = mgr.pane_of_session(pb).unwrap();
        mgr.split_pane(pane, SplitKind::V, sid()).unwrap();
        assert_eq!(shown(&mgr, "a"), Some(sb));
        mgr.focus_pane(mgr.pane_of_session(pa).unwrap()).unwrap();
        assert_eq!(shown(&mgr, "a"), Some(sa));
        // Duas janelas, sessão que nenhuma mostra: a da vez vai.
        let sc = mgr.create_workspace("c", None, sid()).unwrap();
        mgr.activate_workspace_in("a", sa).unwrap();
        mgr.activate_workspace_in("b", sb).unwrap();
        mgr.create_tab(sid(), Some(sc)).unwrap();
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sc)));
    }

    /// Gate da S3a: trocas de foco rápidas, de threads diferentes, nunca se
    /// cruzam: cada janela termina na sua.
    #[test]
    fn rapid_focus_switches_keep_each_window_on_its_session() {
        let mgr = Arc::new(manager());
        let (sa, sb, _, _) = two_windows(&mgr);
        // A→B→A em série.
        assert!(mgr.window_focused("b").unwrap());
        assert!(mgr.window_focused("a").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(sa));
        let threads: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|first| {
                let mgr = Arc::clone(&mgr);
                std::thread::spawn(move || {
                    let other = if first == "a" { "b" } else { "a" };
                    for _ in 0..500 {
                        mgr.window_focused(first).unwrap();
                        mgr.window_focused(other).unwrap();
                        // Quem é a da vez varia; a sessão de cada janela, não.
                        assert_eq!(shown(&mgr, "a"), Some(sa));
                        assert_eq!(shown(&mgr, "b"), Some(sb));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!((shown(&mgr, "a"), shown(&mgr, "b")), (Some(sa), Some(sb)));
    }

    /// Gate da S3a: o foco atrasado de uma janela que já fechou não a
    /// recoloca no mapa nem tira a da vez.
    #[test]
    fn a_late_focus_of_a_closed_window_is_ignored() {
        let mgr = manager();
        let (sa, _, _, _) = two_windows(&mgr);
        mgr.window_closed("b");
        assert!(!mgr.window_focused("b").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(sa));
        assert!(!mgr.window_focused("a").unwrap());
    }

    /// S3: a janela que fecha é esquecida; a que ganha foco depois devolve a
    /// sessão dela ao layout.
    #[test]
    fn a_closed_window_hands_over_to_the_next_focused() {
        let mgr = manager();
        let a = mgr.create_workspace("a", None, sid()).unwrap();
        let b = mgr.create_workspace("b", None, sid()).unwrap();
        mgr.activate_workspace_in("um", a).unwrap();
        mgr.activate_workspace_in("dois", b).unwrap();
        mgr.window_closed("dois");
        assert!(mgr.window_focused("um").unwrap());
        assert_eq!(mgr.state().active_workspace, Some(a));
        // Um label reaproveitado nasce sem sessão própria.
        assert_eq!(mgr.state_for_window("dois").active_workspace, Some(a));
    }

    /// Uma árvore em escada com `depth` níveis (a raiz é 1).
    fn chain(depth: usize, valid: &mut HashSet<SessionId>) -> PaneNode {
        let leaf = |valid: &mut HashSet<SessionId>| {
            let session_id = sid();
            valid.insert(session_id);
            PaneNode::Leaf {
                id: Uuid::new_v4(),
                session_id,
            }
        };
        if depth == 1 {
            return leaf(valid);
        }
        PaneNode::Split {
            id: Uuid::new_v4(),
            split: SplitKind::V,
            ratio: 0.5,
            first: Box::new(leaf(valid)),
            second: Box::new(chain(depth - 1, valid)),
        }
    }

    /// Árvore acima do teto no SQLite (gate da S1b): o boot não recursa sem
    /// fim e a aba não volta, então a migração para o daemon nunca leva uma
    /// árvore que ele recusaria (`TreeTooDeep`). No teto, volta inteira.
    #[test]
    fn a_tree_deeper_than_the_cap_does_not_come_back_from_the_rows() {
        let max = tyba_registry::tree::MAX_PANE_DEPTH;
        let mgr = manager();
        mgr.create_workspace("dev", None, sid()).unwrap();
        let template = mgr.state().workspaces[0].clone();
        for (depth, comes_back) in [(max, true), (max + 1, false), (max * 8, false)] {
            let mut valid = HashSet::new();
            let mut ws = template.clone();
            ws.tabs[0].root = Some(chain(depth, &mut valid));
            let back = rows_to_workspaces(&workspaces_to_rows(&[ws]), &valid);
            assert_eq!(back[0].tabs.len(), usize::from(comes_back), "{depth}");
        }
    }

    fn ws(mgr: &LayoutManager) -> WorkspaceId {
        mgr.create_workspace("dev", None, sid()).unwrap()
    }

    #[test]
    fn create_workspace_starts_with_one_tab_and_activates() {
        let mgr = manager();
        let s = sid();
        let id = mgr
            .create_workspace("api", Some("/repo".into()), s)
            .unwrap();
        let state = mgr.state();
        assert_eq!(state.active_workspace, Some(id));
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].name, "api");
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        assert!(matches!(
            state.workspaces[0].tabs[0].root,
            Some(PaneNode::Leaf { session_id, .. }) if session_id == s
        ));
    }

    #[test]
    fn create_tab_defaults_to_active_workspace() {
        let mgr = manager();
        let w1 = ws(&mgr);
        let w2 = ws(&mgr);
        let tab = mgr.create_tab(sid(), None).unwrap();
        let state = mgr.state();
        let target = state.workspaces.iter().find(|w| w.id == w2).unwrap();
        assert_eq!(target.tabs.len(), 2);
        assert_eq!(target.active_tab, Some(tab));
        let other = state.workspaces.iter().find(|w| w.id == w1).unwrap();
        assert_eq!(other.tabs.len(), 1);
    }

    #[test]
    fn create_tab_without_workspace_fails_when_none_active() {
        let mgr = manager();
        assert!(matches!(
            mgr.create_tab(sid(), None).unwrap_err(),
            LayoutError::NoActiveWorkspace
        ));
    }

    #[test]
    fn close_tab_returns_bound_sessions_and_keeps_workspace() {
        let mgr = manager();
        ws(&mgr);
        let s2 = sid();
        let tab = mgr.create_tab(s2, None).unwrap();
        let pane = mgr.state().workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .unwrap()
            .active_pane
            .unwrap();
        let s3 = sid();
        mgr.split_pane(pane, SplitKind::V, s3).unwrap();

        let bound = mgr.close_tab(tab).unwrap();
        assert_eq!(bound.len(), 2);
        assert!(bound.contains(&s2) && bound.contains(&s3));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].tabs.len(), 1);
    }

    #[test]
    fn closing_last_tab_closes_workspace() {
        let mgr = manager();
        ws(&mgr);
        let tab = mgr.state().workspaces[0].tabs[0].id;
        mgr.close_tab(tab).unwrap();
        let state = mgr.state();
        assert!(state.workspaces.is_empty());
        assert_eq!(state.active_workspace, None);
    }

    #[test]
    fn closing_last_tab_activates_neighbor_workspace() {
        let mgr = manager();
        let w1 = ws(&mgr);
        let w2 = ws(&mgr);
        let tab = mgr
            .state()
            .workspaces
            .iter()
            .find(|w| w.id == w2)
            .unwrap()
            .tabs[0]
            .id;
        mgr.close_tab(tab).unwrap();
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.active_workspace, Some(w1));
    }

    #[test]
    fn closing_last_pane_of_last_tab_closes_workspace() {
        let mgr = manager();
        ws(&mgr);
        let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        mgr.close_pane(pane).unwrap();
        let state = mgr.state();
        assert!(state.workspaces.is_empty());
        assert_eq!(state.active_workspace, None);
    }

    #[test]
    fn close_workspace_returns_all_bound_sessions() {
        let mgr = manager();
        let s1 = sid();
        let id = mgr.create_workspace("x", None, s1).unwrap();
        let s2 = sid();
        mgr.create_tab(s2, Some(id)).unwrap();

        let bound = mgr.close_workspace(id).unwrap();
        assert_eq!(bound.len(), 2);
        assert!(mgr.state().workspaces.is_empty());
        assert_eq!(mgr.state().active_workspace, None);
    }

    #[test]
    fn activate_tab_also_activates_its_workspace() {
        let mgr = manager();
        let w1 = ws(&mgr);
        let w1_tab = mgr.state().workspaces[0].tabs[0].id;
        ws(&mgr);
        mgr.activate_tab(w1_tab).unwrap();
        assert_eq!(mgr.state().active_workspace, Some(w1));
    }

    #[test]
    fn open_session_focuses_existing_binding_across_workspaces() {
        let mgr = manager();
        let s1 = sid();
        let w1 = mgr.create_workspace("a", None, s1).unwrap();
        ws(&mgr);
        mgr.open_session(s1).unwrap();
        let state = mgr.state();
        assert_eq!(state.active_workspace, Some(w1));
    }

    #[test]
    fn open_session_unbound_creates_tab_in_active_workspace() {
        let mgr = manager();
        let id = ws(&mgr);
        let s = sid();
        mgr.open_session(s).unwrap();
        let state = mgr.state();
        let target = state.workspaces.iter().find(|w| w.id == id).unwrap();
        assert_eq!(target.tabs.len(), 2);
    }

    #[test]
    fn split_and_close_pane_promote_sibling() {
        let mgr = manager();
        ws(&mgr);
        let first_pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let s2 = sid();
        let second = mgr.split_pane(first_pane, SplitKind::H, s2).unwrap();

        let unbound = mgr.close_pane(second).unwrap();
        assert_eq!(unbound, vec![s2]);
        let state = mgr.state();
        assert_eq!(
            state.workspaces[0].tabs[0].root.as_ref().unwrap().id(),
            first_pane
        );
        assert_eq!(state.workspaces[0].tabs[0].active_pane, Some(first_pane));
    }

    /// Revisão do ede81d94 (B1): o pane que a CLI remota abre não muda a
    /// tela, nem com o foco numa aba sem pane (uma tela, como diff/git/CI).
    #[test]
    fn place_unfocused_never_changes_what_the_owner_looks_at() {
        let mgr = manager();
        let a = mgr.create_workspace("a", None, sid()).unwrap();
        mgr.create_workspace("b", None, sid()).unwrap();
        mgr.open_view_tab("settings").unwrap();
        let before = mgr.state();
        assert_eq!(mgr.focused_pane(), None, "o dono olha uma tela sem pane");
        let ws_a = |state: &LayoutState| {
            state
                .workspaces
                .iter()
                .find(|w| w.id == a)
                .cloned()
                .unwrap()
        };
        let pane_a = ws_a(&before).tabs[0].active_pane.unwrap();

        mgr.place_unfocused(sid(), Placement::Split(pane_a, SplitKind::H))
            .unwrap();
        mgr.place_unfocused(sid(), Placement::Tab(Some(a))).unwrap();

        let after = mgr.state();
        assert_eq!(after.active_workspace, before.active_workspace);
        assert_eq!(mgr.focused_pane(), None);
        let (was, now) = (ws_a(&before), ws_a(&after));
        assert_eq!(now.tabs.len(), 2, "a aba nova entrou");
        assert_eq!(now.active_tab, was.active_tab);
        assert_eq!(now.tabs[0].active_pane, Some(pane_a), "o foco da aba ficou");
    }

    #[test]
    fn session_disposed_removes_bindings_everywhere() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("a", None, s).unwrap();
        mgr.session_disposed(s).unwrap();
        let state = mgr.state();
        assert!(state.workspaces.is_empty());
    }

    #[test]
    fn ratio_is_clamped_and_leaf_rejected() {
        let mgr = manager();
        ws(&mgr);
        let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        mgr.split_pane(pane, SplitKind::V, sid()).unwrap();
        let split_id = mgr.state().workspaces[0].tabs[0]
            .root
            .as_ref()
            .unwrap()
            .id();

        mgr.set_split_ratio(split_id, 0.01, true).unwrap();
        match &mgr.state().workspaces[0].tabs[0].root {
            Some(PaneNode::Split { ratio, .. }) => {
                assert!((ratio - MIN_RATIO).abs() < f64::EPSILON)
            }
            _ => panic!("esperava split"),
        }
        assert!(matches!(
            mgr.set_split_ratio(pane, 0.5, true).unwrap_err(),
            LayoutError::NotASplit(_)
        ));
    }

    #[test]
    fn pane_share_sets_the_side_of_the_pane_and_rejects_a_lone_pane() {
        let mgr = manager();
        ws(&mgr);
        let left = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        assert!(matches!(
            mgr.set_pane_share(left, 0.3).unwrap_err(),
            LayoutError::NotASplit(_)
        ));
        let right = mgr.split_pane(left, SplitKind::V, sid()).unwrap();
        let ratio = |mgr: &LayoutManager| match &mgr.state().workspaces[0].tabs[0].root {
            Some(PaneNode::Split { ratio, .. }) => *ratio,
            _ => panic!("esperava split"),
        };
        mgr.set_pane_share(left, 0.3).unwrap();
        assert!((ratio(&mgr) - 0.3).abs() < 1e-9);
        // O pane da direita com 30% deixa 70% para o da esquerda.
        mgr.set_pane_share(right, 0.3).unwrap();
        assert!((ratio(&mgr) - 0.7).abs() < 1e-9);
        mgr.set_pane_share(right, 0.99).unwrap();
        assert!((ratio(&mgr) - MIN_RATIO).abs() < 1e-9);
    }

    #[test]
    fn move_tab_reorders_within_workspace() {
        let mgr = manager();
        let id = ws(&mgr);
        let t1 = mgr.state().workspaces[0].tabs[0].id;
        let t2 = mgr.create_tab(sid(), Some(id)).unwrap();
        let t3 = mgr.create_tab(sid(), Some(id)).unwrap();

        mgr.move_tab(t3, 0).unwrap();
        let ids: Vec<TabId> = mgr.state().workspaces[0]
            .tabs
            .iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec![t3, t1, t2]);
    }

    #[test]
    fn move_workspace_reorders_and_survives_reload() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (s1, s2, s3) = (sid(), sid(), sid());
        let (a, b, c) = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            let a = mgr.create_workspace("a", None, s1).unwrap();
            let b = mgr.create_workspace("b", None, s2).unwrap();
            let c = mgr.create_workspace("c", None, s3).unwrap();
            mgr.move_workspace(c, a, false).unwrap();
            (a, b, c)
        };
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s1, s2, s3]));
        let ids: Vec<WorkspaceId> = mgr.state().workspaces.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![c, a, b]);
    }

    #[test]
    fn layout_round_trips_through_store() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s1 = sid();
        let s2 = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", Some("/repo".into()), s1)
                .unwrap();
            let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
            mgr.split_pane(pane, SplitKind::H, s2).unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s1, s2]));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].name, "api");
        assert_eq!(state.workspaces[0].repo_root.as_deref(), Some("/repo"));
        assert!(matches!(
            state.workspaces[0].tabs[0].root,
            Some(PaneNode::Split { .. })
        ));
    }

    /// Princípio 10: nome de workspace e título de aba passam pela redação
    /// antes do SQLite; na memória (a tela, a CLI) fica o que o dono digitou.
    /// Segredo sintético, inventado para o teste.
    #[test]
    fn workspace_name_and_tab_title_are_redacted_before_the_store() {
        let fake = format!("sk-{}", "Zq9fake0TestOnly1x".repeat(3));
        assert!(fake.len() >= 43);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mgr = LayoutManager::new(Arc::clone(&store));
        let s = sid();
        let id = mgr.create_workspace("dev", None, s).unwrap();
        mgr.rename_workspace(id, &format!("deploy {fake}")).unwrap();
        let mut titled = mgr.state().workspaces[0].clone();
        titled.id = Uuid::new_v4();
        titled.tabs = vec![Tab::from_session(sid())];
        titled.tabs[0].title = Some(format!("export KEY={fake}"));
        mgr.insert_workspace(titled).unwrap();

        let rows = store.load_layout().unwrap();
        let saved = format!(
            "{:?}{:?}",
            rows.workspaces.iter().map(|w| &w.name).collect::<Vec<_>>(),
            rows.tabs.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        assert!(!saved.contains(&fake), "{saved}");
        assert!(saved.contains("deploy "), "{saved}");
        let state = mgr.state();
        assert_eq!(state.workspaces[0].name, format!("deploy {fake}"));
        assert_eq!(
            state.workspaces[1].tabs[0].title.as_deref(),
            Some(format!("export KEY={fake}").as_str())
        );
    }

    #[test]
    fn load_gc_drops_dead_panes_but_keeps_empty_workspace() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let dead = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", Some("/repo".into()), dead)
                .unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::new());
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert!(state.workspaces[0].tabs.is_empty());
        assert_eq!(state.workspaces[0].active_tab, None);
        assert_eq!(state.active_workspace, Some(state.workspaces[0].id));
    }

    #[test]
    fn load_drops_the_subagent_detail_but_keeps_other_side_views() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (a, b) = (sid(), sid());
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, a).unwrap();
            mgr.create_workspace("web", None, b).unwrap();
            assert!(mgr.open_side_view_beside(a, &agents_view(a)).unwrap());
            mgr.open_workspace_side_view(b, &diff_view(b)).unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([a, b]));
        let views: Vec<Option<String>> = mgr
            .state()
            .workspaces
            .into_iter()
            .map(|w| w.side_view)
            .collect();
        assert_eq!(views, vec![None, Some(diff_view(b))]);
    }

    #[test]
    fn workspace_of_session_acha_o_dono_e_ignora_sessao_solta() {
        let mgr = manager();
        let session = SessionId::new_v4();
        let ws = mgr.create_workspace("x", None, session).unwrap();
        assert_eq!(mgr.workspace_of_session(session), Some(ws));
        assert_eq!(mgr.workspace_of_session(SessionId::new_v4()), None);
    }

    #[test]
    fn open_view_tab_uses_dedicated_workspace_and_is_singleton() {
        let mgr = manager();
        let w1 = ws(&mgr);
        mgr.open_view_tab(VIEW_SETTINGS).unwrap();
        let state = mgr.state();
        // A view não vira aba do workspace de terminal: ganha o seu próprio.
        let terminal = state.workspaces.iter().find(|w| w.id == w1).unwrap();
        assert_eq!(terminal.tabs.len(), 1);
        let settings_ws = state
            .workspaces
            .iter()
            .find(|w| {
                w.id != w1
                    && w.tabs
                        .iter()
                        .any(|t| t.view.as_deref() == Some(VIEW_SETTINGS))
            })
            .unwrap();
        assert_eq!(settings_ws.tabs.len(), 1);
        assert_eq!(state.active_workspace, Some(settings_ws.id));
        let settings_ws_id = settings_ws.id;
        let total = state.workspaces.len();

        // Reabrir foca o mesmo workspace de settings (singleton), sem duplicar.
        ws(&mgr);
        mgr.open_view_tab(VIEW_SETTINGS).unwrap();
        let state = mgr.state();
        assert_eq!(
            state
                .workspaces
                .iter()
                .filter(|w| w
                    .tabs
                    .iter()
                    .any(|t| t.view.as_deref() == Some(VIEW_SETTINGS)))
                .count(),
            1
        );
        assert_eq!(state.active_workspace, Some(settings_ws_id));
        assert_eq!(state.workspaces.len(), total + 1);
    }

    #[test]
    fn open_view_tab_without_workspace_creates_fallback() {
        let mgr = manager();
        mgr.open_view_tab(VIEW_SETTINGS).unwrap();
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].name, FALLBACK_WORKSPACE_NAME);
        assert_eq!(
            state.workspaces[0].tabs[0].view.as_deref(),
            Some(VIEW_SETTINGS)
        );
        assert_eq!(state.active_workspace, Some(state.workspaces[0].id));
    }

    #[test]
    fn docker_workspace_is_created_once_and_empty() {
        let mgr = manager();
        let first = mgr.docker_workspace().unwrap();
        let second = mgr.docker_workspace().unwrap();
        assert_eq!(first, second);
        let state = mgr.state();
        let ws = state.workspaces.iter().find(|w| w.id == first).unwrap();
        assert_eq!(ws.kind, WorkspaceKind::Docker);
        assert_eq!(ws.name, DOCKER_WORKSPACE_NAME);
        assert!(ws.tabs.is_empty());
    }

    #[test]
    fn closing_last_container_tab_closes_docker_workspace() {
        let mgr = manager();
        let docker_id = mgr.docker_workspace().unwrap();
        let tab = mgr.create_tab(sid(), Some(docker_id)).unwrap();
        mgr.close_tab(tab).unwrap();
        assert!(mgr.state().workspaces.is_empty());
        assert_ne!(mgr.docker_workspace().unwrap(), docker_id);
    }

    /// Layout salvo com o workspace Docker antigo (aba `containers`).
    fn retired_dashboard(extra_tab: Option<SessionId>) -> Workspace {
        let view = Tab::from_view(RETIRED_VIEW_CONTAINERS);
        let mut tabs = vec![view.clone()];
        if let Some(s) = extra_tab {
            tabs.push(Tab::from_session(s));
        }
        Workspace {
            id: Uuid::new_v4(),
            name: DOCKER_WORKSPACE_NAME.to_string(),
            name_locked: true,
            repo_root: None,
            color: None,
            group: None,
            kind: WorkspaceKind::Docker,
            launch_config_id: None,
            active_tab: Some(view.id),
            tabs,
            side_view: None,
            side_ratio: DEFAULT_SIDE_RATIO,
            side_expanded: false,
            history: Vec::new(),
            screens: Default::default(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn retired_dashboard_workspace_is_dropped_and_lands_on_compose() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let user = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            let user = mgr.create_workspace("api", None, s).unwrap();
            // Inserir ativa o Docker: o app fechou no painel antigo.
            mgr.insert_workspace(retired_dashboard(None)).unwrap();
            user
        };
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.active_workspace, Some(user));
        assert_eq!(
            state.workspaces[0].screens.docker.section,
            screens::DockerSection::Compose
        );
    }

    #[test]
    fn retired_view_tab_goes_but_container_tabs_stay() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.insert_workspace(retired_dashboard(Some(s))).unwrap();
        }
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        let ws = &state.workspaces[0];
        assert_eq!(ws.kind, WorkspaceKind::Docker);
        assert_eq!(ws.tabs.len(), 1);
        assert!(ws.tabs[0].view.is_none());
        assert_eq!(ws.active_tab, Some(ws.tabs[0].id));
    }

    #[test]
    fn retired_agent_board_workspace_is_dropped_on_load() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let user = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            let user = mgr.create_workspace("api", None, s).unwrap();
            // Abrir ativa o workspace da tela: o app fechou no quadro.
            mgr.open_view_tab(RETIRED_VIEW_AGENT_BOARD).unwrap();
            assert_eq!(mgr.state().workspaces.len(), 2);
            assert_ne!(mgr.state().active_workspace, Some(user));
            user
        };
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        assert_eq!(state.active_workspace, Some(user));
        // O que voltou ao disco também já está sem ela.
        assert!(store
            .load_layout()
            .unwrap()
            .tabs
            .iter()
            .all(|t| t.view.is_none()));
    }

    #[test]
    fn retired_agent_board_alone_loads_as_an_empty_layout() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        LayoutManager::new(Arc::clone(&store))
            .open_view_tab(RETIRED_VIEW_AGENT_BOARD)
            .unwrap();
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::new());
        let state = mgr.state();
        assert!(state.workspaces.is_empty());
        assert_eq!(state.active_workspace, None);
    }

    /// O mesmo descarte quando o layout vem do registro do daemon.
    #[test]
    fn retired_agent_board_is_dropped_from_the_daemon_layout_too() {
        let s = sid();
        let before = manager();
        let user = before.create_workspace("api", None, s).unwrap();
        before.open_view_tab(RETIRED_VIEW_AGENT_BOARD).unwrap();
        let from = before.read(Layout::clone);
        assert_eq!(from.sessions.len(), 2);

        let mgr = manager();
        mgr.load_remapped_from(&HashSet::from([s]), &HashMap::new(), Some(from));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].id, user);
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        assert!(state.workspaces[0].tabs[0].view.is_none());
        assert_eq!(state.active_workspace, Some(user));
    }

    #[test]
    fn retired_agent_board_tab_goes_but_the_other_tabs_stay() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let mut rows = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
            workspaces_to_rows(&mgr.state().workspaces)
        };
        let board = Uuid::new_v4().to_string();
        rows.tabs.push(TabRow {
            id: board.clone(),
            workspace_id: Some(rows.workspaces[0].id.clone()),
            title: None,
            view: Some(RETIRED_VIEW_AGENT_BOARD.to_string()),
            position: 1,
            active_pane: None,
            created_at: Utc::now().to_rfc3339(),
        });
        rows.workspaces[0].active_tab = Some(board);
        store.save_layout(&rows).unwrap();

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        let ws = &state.workspaces[0];
        assert_eq!(ws.tabs.len(), 1);
        assert!(ws.tabs[0].view.is_none());
        assert_eq!(ws.active_tab, Some(ws.tabs[0].id));
    }

    #[test]
    fn untouched_layout_keeps_containers_section() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
        }
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        assert_eq!(
            mgr.state().workspaces[0].screens.docker.section,
            screens::DockerSection::Containers
        );
    }

    #[test]
    fn side_view_opens_in_session_workspace_and_closes_clean() {
        let mgr = manager();
        let s = sid();
        let ws_id = mgr.create_workspace("api", None, s).unwrap();
        ws(&mgr); // outro workspace ativo

        let opened = mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();
        assert_eq!(opened, ws_id);
        let state = mgr.state();
        assert_eq!(state.active_workspace, Some(ws_id));
        let target = state.workspaces.iter().find(|w| w.id == ws_id).unwrap();
        assert_eq!(target.side_view.as_deref(), Some(diff_view(s).as_str()));

        mgr.set_side_view_expanded(ws_id, true).unwrap();
        assert!(mgr.state().workspaces[0].side_expanded);

        mgr.close_side_view(ws_id).unwrap();
        let target = &mgr.state().workspaces[0];
        assert_eq!(target.side_view, None);
        assert!(!target.side_expanded);
        // Fechar o painel nunca toca nas sessões/tabs.
        assert_eq!(target.tabs.len(), 1);
    }

    /// O detalhe de subagente fica embaixo só com o painel aberto e não
    /// ampliado, e a aba ativa dividida sem zoom.
    #[test]
    fn agents_panel_is_below_only_on_a_split_unzoomed_active_tab() {
        let mgr = manager();
        let s = sid();
        let ws_id = mgr.create_workspace("api", None, s).unwrap();
        let below = |mgr: &LayoutManager| agents_panels_below_own_tab(&mgr.state());
        let first_pane =
            |mgr: &LayoutManager| mgr.state().workspaces[0].tabs[0].active_pane.unwrap();

        // Um pane só: o painel fica na lateral.
        mgr.open_workspace_side_view(s, &agents_view(s)).unwrap();
        assert!(below(&mgr).is_empty());

        // Dividiu: desce.
        let pane = first_pane(&mgr);
        let second = mgr.split_pane(pane, SplitKind::H, sid()).unwrap();
        assert_eq!(below(&mgr), HashSet::from([s]));

        // Zoom num pane: volta para a lateral; sem zoom, desce de novo.
        assert!(mgr.toggle_zoom(second).unwrap());
        assert!(below(&mgr).is_empty());
        assert!(!mgr.toggle_zoom(second).unwrap());
        assert_eq!(below(&mgr), HashSet::from([s]));

        // Ampliado ocupa tudo.
        mgr.set_side_view_expanded(ws_id, true).unwrap();
        assert!(below(&mgr).is_empty());
        mgr.set_side_view_expanded(ws_id, false).unwrap();
        assert_eq!(below(&mgr), HashSet::from([s]));

        // Outra aba ativa, de um pane só; de volta à dividida, desce.
        let split_tab = mgr.state().workspaces[0].tabs[0].id;
        mgr.create_tab(sid(), Some(ws_id)).unwrap();
        assert!(below(&mgr).is_empty());
        mgr.activate_tab(split_tab).unwrap();
        assert_eq!(below(&mgr), HashSet::from([s]));

        // Outra aba do workspace, dividida mas sem a sessão: o painel desce
        // lá, só que a gaveta dela não está nessa aba. Nem ao visitar a aba,
        // nem num começo de rodada com o dono nela, a sessão conta.
        let other_tab = mgr.create_tab(sid(), Some(ws_id)).unwrap();
        let other_pane = mgr.state().workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == other_tab)
            .and_then(|t| t.active_pane)
            .unwrap();
        mgr.split_pane(other_pane, SplitKind::V, sid()).unwrap();
        assert_eq!(mgr.state().workspaces[0].active_tab, Some(other_tab));
        assert!(below(&mgr).is_empty());
        mgr.activate_tab(split_tab).unwrap();
        assert_eq!(below(&mgr), HashSet::from([s]));

        // Outro painel no lugar (ou nenhum): não é o de agentes.
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();
        assert!(below(&mgr).is_empty());
        mgr.close_side_view(ws_id).unwrap();
        assert!(below(&mgr).is_empty());
    }

    #[test]
    fn side_view_beside_never_steals_focus_nor_replaces_the_owners_panel() {
        let mgr = manager();
        let s = sid();
        let ws_id = mgr.create_workspace("api", None, s).unwrap();
        let other = ws(&mgr);

        // Workspace de fundo: abre ao lado sem trazê-lo para a frente.
        assert!(mgr.open_side_view_beside(s, &agents_view(s)).unwrap());
        let state = mgr.state();
        assert_eq!(state.active_workspace, Some(other));
        let target = state.workspaces.iter().find(|w| w.id == ws_id).unwrap();
        assert_eq!(target.side_view.as_deref(), Some(agents_view(s).as_str()));
        assert_eq!(mgr.agents_side_view_sessions(), vec![s]);

        // Fecha só se ainda é o mesmo painel.
        assert!(mgr.close_side_view_if(&agents_view(s)).unwrap());
        assert!(!mgr.close_side_view_if(&agents_view(s)).unwrap());

        // Diff do dono aberto: o detalhe não toma o lugar, e não fecha o diff.
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();
        assert!(!mgr.open_side_view_beside(s, &agents_view(s)).unwrap());
        assert!(!mgr.close_side_view_if(&agents_view(s)).unwrap());
        let target = mgr
            .state()
            .workspaces
            .into_iter()
            .find(|w| w.id == ws_id)
            .unwrap();
        assert_eq!(target.side_view.as_deref(), Some(diff_view(s).as_str()));
    }

    #[test]
    fn side_view_ratio_is_clamped() {
        let mgr = manager();
        let s = sid();
        let ws_id = mgr.create_workspace("api", None, s).unwrap();
        mgr.set_side_view_ratio(ws_id, 0.01, true).unwrap();
        assert!((mgr.state().workspaces[0].side_ratio - MIN_RATIO).abs() < f64::EPSILON);
    }

    #[test]
    fn creating_a_tab_closes_the_diff_panel_of_the_previous_focus() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        mgr.create_tab(sid(), None).unwrap();

        let ws = &mgr.state().workspaces[0];
        assert_eq!(ws.side_view, None);
        assert!(!ws.side_expanded);
    }

    #[test]
    fn activating_another_tab_closes_the_diff_panel() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let s_tab = mgr.state().workspaces[0].tabs[0].id;
        let other_tab = mgr.create_tab(sid(), None).unwrap();
        mgr.activate_tab(s_tab).unwrap();
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        mgr.activate_tab(other_tab).unwrap();

        assert_eq!(mgr.state().workspaces[0].side_view, None);
    }

    #[test]
    fn reactivating_the_diff_tab_keeps_the_panel() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let s_tab = mgr.state().workspaces[0].tabs[0].id;
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        mgr.activate_tab(s_tab).unwrap();

        assert_eq!(
            mgr.state().workspaces[0].side_view,
            Some(diff_view(s)),
            "foco continua na sessão do diff — o painel não pode fechar"
        );
    }

    #[test]
    fn replace_session_keeps_the_pane_in_place_inside_the_split() {
        let mgr = manager();
        let left = sid();
        mgr.create_workspace("api", None, left).unwrap();
        let left_pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let shell = sid();
        let shell_pane = mgr.split_pane(left_pane, SplitKind::V, shell).unwrap();
        let split_id = mgr.state().workspaces[0].tabs[0]
            .root
            .as_ref()
            .unwrap()
            .id();
        mgr.set_split_ratio(split_id, 0.3, true).unwrap();
        mgr.focus_pane(left_pane).unwrap();
        let integrated = sid();

        let pane = mgr.replace_session(shell, integrated).unwrap();

        assert_eq!(pane, shell_pane, "o pane é o mesmo, não um novo");
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1, "nenhum workspace novo");
        let tab = &state.workspaces[0].tabs[0];
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        assert_eq!(tab.active_pane, Some(shell_pane));
        match tab.root.as_ref().unwrap() {
            PaneNode::Split {
                id,
                split,
                ratio,
                first,
                second,
            } => {
                assert_eq!(*id, split_id);
                assert_eq!(*split, SplitKind::V);
                assert!((ratio - 0.3).abs() < f64::EPSILON, "o tamanho não muda");
                assert!(matches!(
                    first.as_ref(),
                    PaneNode::Leaf { id, session_id } if *id == left_pane && *session_id == left
                ));
                assert!(matches!(
                    second.as_ref(),
                    PaneNode::Leaf { id, session_id }
                        if *id == shell_pane && *session_id == integrated
                ));
            }
            other => panic!("o split sumiu: {other:?}"),
        }
        assert_eq!(mgr.pane_of_session(shell), None);
        assert_eq!(mgr.active_session(), Some(integrated));
    }

    #[test]
    fn replace_session_refuses_unknown_or_already_bound_sessions() {
        let mgr = manager();
        let a = sid();
        mgr.create_workspace("api", None, a).unwrap();
        let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let b = sid();
        mgr.split_pane(pane, SplitKind::H, b).unwrap();

        assert!(matches!(
            mgr.replace_session(sid(), sid()),
            Err(LayoutError::SessionNotVisible(_))
        ));
        assert!(matches!(
            mgr.replace_session(a, b),
            Err(LayoutError::SessionAlreadyBound(id)) if id == b
        ));
        assert_eq!(
            mgr.pane_of_session(a),
            Some(pane),
            "recusa não mexe no layout"
        );
    }

    #[test]
    fn focus_session_goes_to_its_workspace_and_pane() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let s_pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let s2 = sid();
        let s2_pane = mgr.split_pane(s_pane, SplitKind::V, s2).unwrap();
        mgr.focus_pane(s2_pane).unwrap();
        mgr.create_workspace("web", None, sid()).unwrap();

        assert!(mgr.focus_session(s).unwrap());

        assert_eq!(mgr.active_session(), Some(s));
        assert!(!mgr.focus_session(sid()).unwrap());
        assert_eq!(mgr.active_session(), Some(s));
    }

    #[test]
    fn focusing_a_pane_of_another_session_closes_the_diff_panel() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let s_pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let s2 = sid();
        let s2_pane = mgr.split_pane(s_pane, SplitKind::V, s2).unwrap();
        mgr.focus_pane(s_pane).unwrap();
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        mgr.focus_pane(s2_pane).unwrap();

        assert_eq!(mgr.state().workspaces[0].side_view, None);
    }

    #[test]
    fn opening_the_panel_focuses_the_pane_of_its_session() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let s_pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
        let s2 = sid();
        mgr.split_pane(s_pane, SplitKind::V, s2).unwrap();

        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        let ws = &mgr.state().workspaces[0];
        assert_eq!(ws.tabs[0].active_pane, Some(s_pane));
        assert_eq!(ws.side_view, Some(diff_view(s)));
    }

    #[test]
    fn rename_locks_the_workspace_name_and_it_round_trips() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let ws_id = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            let ws_id = mgr.create_workspace("poc-git", None, s).unwrap();
            assert!(
                !mgr.state().workspaces[0].name_locked,
                "nome de criação é automático — a UI pode seguir o cwd"
            );
            mgr.rename_workspace(ws_id, "meu projeto").unwrap();
            assert!(mgr.state().workspaces[0].name_locked);
            ws_id
        };

        let mgr = LayoutManager::new(store);
        mgr.load(&HashSet::from([s]));
        let ws = &mgr.state().workspaces[0];
        assert_eq!(ws.id, ws_id);
        assert_eq!(ws.name, "meu projeto");
        assert!(ws.name_locked, "flag precisa sobreviver ao restart");
    }

    #[test]
    fn session_disposed_clears_its_side_view() {
        let mgr = manager();
        let s = sid();
        let other = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.create_tab(other, None).unwrap();
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();

        mgr.session_disposed(s).unwrap();
        let state = mgr.state();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(state.workspaces[0].side_view, None);
    }

    #[test]
    fn session_disposed_clears_every_session_panel() {
        for view in [
            git_view,
            docker_view,
            tunnels_view,
            services_view,
            files_view,
            agents_view,
            history_view,
        ] {
            let mgr = manager();
            let s = sid();
            let other = sid();
            mgr.create_workspace("api", None, s).unwrap();
            mgr.create_tab(other, None).unwrap();
            mgr.open_workspace_side_view(s, &view(s)).unwrap();

            mgr.session_disposed(s).unwrap();
            assert_eq!(mgr.state().workspaces[0].side_view, None, "{}", view(s));
        }
    }

    #[test]
    fn session_disposed_keeps_panel_of_other_session() {
        let mgr = manager();
        let s = sid();
        let other = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.create_tab(other, None).unwrap();
        mgr.open_workspace_side_view(other, &git_view(other))
            .unwrap();

        mgr.session_disposed(s).unwrap();
        assert_eq!(mgr.state().workspaces[0].side_view, Some(git_view(other)));
    }

    #[test]
    fn git_and_docker_panels_of_dead_session_do_not_come_back_on_boot() {
        for view in [git_view, docker_view, history_view, services_view] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let dead = sid();
            {
                let mgr = LayoutManager::new(Arc::clone(&store));
                mgr.create_workspace("b", None, dead).unwrap();
                mgr.open_workspace_side_view(dead, &view(dead)).unwrap();
            }
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.load(&HashSet::new());
            for w in &mgr.state().workspaces {
                assert_eq!(w.side_view, None, "{}", view(dead));
            }
        }
    }

    #[test]
    fn opening_another_panel_replaces_the_slot() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.open_workspace_side_view(s, &git_view(s)).unwrap();
        mgr.open_workspace_side_view(s, &docker_view(s)).unwrap();
        assert_eq!(
            mgr.state().workspaces[0].side_view.as_deref(),
            Some(docker_view(s).as_str()),
            "um painel por vez: abrir outro troca o que está no slot"
        );
    }

    #[test]
    fn painel_de_tuneis_de_sessao_morta_nao_volta_no_boot() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let dead = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("b", None, dead).unwrap();
            mgr.open_workspace_side_view(dead, &tunnels_view(dead))
                .unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::new());

        for w in &mgr.state().workspaces {
            assert_eq!(
                w.side_view, None,
                "o filtro tem que enxergar o prefixo tunnels: também — só o diff: \
                 deixaria um painel de túneis pendurado numa sessão que não existe mais"
            );
        }
    }

    #[test]
    fn painel_de_tuneis_salvo_volta_como_tela_de_servicos_na_secao_tuneis() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let alive = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("b", None, alive).unwrap();
            mgr.open_workspace_side_view(alive, &tunnels_view(alive))
                .unwrap();
        }
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([alive]));
        let ws = &mgr.state().workspaces[0];
        assert_eq!(ws.side_view, Some(services_view(alive)));
        assert_eq!(
            ws.screens.services.section,
            screens::ServicesSection::Tunnels
        );
    }

    #[test]
    fn side_view_round_trips_through_store_and_drops_dead_session() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let alive = sid();
        let dead = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            let ws1 = mgr.create_workspace("a", None, alive).unwrap();
            mgr.create_workspace("b", None, dead).unwrap();
            mgr.open_workspace_side_view(alive, &diff_view(alive))
                .unwrap();
            mgr.open_workspace_side_view(dead, &diff_view(dead))
                .unwrap();
            mgr.set_side_view_ratio(ws1, 0.7, true).unwrap();
            mgr.set_side_view_expanded(ws1, true).unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([alive]));
        let state = mgr.state();
        let a = state.workspaces.iter().find(|w| w.name == "a").unwrap();
        assert_eq!(a.side_view.as_deref(), Some(diff_view(alive).as_str()));
        assert!((a.side_ratio - 0.7).abs() < 1e-9);
        assert!(a.side_expanded);
        // Workspace do dead perde tabs (GC) e o side_view do morto some.
        for w in &state.workspaces {
            if w.name == "b" {
                assert_eq!(w.side_view, None);
            }
        }
    }

    #[test]
    fn load_drops_legacy_diff_view_tab() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let mut rows = {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
            workspaces_to_rows(&mgr.state().workspaces)
        };
        rows.tabs.push(TabRow {
            id: Uuid::new_v4().to_string(),
            workspace_id: Some(rows.workspaces[0].id.clone()),
            title: None,
            view: Some(diff_view(s)),
            position: 1,
            active_pane: None,
            created_at: Utc::now().to_rfc3339(),
        });
        store.save_layout(&rows).unwrap();

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([s]));
        let state = mgr.state();
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        assert!(state.workspaces[0].tabs[0].view.is_none());
    }

    #[test]
    fn load_partial_gc_collapses_split_with_dead_leaf() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let alive = sid();
        let dead = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, alive).unwrap();
            let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
            mgr.split_pane(pane, SplitKind::V, dead).unwrap();
        }

        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([alive]));
        let state = mgr.state();
        assert_eq!(state.workspaces[0].tabs.len(), 1);
        match &state.workspaces[0].tabs[0].root {
            Some(PaneNode::Leaf { session_id, .. }) => assert_eq!(*session_id, alive),
            other => panic!("esperava leaf colapsado, veio {other:?}"),
        }
    }
    /// O bug do reopen (#50): o PTY morre com o app, o pane guarda o id da sessão
    /// morta, o filtro de `valid_sessions` o descarta e a tab abre vazia. O remap
    /// religa o pane à sessão que nasceu no mesmo cwd.
    #[test]
    fn load_remapped_rebinds_the_pane_to_the_reopened_session() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let dead = sid();
        let reopened = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("poc", None, dead).unwrap();
        }

        // Sem remap: é o comportamento quebrado que o usuário via.
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([reopened]));
        assert!(
            mgr.state().workspaces[0].tabs.is_empty(),
            "sem remap a tab some — este é o bug"
        );

        let store = Arc::new(Store::open_in_memory().unwrap());
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("poc", None, dead).unwrap();
        }
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load_remapped(
            &HashSet::from([reopened]),
            &std::collections::HashMap::from([(dead, reopened)]),
        );

        let state = mgr.state();
        assert_eq!(state.workspaces[0].tabs.len(), 1, "a tab precisa voltar");
        match &state.workspaces[0].tabs[0].root {
            Some(PaneNode::Leaf { session_id, .. }) => assert_eq!(
                *session_id, reopened,
                "o pane precisa apontar pra sessão nova, não pra morta"
            ),
            other => panic!("esperava leaf com a sessão reaberta, veio {other:?}"),
        }
    }

    #[test]
    fn session_disposed_removes_agents_panel() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.open_workspace_side_view(s, &agents_view(s)).unwrap();

        mgr.session_disposed(s).unwrap();

        assert!(mgr.state().workspaces.is_empty());
    }

    /// Uma linha de pane sintética: `(id, pai, posição, split, ratio, sessão)`.
    type LegacyRow = (
        PaneId,
        Option<PaneId>,
        Option<i64>,
        Option<&'static str>,
        Option<f64>,
        Option<SessionId>,
    );

    /// Grava no store a aba única de `sessions[0]` com os panes trocados por
    /// `panes` e o foco em `active`, e devolve a aba como o load a monta.
    fn load_legacy_tab(sessions: &[SessionId], panes: &[LegacyRow], active: PaneId) -> Tab {
        let store = Arc::new(Store::open_in_memory().unwrap());
        LayoutManager::new(Arc::clone(&store))
            .create_workspace("api", None, sessions[0])
            .unwrap();
        let mut rows = store.load_layout().unwrap();
        let tab_id = rows.tabs[0].id.clone();
        rows.panes = panes
            .iter()
            .map(|&(id, parent, position, split, ratio, session)| PaneRow {
                id: id.to_string(),
                tab_id: tab_id.clone(),
                parent_id: parent.map(|p| p.to_string()),
                split: split.map(str::to_string),
                ratio,
                position,
                session_id: session.map(|s| s.to_string()),
            })
            .collect();
        rows.tabs[0].active_pane = Some(active.to_string());
        store.save_layout(&rows).unwrap();

        let mgr = LayoutManager::new(store);
        mgr.load(&sessions.iter().copied().collect());
        let ws = active_ws(&mgr);
        assert_eq!(ws.tabs.len(), 1, "a aba não pode sumir");
        ws.tabs[0].clone()
    }

    fn leaf(id: PaneId, session_id: SessionId) -> PaneNode {
        PaneNode::Leaf { id, session_id }
    }

    const VIEWER: Option<&str> = Some(RETIRED_AGENT_VIEWER_ROW);

    /// Layout salvo com o pane de viewer aposentado: a linha `agent` some no
    /// load, o split vira o pane do terminal e o foco que estava no viewer cai
    /// nele.
    #[test]
    fn retired_agent_viewer_row_collapses_into_the_terminal_on_load() {
        let s = sid();
        let (split, a, v) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let tab = load_legacy_tab(
            &[s],
            &[
                (split, None, None, Some("v"), Some(0.62), None),
                (a, Some(split), Some(0), None, None, Some(s)),
                (v, Some(split), Some(1), VIEWER, None, Some(s)),
            ],
            v,
        );
        assert_eq!(tab.root, Some(leaf(a, s)));
        assert_eq!(tab.active_pane, Some(a));
    }

    #[test]
    fn retired_agent_viewer_as_first_child_collapses_into_its_sibling() {
        let s = sid();
        let (split, a, v) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let tab = load_legacy_tab(
            &[s],
            &[
                (split, None, None, Some("v"), Some(0.5), None),
                (v, Some(split), Some(0), VIEWER, None, Some(s)),
                (a, Some(split), Some(1), None, None, Some(s)),
            ],
            v,
        );
        assert_eq!(tab.root, Some(leaf(a, s)));
        assert_eq!(tab.active_pane, Some(a));
    }

    /// `Split(H, A, Split(V, VA, VB))`: o split de dois viewers fica vazio e
    /// sobe, e o pai vira o terminal A em vez de derrubar a aba.
    #[test]
    fn split_of_two_retired_viewers_collapses_into_the_terminal_above() {
        let s = sid();
        let (root, inner) = (Uuid::new_v4(), Uuid::new_v4());
        let (a, va, vb) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let tab = load_legacy_tab(
            &[s],
            &[
                (root, None, None, Some("h"), Some(0.5), None),
                (a, Some(root), Some(0), None, None, Some(s)),
                (inner, Some(root), Some(1), Some("v"), Some(0.5), None),
                (va, Some(inner), Some(0), VIEWER, None, Some(s)),
                (vb, Some(inner), Some(1), VIEWER, None, Some(s)),
            ],
            vb,
        );
        assert_eq!(tab.root, Some(leaf(a, s)));
        assert_eq!(tab.active_pane, Some(a));
    }

    /// Viewer no fundo da árvore: só o split dele colapsa, e os ancestrais
    /// mantêm tipo e ratio.
    #[test]
    fn deep_retired_viewer_keeps_the_ancestors_ratios() {
        let (sa, sb, sc) = (sid(), sid(), sid());
        let (root, mid, low) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (a, b, c, v) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let tab = load_legacy_tab(
            &[sa, sb, sc],
            &[
                (root, None, None, Some("h"), Some(0.3), None),
                (a, Some(root), Some(0), None, None, Some(sa)),
                (mid, Some(root), Some(1), Some("v"), Some(0.7), None),
                (b, Some(mid), Some(0), None, None, Some(sb)),
                (low, Some(mid), Some(1), Some("v"), Some(0.5), None),
                (c, Some(low), Some(0), None, None, Some(sc)),
                (v, Some(low), Some(1), VIEWER, None, Some(sc)),
            ],
            v,
        );
        assert_eq!(
            tab.root,
            Some(PaneNode::Split {
                id: root,
                split: SplitKind::H,
                ratio: 0.3,
                first: Box::new(leaf(a, sa)),
                second: Box::new(PaneNode::Split {
                    id: mid,
                    split: SplitKind::V,
                    ratio: 0.7,
                    first: Box::new(leaf(b, sb)),
                    second: Box::new(leaf(c, sc)),
                }),
            })
        );
        assert_eq!(tab.active_pane, Some(c));
    }

    fn active_ws(mgr: &LayoutManager) -> Workspace {
        let state = mgr.state();
        state
            .workspaces
            .iter()
            .find(|w| Some(w.id) == state.active_workspace)
            .unwrap()
            .clone()
    }

    #[test]
    fn content_tab_opens_next_to_current_and_is_singleton() {
        let mgr = manager();
        let s = sid();
        let ws_id = mgr.create_workspace("api", None, s).unwrap();
        mgr.create_tab(sid(), None).unwrap();
        let first = active_ws(&mgr).tabs[0].id;
        mgr.activate_tab(first).unwrap();
        let view = editor_view(s, "src/server.js");
        let a = mgr.open_content_tab(None, &view).unwrap();
        let ws = active_ws(&mgr);
        assert_eq!(ws.id, ws_id);
        assert_eq!(ws.tabs[1].id, a, "abre ao lado da aba de onde veio");
        assert_eq!(ws.active_tab, Some(a));
        let again = mgr.open_content_tab(None, &view).unwrap();
        assert_eq!(again, a);
        assert_eq!(active_ws(&mgr).tabs.len(), 3);
    }

    #[test]
    fn closing_active_tab_goes_to_previously_used_one() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let term = active_ws(&mgr).tabs[0].id;
        let logs = mgr
            .open_content_tab(None, &format!("{VIEW_CONTAINER_LOGS_PREFIX}abc"))
            .unwrap();
        let file = mgr.open_content_tab(None, &editor_view(s, "a.rs")).unwrap();
        // Usou: term → logs → file → term → file. Fecha file: volta para term,
        // não para a vizinha (logs).
        mgr.activate_tab(term).unwrap();
        mgr.activate_tab(file).unwrap();
        mgr.close_tab(file).unwrap();
        assert_eq!(active_ws(&mgr).active_tab, Some(term));
        let _ = logs;
    }

    #[test]
    fn back_tab_walks_history_like_a_browser() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let term = active_ws(&mgr).tabs[0].id;
        let logs = mgr
            .open_content_tab(None, &format!("{VIEW_CONTAINER_LOGS_PREFIX}abc"))
            .unwrap();
        let file = mgr.open_content_tab(None, &editor_view(s, "a.rs")).unwrap();
        assert_eq!(active_ws(&mgr).active_tab, Some(file));
        assert!(mgr.back_tab().unwrap());
        assert_eq!(active_ws(&mgr).active_tab, Some(logs));
        assert!(mgr.back_tab().unwrap());
        assert_eq!(active_ws(&mgr).active_tab, Some(term));
        assert!(!mgr.back_tab().unwrap(), "sem histórico, não anda");
    }

    #[test]
    fn editor_tab_keeps_its_session_diff_panel_and_dies_with_session() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        mgr.open_workspace_side_view(s, &diff_view(s)).unwrap();
        let file = mgr.open_content_tab(None, &editor_view(s, "a.rs")).unwrap();
        let ws = active_ws(&mgr);
        assert_eq!(ws.side_view, Some(diff_view(s)), "editor é da mesma sessão");
        assert_eq!(ws.active_tab, Some(file));
        assert_eq!(mgr.active_session(), Some(s));
        assert!(mgr.has_editor_tabs(s));
        // Abrir o painel de arquivos com o editor em foco não troca de aba.
        mgr.open_workspace_side_view(s, &files_view(s)).unwrap();
        assert_eq!(active_ws(&mgr).active_tab, Some(file));

        let other = sid();
        mgr.create_tab(other, None).unwrap();
        mgr.session_disposed(s).unwrap();
        assert!(!mgr.has_editor_tabs(s));
        let ws = active_ws(&mgr);
        assert_eq!(ws.tabs.len(), 1);
    }

    #[test]
    fn editor_view_round_trips_and_parses_session() {
        let s = sid();
        let v = editor_view(s, "dir/with:colon.rs");
        assert_eq!(editor_view_session(&v), Some(s));
        assert_eq!(editor_view_session("container-logs:abc"), None);
        assert_eq!(editor_view_session("editor:not-a-uuid:x"), None);
        let c = compose_file_view(s, "poc", 0, "compose.yml");
        assert_eq!(c, format!("compose-file:{s}:poc:0:compose.yml"));
        assert_eq!(screen_file_session(&c), Some(s));
        assert_eq!(editor_view_session(&c), None);
        assert_eq!(screen_file_session(&v), Some(s));
    }

    #[test]
    fn editor_tab_of_dead_session_is_dropped_on_load_and_remapped_when_reopened() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let other = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
            mgr.create_tab(other, None).unwrap();
            mgr.open_content_tab(None, &editor_view(s, "a.rs")).unwrap();
        }
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load(&HashSet::from([other]));
        assert!(mgr.state().workspaces[0]
            .tabs
            .iter()
            .all(|t| t.view.is_none()));

        let store = Arc::new(Store::open_in_memory().unwrap());
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
            mgr.open_content_tab(None, &editor_view(s, "a.rs")).unwrap();
        }
        let reborn = sid();
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load_remapped(
            &HashSet::from([reborn]),
            &std::collections::HashMap::from([(s, reborn)]),
        );
        // Volta remapeado, agora dentro da tela de Arquivos.
        let views: Vec<_> = mgr.state().workspaces[0]
            .screens
            .files
            .tabs
            .iter()
            .map(|t| t.view.clone())
            .collect();
        assert_eq!(views, vec![editor_view(reborn, "a.rs")]);
    }

    #[test]
    fn file_screen_survives_reload_remapped_and_drops_dead_sessions() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let other = sid();
        {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.create_workspace("api", None, s).unwrap();
            mgr.create_tab(other, None).unwrap();
            mgr.open_file_screen(s, &editor_view(s, "a.rs"), true)
                .unwrap();
            mgr.open_file_screen(other, &editor_view(other, "b.rs"), false)
                .unwrap();
        }
        let files_of = |mgr: &LayoutManager| {
            let state = mgr.state();
            let f = state.workspaces[0].screens.files.clone();
            (
                f.tabs
                    .iter()
                    .map(|t| (t.view.clone(), t.preview))
                    .collect::<Vec<_>>(),
                f.active,
            )
        };

        // Mesma sessão viva: volta igual, e de novo no reinício seguinte.
        for _ in 0..2 {
            let mgr = LayoutManager::new(Arc::clone(&store));
            mgr.load(&HashSet::from([s, other]));
            let (tabs, active) = files_of(&mgr);
            assert_eq!(
                tabs,
                vec![
                    (editor_view(s, "a.rs"), true),
                    (editor_view(other, "b.rs"), false)
                ]
            );
            assert_eq!(active, Some(editor_view(other, "b.rs")));
        }

        // Sessão reaberta com outro id: volta remapeada; a morta some.
        let reborn = sid();
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.load_remapped(
            &HashSet::from([reborn]),
            &std::collections::HashMap::from([(s, reborn)]),
        );
        let (tabs, active) = files_of(&mgr);
        assert_eq!(tabs, vec![(editor_view(reborn, "a.rs"), true)]);
        assert_eq!(active, Some(editor_view(reborn, "a.rs")));
        assert_eq!(
            mgr.state().workspaces[0].screens.files.recent,
            vec![editor_view(reborn, "a.rs")]
        );
    }

    #[test]
    fn session_diff_tab_belongs_to_its_session() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let tab = mgr.open_content_tab(None, &session_diff_view(s)).unwrap();
        assert_eq!(content_view_session(&session_diff_view(s)), Some(s));
        assert_eq!(mgr.active_session(), Some(s));
        assert_eq!(active_ws(&mgr).active_tab, Some(tab));
        mgr.create_tab(sid(), None).unwrap();
        mgr.session_disposed(s).unwrap();
        assert!(active_ws(&mgr)
            .tabs
            .iter()
            .all(|t| t.view.as_deref() != Some(session_diff_view(s).as_str())));
    }

    #[test]
    fn git_log_tab_belongs_to_its_session_and_is_singleton() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let tab = mgr.open_content_tab(None, &git_log_view(s)).unwrap();
        assert_eq!(mgr.open_content_tab(None, &git_log_view(s)).unwrap(), tab);
        assert_eq!(content_view_session(&git_log_view(s)), Some(s));
        assert_eq!(mgr.active_session(), Some(s));
        mgr.create_tab(sid(), None).unwrap();
        mgr.session_disposed(s).unwrap();
        assert!(active_ws(&mgr)
            .tabs
            .iter()
            .all(|t| t.view.as_deref() != Some(git_log_view(s).as_str())));
    }

    #[test]
    fn pr_tabs_belong_to_their_session_and_are_singletons() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let list = mgr.open_content_tab(None, &pr_list_view(s)).unwrap();
        assert_eq!(mgr.open_content_tab(None, &pr_list_view(s)).unwrap(), list);
        let pr = mgr.open_content_tab(None, &pr_view(s, 42)).unwrap();
        assert_eq!(mgr.open_content_tab(None, &pr_view(s, 42)).unwrap(), pr);
        assert_ne!(mgr.open_content_tab(None, &pr_view(s, 7)).unwrap(), pr);
        assert_ne!(list, pr);
        assert_eq!(pr_view(s, 42), format!("pr:{s}:42"));
        assert_eq!(content_view_session(&pr_list_view(s)), Some(s));
        assert_eq!(content_view_session(&pr_view(s, 42)), Some(s));
        assert_eq!(content_view_session("pr:nao-e-uuid:1"), None);
        mgr.create_tab(sid(), None).unwrap();
        mgr.session_disposed(s).unwrap();
        assert!(active_ws(&mgr).tabs.iter().all(|t| t
            .view
            .as_deref()
            .and_then(content_view_session)
            != Some(s)));
    }

    #[test]
    fn closing_workspace_or_tab_stops_the_log_follower() {
        use crate::docker::logs::{LogsManager, PathMapping};
        use std::process::{Command, Stdio};
        let spawn = |_: Option<String>| {
            Command::new("/bin/sh")
                .args(["-c", "sleep 30"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())
        };
        let mgr = manager();
        let logs = LogsManager::new();
        let s = sid();
        let ws = mgr.create_workspace("api", None, s).unwrap();
        let logs_view = format!("{VIEW_CONTAINER_LOGS_PREFIX}abc");
        let tab = mgr.open_content_tab(None, &logs_view).unwrap();
        logs.start("abc", PathMapping::default(), Arc::new(|_| {}), spawn)
            .unwrap();
        logs.retain(&open_log_containers(&mgr.state()));
        assert!(logs.is_following("abc"), "aba aberta mantém o seguidor");

        // A sessão dona do workspace morre: a aba de logs continua lá.
        mgr.session_disposed(s).unwrap();
        logs.retain(&open_log_containers(&mgr.state()));
        assert!(logs.is_following("abc"));

        mgr.close_workspace(ws).unwrap();
        logs.retain(&open_log_containers(&mgr.state()));
        assert!(
            !logs.is_following("abc"),
            "fechar o workspace mata o seguidor"
        );

        // Fechar só a aba também.
        let s2 = sid();
        mgr.create_workspace("web", None, s2).unwrap();
        let tab2 = mgr.open_content_tab(None, &logs_view).unwrap();
        logs.start("abc", PathMapping::default(), Arc::new(|_| {}), spawn)
            .unwrap();
        mgr.close_tab(tab2).unwrap();
        logs.retain(&open_log_containers(&mgr.state()));
        assert!(!logs.is_following("abc"));
        let _ = tab;
    }

    #[test]
    fn open_file_screen_opens_files_view_without_creating_tabs() {
        let mgr = manager();
        let s = sid();
        let ws = mgr.create_workspace("api", None, s).unwrap();
        let view = editor_view(s, "src/main.rs");
        mgr.open_file_screen(s, &view, true).unwrap();
        let state = mgr.state();
        let w = &state.workspaces[0];
        assert_eq!(w.id, ws);
        assert_eq!(
            w.tabs.len(),
            1,
            "abrir arquivo não cria aba ao lado do terminal"
        );
        assert_eq!(w.side_view.as_deref(), Some(files_view(s).as_str()));
        assert_eq!(w.screens.files.active.as_deref(), Some(view.as_str()));
        assert!(w.screens.files.tabs[0].preview);
        assert!(mgr.has_editor_tabs(s));
    }

    #[test]
    fn disposed_session_drops_its_screen_files() {
        let mgr = manager();
        let s = sid();
        mgr.create_workspace("api", None, s).unwrap();
        let other = sid();
        mgr.create_tab(other, None).unwrap();
        mgr.open_file_screen(s, &editor_view(s, "a.rs"), false)
            .unwrap();
        mgr.open_file_screen(other, &editor_view(other, "b.rs"), false)
            .unwrap();
        mgr.session_disposed(s).unwrap();
        let w = &mgr.state().workspaces[0];
        assert_eq!(w.screens.files.tabs.len(), 1);
        assert!(!mgr.has_editor_tabs(s));
        assert!(mgr.has_editor_tabs(other));
    }

    #[test]
    fn legacy_editor_tabs_load_into_files_screen() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = sid();
        let mgr = LayoutManager::new(Arc::clone(&store));
        mgr.create_workspace("api", None, s).unwrap();
        let view = editor_view(s, "src/lib.rs");
        mgr.open_content_tab(None, &view).unwrap();
        assert_eq!(mgr.state().workspaces[0].tabs.len(), 2);

        let reloaded = LayoutManager::new(store);
        reloaded.load(&HashSet::from([s]));
        let w = &reloaded.state().workspaces[0];
        assert_eq!(w.tabs.len(), 1, "a aba de editor sai da barra de cima");
        assert!(w.tabs[0].view.is_none());
        assert_eq!(w.screens.files.tabs.len(), 1);
        assert_eq!(w.screens.files.tabs[0].view, view);
        assert!(!w.screens.files.tabs[0].preview);
    }

    #[test]
    fn docker_screen_holds_log_follower_only_while_open_on_logs() {
        let mgr = manager();
        let s = sid();
        let ws = mgr.create_workspace("api", None, s).unwrap();
        mgr.with_screens(ws, |sc| sc.docker.container = Some("abc".into()))
            .unwrap();
        assert!(
            open_log_containers(&mgr.state()).is_empty(),
            "tela fechada não segura seguidor"
        );
        mgr.open_workspace_side_view(s, &docker_view(s)).unwrap();
        assert!(open_log_containers(&mgr.state()).contains("abc"));
        mgr.with_screens(ws, |sc| sc.docker.pane = screens::ContainerPane::Details)
            .unwrap();
        assert!(open_log_containers(&mgr.state()).is_empty());
    }
}
