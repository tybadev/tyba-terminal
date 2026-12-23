//! O modelo do registro: sessão → aba → pane, e as operações puras sobre ele.
//!
//! Porte do `LayoutState`/`Workspace`/`Tab` do app (`src/layout/mod.rs`),
//! com o nome que a tela e a CLI usam: o que o código do app chama de
//! *workspace* aqui é **sessão**; o que ele chama de *sessão* (o processo no
//! PTY) aqui é **PTY**. As operações têm o comportamento das do app; o que é
//! só do app (painel de diff órfão, zoom, telas cheias, abas aposentadas)
//! continua lá, em volta delas.
//!
//! `view` e `side_view` são opacos para o registro: o app escreve e lê, o
//! registro só guarda.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::tree::{PaneNode, SplitKind, MAX_PANE_DEPTH, MAX_RATIO, MIN_RATIO};
use crate::{history, PaneId, PtyId, RegistryError, SessionId, TabId};

pub const DEFAULT_SIDE_RATIO: f64 = 0.5;

/// O lado de `anchor` para onde [`Layout::move_pane`] leva o pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    /// Esquerda/direita é lado a lado (`V`), cima/baixo é empilhado (`H`).
    fn split(self) -> SplitKind {
        match self {
            Side::Left | Side::Right => SplitKind::V,
            Side::Up | Side::Down => SplitKind::H,
        }
    }

    /// O pane que chega fica no `first` do split novo?
    fn comes_first(self) -> bool {
        matches!(self, Side::Left | Side::Up)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    #[default]
    User,
    Docker,
}

/// `Debug` à mão, mais abaixo: sem o texto (título, tela).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub title: Option<String>,
    /// Aba de tela (não de terminal), opaca para o registro.
    pub view: Option<String>,
    pub active_pane: Option<PaneId>,
    pub root: Option<PaneNode>,
    /// O pane maximizado (`tyba zoom`). Quem decide se ainda vale é o app.
    pub zoomed: Option<PaneId>,
    pub created_at: DateTime<Utc>,
}

impl Tab {
    pub fn from_pty(pty: PtyId) -> Self {
        let leaf = PaneNode::leaf(pty);
        Tab {
            id: Uuid::new_v4(),
            title: None,
            view: None,
            active_pane: Some(leaf.id()),
            root: Some(leaf),
            zoomed: None,
            created_at: Utc::now(),
        }
    }

    pub fn from_view(view: &str) -> Self {
        Tab {
            id: Uuid::new_v4(),
            title: None,
            view: Some(view.to_string()),
            active_pane: None,
            root: None,
            zoomed: None,
            created_at: Utc::now(),
        }
    }

    pub fn ptys(&self) -> Vec<PtyId> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.leaf_ptys(&mut out);
        }
        out
    }
}

/// `Debug` à mão, mais abaixo: sem o texto (rótulo, pasta, cor, grupo,
/// painel).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    /// O rótulo que a lateral e `tyba session ls` mostram.
    pub label: String,
    /// true = o dono nomeou de propósito; false = rótulo automático.
    pub label_locked: bool,
    /// A pasta da sessão.
    pub repo_root: Option<String>,
    pub color: Option<String>,
    pub group: Option<String>,
    #[serde(default)]
    pub kind: SessionKind,
    pub launch_config_id: Option<Uuid>,
    pub active_tab: Option<TabId>,
    pub tabs: Vec<Tab>,
    /// Painel ao lado da coluna de abas, opaco para o registro.
    pub side_view: Option<String>,
    pub side_ratio: f64,
    pub side_expanded: bool,
    /// Abas usadas antes da ativa: o "voltar" e o destino de fechar a ativa.
    /// Memória de uso, não vai para o disco.
    #[serde(skip)]
    pub history: Vec<TabId>,
    pub created_at: DateTime<Utc>,
}

/// Identidade com que a sessão já nasce, em vez de mutações em sequência.
#[derive(Clone, Default)]
pub struct Tag {
    pub lock_label: bool,
    pub color: Option<String>,
    pub group: Option<String>,
}

impl Session {
    pub fn new(label: &str, repo_root: Option<String>, tab: Tab, tag: Tag) -> Self {
        Session {
            id: Uuid::new_v4(),
            label: label.trim().to_string(),
            label_locked: tag.lock_label,
            repo_root,
            color: tag.color,
            group: tag.group,
            kind: SessionKind::User,
            launch_config_id: None,
            active_tab: Some(tab.id),
            tabs: vec![tab],
            side_view: None,
            side_ratio: DEFAULT_SIDE_RATIO,
            side_expanded: false,
            history: Vec::new(),
            created_at: Utc::now(),
        }
    }

    /// Troca a aba ativa registrando a anterior no histórico.
    pub fn set_active_tab(&mut self, tab: TabId) {
        history::record(&mut self.history, self.active_tab, tab);
        self.active_tab = Some(tab);
    }

    /// Remove a aba `t_idx` e, se era a ativa, passa o foco para a usada
    /// antes dela (ou a vizinha). Devolve a aba removida.
    pub fn remove_tab_at(&mut self, t_idx: usize) -> Tab {
        let removed = self.tabs.remove(t_idx);
        let remaining: Vec<TabId> = self.tabs.iter().map(|t| t.id).collect();
        if self.active_tab == Some(removed.id) {
            self.active_tab =
                history::successor_after_close(&mut self.history, removed.id, &remaining, t_idx);
        } else {
            self.history.retain(|t| *t != removed.id);
        }
        removed
    }

    pub fn ptys(&self) -> Vec<PtyId> {
        self.tabs.iter().flat_map(Tab::ptys).collect()
    }
}

/// O lugar de onde fechar tirou um pane ou uma aba: o que o "Desfazer"
/// precisa para recolocar ([`Layout::put_back`]). Só em memória, nunca vai
/// ao disco. `Debug` à mão, mais abaixo: sem o rótulo.
#[derive(Clone, PartialEq)]
pub struct Hole {
    /// A sessão (da lateral) de onde saiu.
    pub session: SessionId,
    /// Rótulo e pasta dela, para o caso raro de não sobrar sessão nenhuma.
    pub label: String,
    pub repo_root: Option<String>,
    pub spot: Spot,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Spot {
    /// O pane saiu de uma aba que ficou: a árvore de antes e a que o
    /// fechamento deixou. Volta no lugar só se a aba ainda tem `after`.
    Pane {
        tab: TabId,
        pane: PaneId,
        before: PaneNode,
        after: PaneNode,
    },
    /// A aba inteira saiu (fechar a aba, ou o último pane dela) da posição
    /// `index` da sessão.
    Tab { index: usize, tab: Tab },
}

impl Hole {
    /// Os PTYs que saíram com o buraco.
    pub fn ptys(&self) -> Vec<PtyId> {
        match &self.spot {
            Spot::Pane { pane, before, .. } => before.leaf_pty(*pane).into_iter().collect(),
            Spot::Tab { tab, .. } => tab.ptys(),
        }
    }
}

impl std::fmt::Debug for Hole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hole")
            .field("session", &self.session)
            .field("label", &hidden(Some(&self.label)))
            .field("spot", &self.spot)
            .finish_non_exhaustive()
    }
}

/// O texto livre no `Debug`: só se havia algo, nunca o quê. Rótulo, título
/// e pasta podem trazer segredo (vêm do terminal, OSC 0/2) e o `Debug` cai
/// em log e em mensagem de pânico (princípio 10).
struct Hidden(bool);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0 { "\"..\"" } else { "None" })
    }
}

fn hidden(text: Option<&str>) -> Hidden {
    Hidden(text.is_some())
}

impl std::fmt::Debug for Tab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tab")
            .field("id", &self.id)
            .field("title", &hidden(self.title.as_deref()))
            .field("view", &hidden(self.view.as_deref()))
            .field("active_pane", &self.active_pane)
            .field("root", &self.root)
            .field("zoomed", &self.zoomed)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tag")
            .field("lock_label", &self.lock_label)
            .field("color", &hidden(self.color.as_deref()))
            .field("group", &hidden(self.group.as_deref()))
            .finish()
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("label", &hidden(Some(&self.label)))
            .field("repo_root", &hidden(self.repo_root.as_deref()))
            .field("kind", &self.kind)
            .field("active_tab", &self.active_tab)
            .field("tabs", &self.tabs)
            .field("side_view", &hidden(self.side_view.as_deref()))
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub sessions: Vec<Session>,
    pub active_session: Option<SessionId>,
}

/// Onde mora um pane ou PTY: (sessão, aba, pane).
pub type Place = (SessionId, TabId, PaneId);

impl Layout {
    // ---- leitura ----

    pub fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// O id curto de cada sessão, na ordem da lateral.
    pub fn session_short_ids(&self) -> Vec<String> {
        let ids: Vec<String> = self.sessions.iter().map(|s| s.id.to_string()).collect();
        crate::short_id::short_ids(&ids.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// A árvore de panes mais funda entre todas as abas (0 sem nenhuma).
    pub fn max_pane_depth(&self) -> usize {
        self.sessions
            .iter()
            .flat_map(|s| s.tabs.iter())
            .filter_map(|t| t.root.as_ref().map(PaneNode::depth))
            .max()
            .unwrap_or(0)
    }

    pub fn locate_pty(&self, pty: PtyId) -> Option<Place> {
        self.sessions.iter().find_map(|s| {
            s.tabs.iter().find_map(|t| {
                t.root
                    .as_ref()
                    .and_then(|r| r.find_leaf_by_pty(pty))
                    .map(|pane| (s.id, t.id, pane))
            })
        })
    }

    /// O pane com o foco: sessão ativa → aba ativa (de terminal) → pane ativo.
    pub fn focused_pane(&self) -> Option<PaneId> {
        let session = self.session(self.active_session?)?;
        let tab = session
            .tabs
            .iter()
            .find(|t| Some(t.id) == session.active_tab)?;
        tab.root.as_ref()?;
        tab.active_pane
    }

    /// (índice da sessão, índice da aba) da folha `pane`.
    fn locate_leaf(&self, pane: PaneId) -> Option<(usize, usize)> {
        self.sessions.iter().enumerate().find_map(|(si, s)| {
            s.tabs
                .iter()
                .position(|t| t.root.as_ref().is_some_and(|r| r.is_leaf(pane)))
                .map(|ti| (si, ti))
        })
    }

    fn session_index(&self, id: SessionId) -> Result<usize, RegistryError> {
        self.sessions
            .iter()
            .position(|s| s.id == id)
            .ok_or(RegistryError::SessionNotFound(id))
    }

    fn tab_index(&self, tab: TabId) -> Result<(usize, usize), RegistryError> {
        self.sessions
            .iter()
            .enumerate()
            .find_map(|(si, s)| s.tabs.iter().position(|t| t.id == tab).map(|ti| (si, ti)))
            .ok_or(RegistryError::TabNotFound(tab))
    }

    fn ensure_unbound(&self, pty: PtyId) -> Result<(), RegistryError> {
        match self.locate_pty(pty) {
            Some(_) => Err(RegistryError::PtyAlreadyBound(pty)),
            None => Ok(()),
        }
    }

    // ---- sessões ----

    /// Sessão nova com uma aba e um pane no PTY `pty`; vira a ativa.
    pub fn create_session(
        &mut self,
        label: &str,
        repo_root: Option<String>,
        pty: PtyId,
        tag: Tag,
    ) -> Result<SessionId, RegistryError> {
        self.ensure_unbound(pty)?;
        let session = Session::new(label, repo_root, Tab::from_pty(pty), tag);
        let id = session.id;
        self.sessions.push(session);
        self.active_session = Some(id);
        Ok(id)
    }

    /// Fecha a sessão; a vizinha assume se era a ativa. Devolve os PTYs que
    /// estavam nela (quem fecha os processos é quem chamou).
    pub fn close_session(&mut self, id: SessionId) -> Result<Vec<PtyId>, RegistryError> {
        let idx = self.session_index(id)?;
        let removed = self.sessions.remove(idx);
        if self.active_session == Some(id) {
            self.active_session = self.neighbor_of(idx);
        }
        Ok(removed.ptys())
    }

    fn neighbor_of(&self, idx: usize) -> Option<SessionId> {
        self.sessions
            .get(idx.min(self.sessions.len().saturating_sub(1)))
            .map(|s| s.id)
    }

    /// Rótulo vazio não muda nada; os outros travam o rótulo.
    pub fn rename_session(&mut self, id: SessionId, label: &str) -> Result<(), RegistryError> {
        let idx = self.session_index(id)?;
        let trimmed = label.trim();
        if !trimmed.is_empty() {
            self.sessions[idx].label = trimmed.to_string();
            self.sessions[idx].label_locked = true;
        }
        Ok(())
    }

    pub fn set_session_color(
        &mut self,
        id: SessionId,
        color: Option<String>,
    ) -> Result<(), RegistryError> {
        let idx = self.session_index(id)?;
        self.sessions[idx].color = color.filter(|c| !c.trim().is_empty());
        Ok(())
    }

    pub fn set_session_group(
        &mut self,
        id: SessionId,
        group: Option<String>,
    ) -> Result<(), RegistryError> {
        let idx = self.session_index(id)?;
        self.sessions[idx].group = group
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty());
        Ok(())
    }

    /// Leva a sessão para antes (ou, com `after`, para depois) de `anchor`:
    /// a ordem da lista lateral. Âncora por id, não índice, para valer mesmo
    /// se a lista mudou entre o arrasto e a chegada aqui. Só dentro do mesmo
    /// grupo manual; `anchor == id` não muda nada.
    pub fn move_session(
        &mut self,
        id: SessionId,
        anchor: SessionId,
        after: bool,
    ) -> Result<(), RegistryError> {
        let from = self.session_index(id)?;
        let to = self.session_index(anchor)?;
        if from == to {
            return Ok(());
        }
        if self.sessions[from].group != self.sessions[to].group {
            return Err(RegistryError::OtherGroup(anchor));
        }
        let moved = self.sessions.remove(from);
        let at = self.session_index(anchor)? + usize::from(after);
        self.sessions.insert(at, moved);
        Ok(())
    }

    pub fn activate_session(&mut self, id: SessionId) -> Result<(), RegistryError> {
        self.session_index(id)?;
        self.active_session = Some(id);
        Ok(())
    }

    /// Sessão sem aba some (a última aba fechou).
    fn remove_session_if_empty(&mut self, idx: usize) {
        if !self.sessions[idx].tabs.is_empty() {
            return;
        }
        let id = self.sessions.remove(idx).id;
        if self.active_session == Some(id) {
            self.active_session = self.neighbor_of(idx);
        }
    }

    // ---- abas ----

    /// Aba nova com um pane no PTY `pty`, na sessão dada ou na ativa; ela e a
    /// sessão viram as ativas.
    pub fn create_tab(
        &mut self,
        pty: PtyId,
        session: Option<SessionId>,
    ) -> Result<TabId, RegistryError> {
        self.ensure_unbound(pty)?;
        let target = session
            .or(self.active_session)
            .ok_or(RegistryError::NoActiveSession)?;
        let idx = self.session_index(target)?;
        let tab = Tab::from_pty(pty);
        let tab_id = tab.id;
        self.sessions[idx].tabs.push(tab);
        self.sessions[idx].set_active_tab(tab_id);
        self.active_session = Some(target);
        Ok(tab_id)
    }

    /// Fecha a aba; a última aba leva a sessão junto. Devolve os PTYs dela.
    pub fn close_tab(&mut self, tab: TabId) -> Result<Vec<PtyId>, RegistryError> {
        let (si, ti) = self.tab_index(tab)?;
        let removed = self.sessions[si].remove_tab_at(ti);
        self.remove_session_if_empty(si);
        Ok(removed.ptys())
    }

    pub fn activate_tab(&mut self, tab: TabId) -> Result<(), RegistryError> {
        let (si, _) = self.tab_index(tab)?;
        self.sessions[si].set_active_tab(tab);
        self.active_session = Some(self.sessions[si].id);
        Ok(())
    }

    /// Leva a aba para a posição `to` da mesma sessão (presa ao fim).
    pub fn move_tab(&mut self, tab: TabId, to: usize) -> Result<(), RegistryError> {
        let (si, ti) = self.tab_index(tab)?;
        let tabs = &mut self.sessions[si].tabs;
        let moved = tabs.remove(ti);
        let to = to.min(tabs.len());
        tabs.insert(to, moved);
        Ok(())
    }

    /// Volta para a aba usada antes da atual na sessão ativa (o "voltar" do
    /// navegador). `false` quando não há para onde voltar.
    pub fn back_tab(&mut self) -> Result<bool, RegistryError> {
        let id = self.active_session.ok_or(RegistryError::NoActiveSession)?;
        let idx = self.session_index(id)?;
        let session = &mut self.sessions[idx];
        let alive: Vec<TabId> = session.tabs.iter().map(|t| t.id).collect();
        let Some(target) = history::pop_back(&mut session.history, session.active_tab, |t| {
            alive.contains(&t)
        }) else {
            return Ok(false);
        };
        // Sem registrar a atual: voltar duas vezes anda duas abas para trás,
        // como no navegador, em vez de alternar entre as duas últimas.
        session.active_tab = Some(target);
        Ok(true)
    }

    // ---- abas de tela ----

    /// A página `view` (Configurações, Conexões…): uma só no layout inteiro,
    /// numa sessão própria de rótulo `label` (travado), nunca como aba de uma
    /// sessão de terminal. Se já existe, ela e a sessão dela viram as ativas.
    pub fn open_view_session(&mut self, label: &str, view: &str) -> SessionId {
        let existing = self.sessions.iter_mut().find_map(|s| {
            let tab = s.tabs.iter().find(|t| t.view.as_deref() == Some(view))?.id;
            Some((s, tab))
        });
        if let Some((session, tab)) = existing {
            // Como no app: abrir a página não passa pelo histórico de abas.
            session.active_tab = Some(tab);
            let id = session.id;
            self.active_session = Some(id);
            return id;
        }
        let tag = Tag {
            lock_label: true,
            ..Tag::default()
        };
        let session = Session::new(label, None, Tab::from_view(view), tag);
        let id = session.id;
        self.sessions.push(session);
        self.active_session = Some(id);
        id
    }

    /// Abre (ou foca, se a sessão já tem) a aba de tela `view` na sessão dada
    /// ou na ativa: ao lado da aba ativa, como um link aberto no navegador.
    pub fn open_content_tab(
        &mut self,
        session: Option<SessionId>,
        view: &str,
    ) -> Result<TabId, RegistryError> {
        let target = session
            .or(self.active_session)
            .ok_or(RegistryError::NoActiveSession)?;
        let idx = self.session_index(target)?;
        let session = &mut self.sessions[idx];
        let existing = session
            .tabs
            .iter()
            .find(|t| t.view.as_deref() == Some(view))
            .map(|t| t.id);
        let tab_id = match existing {
            Some(id) => id,
            None => {
                let tab = Tab::from_view(view);
                let id = tab.id;
                let at = session
                    .active_tab
                    .and_then(|a| session.tabs.iter().position(|t| t.id == a))
                    .map(|p| p + 1)
                    .unwrap_or(session.tabs.len());
                session.tabs.insert(at, tab);
                id
            }
        };
        session.set_active_tab(tab_id);
        self.active_session = Some(target);
        Ok(tab_id)
    }

    // ---- panes ----

    /// Divide `pane` com um PTY novo ao lado; a fileira se reparte por igual
    /// e o foco vai para o pane novo. Recusa (`TooDeep`) o split que passaria
    /// a árvore de [`MAX_PANE_DEPTH`] níveis.
    pub fn split_pane(
        &mut self,
        pane: PaneId,
        kind: SplitKind,
        pty: PtyId,
    ) -> Result<PaneId, RegistryError> {
        self.ensure_unbound(pty)?;
        let (si, ti) = self
            .locate_leaf(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let session = &mut self.sessions[si];
        let tab = &mut session.tabs[ti];
        let root = tab.root.as_mut().ok_or(RegistryError::PaneNotFound(pane))?;
        if root.leaf_depth(pane).is_some_and(|d| d >= MAX_PANE_DEPTH) {
            return Err(RegistryError::TooDeep(pane));
        }
        let new_pane = root
            .split_leaf(pane, kind, pty)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        root.equalize_toward(new_pane, kind);
        tab.active_pane = Some(new_pane);
        // Como no app: o split não passa pelo histórico de abas.
        session.active_tab = Some(tab.id);
        self.active_session = Some(session.id);
        Ok(new_pane)
    }

    /// Fecha o pane: o split some e a fileira se reparte por igual; aba sem
    /// pane fecha, e sessão sem aba também. Devolve o PTY dele.
    pub fn close_pane(&mut self, pane: PaneId) -> Result<Vec<PtyId>, RegistryError> {
        let (si, ti) = self
            .locate_leaf(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let tab = &mut self.sessions[si].tabs[ti];
        let root = tab.root.take().ok_or(RegistryError::PaneNotFound(pane))?;
        let pty = root
            .leaf_pty(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let hint = root.close_hint(pane);
        match root.remove_leaf(pane) {
            Some(mut root) => {
                if let Some((kind, neighbor)) = hint {
                    root.equalize_toward(neighbor, kind);
                }
                tab.active_pane = match tab.active_pane {
                    Some(current) if root.contains(current) => Some(current),
                    _ => Some(root.first_leaf()),
                };
                tab.root = Some(root);
            }
            None => {
                self.sessions[si].remove_tab_at(ti);
                self.remove_session_if_empty(si);
            }
        }
        Ok(vec![pty])
    }

    // ---- desfazer fechamento ----

    /// [`Self::close_pane`] que devolve também o buraco que ficou, para o
    /// "Desfazer" ([`Self::put_back`]).
    pub fn take_pane(&mut self, pane: PaneId) -> Result<(Vec<PtyId>, Hole), RegistryError> {
        let (si, ti) = self
            .locate_leaf(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let session = &self.sessions[si];
        let before = session.tabs[ti].clone();
        let (home, label, repo_root) =
            (session.id, session.label.clone(), session.repo_root.clone());
        let ptys = self.close_pane(pane)?;
        let left = self
            .session(home)
            .and_then(|s| s.tabs.iter().find(|t| t.id == before.id))
            .and_then(|t| t.root.clone());
        let spot = match (left, before.root) {
            (Some(after), Some(root)) => Spot::Pane {
                tab: before.id,
                pane,
                before: root,
                after,
            },
            // O último pane da aba levou a aba junto: o buraco é a aba.
            (_, root) => Spot::Tab {
                index: ti,
                tab: Tab { root, ..before },
            },
        };
        Ok((
            ptys,
            Hole {
                session: home,
                label,
                repo_root,
                spot,
            },
        ))
    }

    /// [`Self::close_tab`] que devolve também o buraco que ficou.
    pub fn take_tab(&mut self, tab: TabId) -> Result<(Vec<PtyId>, Hole), RegistryError> {
        let (si, ti) = self.tab_index(tab)?;
        let session = &self.sessions[si];
        let hole = Hole {
            session: session.id,
            label: session.label.clone(),
            repo_root: session.repo_root.clone(),
            spot: Spot::Tab {
                index: ti,
                tab: session.tabs[ti].clone(),
            },
        };
        let ptys = self.close_tab(tab)?;
        Ok((ptys, hole))
    }

    /// Recoloca o que [`Self::take_pane`]/[`Self::take_tab`] tirou. No mesmo
    /// lugar quando ele ainda existe: a aba com a árvore na forma que o
    /// fechamento deixou (ratios mexidos depois não contam; o pane volta com
    /// os ratios de antes), ou a
    /// sessão (a aba volta na posição dela). Senão, aba nova na sessão; sem
    /// a sessão, na ativa; sem sessão nenhuma, numa sessão nova com o rótulo
    /// da antiga. O recolocado fica com o foco.
    pub fn put_back(&mut self, hole: Hole) -> Result<(), RegistryError> {
        for pty in hole.ptys() {
            self.ensure_unbound(pty)?;
        }
        let Hole {
            session,
            label,
            repo_root,
            spot,
        } = hole;
        let home = self.session_index(session).ok();
        let tab = match spot {
            Spot::Pane {
                tab,
                pane,
                before,
                after,
            } => {
                let in_place = home.and_then(|si| {
                    self.sessions[si]
                        .tabs
                        .iter()
                        .position(|t| {
                            t.id == tab && t.root.as_ref().is_some_and(|r| r.same_shape(&after))
                        })
                        .map(|ti| (si, ti))
                });
                if let Some((si, ti)) = in_place {
                    let t = &mut self.sessions[si].tabs[ti];
                    t.root = Some(before);
                    t.active_pane = Some(pane);
                    t.zoomed = None;
                    self.sessions[si].set_active_tab(tab);
                    self.active_session = Some(session);
                    return Ok(());
                }
                let pty = before
                    .leaf_pty(pane)
                    .ok_or(RegistryError::PaneNotFound(pane))?;
                Tab::from_pty(pty)
            }
            Spot::Tab { index, tab } => {
                if let Some(si) = home {
                    let s = &mut self.sessions[si];
                    let id = tab.id;
                    s.tabs.insert(index.min(s.tabs.len()), tab);
                    s.set_active_tab(id);
                    self.active_session = Some(session);
                    return Ok(());
                }
                tab
            }
        };
        let target = home.or_else(|| {
            self.active_session
                .and_then(|id| self.session_index(id).ok())
        });
        match target {
            Some(si) => {
                let s = &mut self.sessions[si];
                let id = tab.id;
                s.tabs.push(tab);
                s.set_active_tab(id);
                self.active_session = Some(s.id);
            }
            None => {
                let s = Session::new(&label, repo_root, tab, Tag::default());
                self.active_session = Some(s.id);
                self.sessions.push(s);
            }
        }
        Ok(())
    }

    /// Foca o pane: aba e sessão dele viram as ativas.
    pub fn focus_pane(&mut self, pane: PaneId) -> Result<(), RegistryError> {
        let (si, ti) = self
            .sessions
            .iter()
            .enumerate()
            .find_map(|(si, s)| {
                s.tabs
                    .iter()
                    .position(|t| t.root.as_ref().is_some_and(|r| r.contains(pane)))
                    .map(|ti| (si, ti))
            })
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let session = &mut self.sessions[si];
        session.tabs[ti].active_pane = Some(pane);
        let tab_id = session.tabs[ti].id;
        session.set_active_tab(tab_id);
        self.active_session = Some(session.id);
        Ok(())
    }

    /// O ratio do split `split` (arrastar o divisor). NaN e infinito são
    /// recusados (`InvalidRatio`).
    pub fn set_split_ratio(&mut self, split: PaneId, ratio: f64) -> Result<(), RegistryError> {
        if !ratio.is_finite() {
            return Err(RegistryError::InvalidRatio(ratio));
        }
        self.any_root(|r| r.set_ratio(split, ratio))
            .then_some(())
            .ok_or(RegistryError::NotASplit(split))
    }

    /// O pane passa a ocupar `share` (0.1–0.9) do split em volta dele. Pane
    /// sozinho na aba não tem o que dividir: `NotASplit`. NaN e infinito são
    /// recusados (`InvalidRatio`).
    pub fn set_pane_share(&mut self, pane: PaneId, share: f64) -> Result<(), RegistryError> {
        if !share.is_finite() {
            return Err(RegistryError::InvalidRatio(share));
        }
        self.any_root(|r| r.set_share(pane, share))
            .then_some(())
            .ok_or(RegistryError::NotASplit(pane))
    }

    fn any_root(&mut self, mut f: impl FnMut(&mut PaneNode) -> bool) -> bool {
        self.sessions
            .iter_mut()
            .flat_map(|s| s.tabs.iter_mut())
            .any(|t| t.root.as_mut().is_some_and(&mut f))
    }

    /// O PTY `new` assume o pane de `old`: mesmo pane, mesma posição, e o
    /// foco vai para ele. `old` sai do registro sem fechar nada.
    pub fn replace_pty(&mut self, old: PtyId, new: PtyId) -> Result<PaneId, RegistryError> {
        self.ensure_unbound(new)?;
        let (session_id, tab_id, _) = self
            .locate_pty(old)
            .ok_or(RegistryError::PtyNotVisible(old))?;
        let si = self.session_index(session_id)?;
        let session = &mut self.sessions[si];
        let tab = session
            .tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
            .ok_or(RegistryError::TabNotFound(tab_id))?;
        let pane = tab
            .root
            .as_mut()
            .and_then(|r| r.swap_leaf_pty(old, new))
            .ok_or(RegistryError::PtyNotVisible(old))?;
        tab.active_pane = Some(pane);
        session.set_active_tab(tab_id);
        self.active_session = Some(session_id);
        Ok(pane)
    }

    /// Troca dois panes de lugar (até entre abas e sessões); cada um leva o
    /// id e o PTY. O foco não muda de aba; numa troca entre abas, o pane
    /// ativo de cada uma passa a ser o que chegou.
    pub fn swap_panes(&mut self, a: PaneId, b: PaneId) -> Result<(), RegistryError> {
        if a == b {
            return Err(RegistryError::SamePane(a));
        }
        let (sa, ta) = self.locate_leaf(a).ok_or(RegistryError::PaneNotFound(a))?;
        let (sb, tb) = self.locate_leaf(b).ok_or(RegistryError::PaneNotFound(b))?;
        let node = |l: &Layout, s: usize, t: usize, p: PaneId| {
            l.sessions[s].tabs[t]
                .root
                .as_ref()
                .and_then(|r| r.leaf_node(p))
                .cloned()
        };
        let (Some(node_a), Some(node_b)) = (node(self, sa, ta, a), node(self, sb, tb, b)) else {
            return Err(RegistryError::PaneNotFound(a));
        };
        // Por um lugar vago: na mesma árvore, trocar `a` por `b` direto
        // deixaria dois `b` e a segunda troca poderia achar o errado.
        let hole = Uuid::new_v4();
        let placeholder = PaneNode::Leaf {
            id: hole,
            pty: hole,
        };
        let mut put = |s: usize, t: usize, at: PaneId, node: PaneNode| {
            self.sessions[s].tabs[t]
                .root
                .as_mut()
                .is_some_and(|r| r.replace_leaf(at, node).is_ok())
        };
        let done =
            put(sa, ta, a, placeholder) && put(sb, tb, b, node_a) && put(sa, ta, hole, node_b);
        debug_assert!(done, "as duas folhas foram achadas antes");
        for (s, t) in [(sa, ta), (sb, tb)] {
            let tab = &mut self.sessions[s].tabs[t];
            let Some(active) = tab.active_pane else {
                continue;
            };
            if tab.root.as_ref().is_some_and(|r| r.is_leaf(active)) {
                continue;
            }
            if active == a {
                tab.active_pane = Some(b);
            } else if active == b {
                tab.active_pane = Some(a);
            }
        }
        Ok(())
    }

    /// Leva o pane para o lado `side` de `anchor` (até em outra aba ou
    /// sessão), com o id e o PTY de sempre. `share` é a parte (0.1–0.9) do
    /// split novo que o pane ocupa; sem ela, a fileira se reparte por igual,
    /// como no split. De onde ele saiu fecha como o `close_pane`: o split some
    /// e a fileira se reparte; aba vazia fecha. Tirar o último pane da sessão
    /// a fecharia: recusa (`LastPaneOfSession`). O foco segue o pane se estava
    /// nele.
    pub fn move_pane(
        &mut self,
        pane: PaneId,
        anchor: PaneId,
        side: Side,
        share: Option<f64>,
    ) -> Result<(), RegistryError> {
        if pane == anchor {
            return Err(RegistryError::SamePane(pane));
        }
        if let Some(share) = share.filter(|s| !s.is_finite()) {
            return Err(RegistryError::InvalidRatio(share));
        }
        let (si, ti) = self
            .locate_leaf(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let (sa, ta) = self
            .locate_leaf(anchor)
            .ok_or(RegistryError::PaneNotFound(anchor))?;
        // Tudo conferido ANTES de tirar o pane do lugar.
        let tab = &self.sessions[si].tabs[ti];
        let root = tab.root.clone().ok_or(RegistryError::PaneNotFound(pane))?;
        let active_before = tab.active_pane;
        let node = root
            .leaf_node(pane)
            .cloned()
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let anchor_root = self.sessions[sa].tabs[ta]
            .root
            .as_ref()
            .ok_or(RegistryError::PaneNotFound(anchor))?;
        let anchor_node = anchor_root
            .leaf_node(anchor)
            .cloned()
            .ok_or(RegistryError::PaneNotFound(anchor))?;
        if anchor_root
            .leaf_depth(anchor)
            .is_some_and(|d| d >= MAX_PANE_DEPTH)
        {
            return Err(RegistryError::TooDeep(anchor));
        }
        let anchor_tab = self.sessions[sa].tabs[ta].id;
        let hint = root.close_hint(pane);
        let rest = root.remove_leaf(pane);
        if rest.is_none() && self.sessions[si].tabs.len() == 1 {
            return Err(RegistryError::LastPaneOfSession(pane));
        }
        let was_focused = self.focused_pane() == Some(pane);

        match rest {
            Some(mut rest) => {
                if let Some((kind, neighbor)) = hint {
                    rest.equalize_toward(neighbor, kind);
                }
                let slot = &mut self.sessions[si].tabs[ti];
                slot.active_pane = match active_before {
                    Some(current) if rest.contains(current) => Some(current),
                    _ => Some(rest.first_leaf()),
                };
                slot.root = Some(rest);
            }
            // Só a aba fecha: a sessão tem outras (conferido acima).
            None => {
                self.sessions[si].remove_tab_at(ti);
            }
        }
        let kind = side.split();
        let ratio = share.map_or(0.5, |s| {
            let s = s.clamp(MIN_RATIO, MAX_RATIO);
            if side.comes_first() {
                s
            } else {
                1.0 - s
            }
        });
        let (first, second) = if side.comes_first() {
            (node, anchor_node)
        } else {
            (anchor_node, node)
        };
        let split = PaneNode::Split {
            id: Uuid::new_v4(),
            split: kind,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        };
        // A aba da âncora segue de pé (a âncora é outra folha), achada pelo
        // id porque os índices podem ter mudado.
        if let Some(root) = self
            .sessions
            .iter_mut()
            .flat_map(|s| s.tabs.iter_mut())
            .find(|t| t.id == anchor_tab)
            .and_then(|t| t.root.as_mut())
        {
            let placed = root.replace_leaf(anchor, split).is_ok();
            debug_assert!(placed, "a âncora foi achada antes");
            if placed && share.is_none() {
                root.equalize_toward(pane, kind);
            }
        }
        if was_focused {
            self.focus_pane(pane)?;
        }
        Ok(())
    }

    /// Tira o pane do split e abre uma aba nova só dele na mesma sessão; ela
    /// e a sessão viram as ativas. Pane sozinho na aba não tem o que levar
    /// (`NotASplit`).
    pub fn move_pane_to_new_tab(&mut self, pane: PaneId) -> Result<TabId, RegistryError> {
        let (si, ti) = self
            .locate_leaf(pane)
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let tab = &self.sessions[si].tabs[ti];
        let root = tab.root.clone().ok_or(RegistryError::PaneNotFound(pane))?;
        let active_before = tab.active_pane;
        let node = root
            .leaf_node(pane)
            .cloned()
            .ok_or(RegistryError::PaneNotFound(pane))?;
        let hint = root.close_hint(pane);
        let Some(mut rest) = root.remove_leaf(pane) else {
            return Err(RegistryError::NotASplit(pane));
        };
        if let Some((kind, neighbor)) = hint {
            rest.equalize_toward(neighbor, kind);
        }
        let session = &mut self.sessions[si];
        let slot = &mut session.tabs[ti];
        slot.active_pane = match active_before {
            Some(current) if rest.contains(current) => Some(current),
            _ => Some(rest.first_leaf()),
        };
        slot.root = Some(rest);
        let fresh = Tab {
            id: Uuid::new_v4(),
            title: None,
            view: None,
            active_pane: Some(pane),
            root: Some(node),
            zoomed: None,
            created_at: Utc::now(),
        };
        let fresh_id = fresh.id;
        session.tabs.push(fresh);
        session.set_active_tab(fresh_id);
        self.active_session = Some(session.id);
        Ok(fresh_id)
    }

    // ---- boot ----

    /// O PTY reaberto no boot assume o pane do que morreu (#50).
    pub fn remap_ptys(&mut self, remap: &HashMap<PtyId, PtyId>) {
        if remap.is_empty() {
            return;
        }
        for root in self
            .sessions
            .iter_mut()
            .flat_map(|s| s.tabs.iter_mut())
            .filter_map(|t| t.root.as_mut())
        {
            root.remap_ptys(remap);
        }
    }

    /// Tira os panes de PTY que não voltou. Aba de terminal sem pane some;
    /// a sessão fica, mesmo vazia, menos a de Docker, que some sem aba (como
    /// no boot do app, `rows_to_workspaces`). Foco que apontava para o que
    /// saiu cai no primeiro que ficou.
    pub fn prune_ptys(&mut self, valid: &HashSet<PtyId>) {
        for session in self.sessions.iter_mut() {
            session.tabs.retain_mut(|tab| {
                let Some(root) = tab.root.take() else {
                    return true;
                };
                let Some(root) = root.retain_ptys(valid) else {
                    return false;
                };
                if !tab.active_pane.is_some_and(|p| root.contains(p)) {
                    tab.active_pane = Some(root.first_leaf());
                }
                tab.root = Some(root);
                true
            });
        }
        self.sessions
            .retain(|s| s.kind != SessionKind::Docker || !s.tabs.is_empty());
        self.repair_refs();
    }

    /// Conserta referência que não aponta para nada (arquivo antigo ou
    /// editado à mão, aba que saiu no boot): ativo, zoom, ratio.
    pub fn repair_refs(&mut self) {
        for session in self.sessions.iter_mut() {
            if !session
                .active_tab
                .is_some_and(|t| session.tabs.iter().any(|x| x.id == t))
            {
                session.active_tab = session.tabs.first().map(|t| t.id);
            }
            session.side_ratio = if session.side_ratio.is_finite() {
                session.side_ratio.clamp(MIN_RATIO, MAX_RATIO)
            } else {
                DEFAULT_SIDE_RATIO
            };
            for tab in session.tabs.iter_mut() {
                match tab.root.as_mut() {
                    Some(root) => {
                        root.clamp_ratios();
                        if !tab.active_pane.is_some_and(|p| root.is_leaf(p)) {
                            tab.active_pane = Some(root.first_leaf());
                        }
                        // Como o `restore_zoom` do app: só vale num split e
                        // no pane ativo.
                        let fits = |p: PaneId| {
                            matches!(root, PaneNode::Split { .. })
                                && root.is_leaf(p)
                                && tab.active_pane == Some(p)
                        };
                        if !tab.zoomed.is_some_and(fits) {
                            tab.zoomed = None;
                        }
                    }
                    None => {
                        tab.active_pane = None;
                        tab.zoomed = None;
                    }
                }
            }
        }
        if !self
            .active_session
            .is_some_and(|id| self.sessions.iter().any(|s| s.id == id))
        {
            self.active_session = self.sessions.first().map(|s| s.id);
        }
    }
}

// ---- tetos e conferência do layout inteiro ----

/// Teto do rótulo da sessão e do título da aba, em bytes. A redação pode
/// alongar o texto (a marca é maior que um segredo curto): o teto por campo
/// limita quanto, e o teto do snapshot inteiro fica com quem grava.
pub const MAX_LABEL_BYTES: usize = 512;
/// Teto da pasta da sessão (`PATH_MAX` do Linux).
pub const MAX_PATH_BYTES: usize = 4096;
/// Teto da cor (um nome ou `#rrggbb`).
pub const MAX_COLOR_BYTES: usize = 64;
/// Teto do grupo da lateral.
pub const MAX_GROUP_BYTES: usize = 256;
/// Teto das telas opacas (`view`, `side_view`).
pub const MAX_VIEW_BYTES: usize = 1024;

/// Recusa o texto acima de `max` bytes.
pub(crate) fn check_len(
    field: &'static str,
    text: Option<&str>,
    max: usize,
) -> Result<(), RegistryError> {
    match text {
        Some(t) if t.len() > max => Err(RegistryError::FieldTooLong { field, max }),
        _ => Ok(()),
    }
}

impl Layout {
    /// O layout inteiro dentro das regras que as operações garantem e que um
    /// layout vindo de fora (a troca inteira, o arquivo) pode furar: cada
    /// texto no teto dele e nenhum id repetido (sessão, aba, pane, PTY).
    pub fn validate(&self) -> Result<(), RegistryError> {
        let (mut sessions, mut tabs, mut panes, mut ptys) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for session in &self.sessions {
            sessions.push(session.id);
            check_len("label", Some(&session.label), MAX_LABEL_BYTES)?;
            check_len("repo_root", session.repo_root.as_deref(), MAX_PATH_BYTES)?;
            check_len("color", session.color.as_deref(), MAX_COLOR_BYTES)?;
            check_len("group", session.group.as_deref(), MAX_GROUP_BYTES)?;
            check_len("side_view", session.side_view.as_deref(), MAX_VIEW_BYTES)?;
            for tab in &session.tabs {
                tabs.push(tab.id);
                check_len("title", tab.title.as_deref(), MAX_LABEL_BYTES)?;
                check_len("view", tab.view.as_deref(), MAX_VIEW_BYTES)?;
                if let Some(root) = &tab.root {
                    root.collect_ids(&mut panes, &mut ptys);
                }
            }
        }
        for ids in [sessions, tabs, panes, ptys] {
            let mut seen = HashSet::with_capacity(ids.len());
            if let Some(id) = ids.into_iter().find(|id| !seen.insert(*id)) {
                return Err(RegistryError::DuplicateId(id));
            }
        }
        Ok(())
    }

    /// Leva o histórico de abas de `old` para as sessões que continuam em
    /// `self` (o histórico não vai ao disco nem pelo fio): só as abas que
    /// ainda existem e não são a ativa.
    pub fn carry_history_from(&mut self, old: &Layout) {
        for session in self.sessions.iter_mut() {
            let Some(before) = old.session(session.id) else {
                continue;
            };
            let alive: HashSet<TabId> = session.tabs.iter().map(|t| t.id).collect();
            session.history = before
                .history
                .iter()
                .copied()
                .filter(|t| alive.contains(t) && Some(*t) != session.active_tab)
                .collect();
        }
    }

    /// O painel ao lado da coluna de abas: tela (opaca), proporção e se está
    /// expandido. Proporção fora de 0.1–0.9 é trazida para dentro; NaN e
    /// infinito são recusados.
    pub fn set_side_panel(
        &mut self,
        session: SessionId,
        side_view: Option<String>,
        side_ratio: f64,
        side_expanded: bool,
    ) -> Result<(), RegistryError> {
        if !side_ratio.is_finite() {
            return Err(RegistryError::InvalidRatio(side_ratio));
        }
        check_len("side_view", side_view.as_deref(), MAX_VIEW_BYTES)?;
        let idx = self.session_index(session)?;
        let s = &mut self.sessions[idx];
        s.side_view = side_view;
        s.side_ratio = side_ratio.clamp(MIN_RATIO, MAX_RATIO);
        s.side_expanded = side_expanded;
        Ok(())
    }

    /// Maximiza `pane` na aba `tab` (e lhe dá o foco), ou desfaz com `None`.
    /// Como o `restore_zoom` do app: só um pane de um split.
    pub fn set_zoom(&mut self, tab: TabId, pane: Option<PaneId>) -> Result<(), RegistryError> {
        let (si, ti) = self.tab_index(tab)?;
        let tab = &mut self.sessions[si].tabs[ti];
        let Some(pane) = pane else {
            tab.zoomed = None;
            return Ok(());
        };
        match tab.root.as_ref() {
            Some(root @ PaneNode::Split { .. }) if root.is_leaf(pane) => {}
            Some(root) if root.is_leaf(pane) => return Err(RegistryError::NotASplit(pane)),
            _ => return Err(RegistryError::PaneNotFound(pane)),
        }
        tab.active_pane = Some(pane);
        tab.zoomed = Some(pane);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn pty() -> PtyId {
        Uuid::new_v4()
    }

    fn one(layout: &mut Layout) -> (SessionId, PtyId) {
        let p = pty();
        let s = layout
            .create_session(" dev ", None, p, Tag::default())
            .unwrap();
        (s, p)
    }

    #[test]
    fn create_session_starts_with_one_tab_and_activates() {
        let mut l = Layout::default();
        let (s, p) = one(&mut l);
        assert_eq!(l.active_session, Some(s));
        let session = l.session(s).unwrap();
        assert_eq!(session.label, "dev");
        assert!(!session.label_locked);
        assert_eq!(session.tabs.len(), 1);
        assert_eq!(session.active_tab, Some(session.tabs[0].id));
        assert_eq!(l.locate_pty(p).map(|x| x.0), Some(s));
    }

    #[test]
    fn a_pty_is_bound_to_one_pane_only() {
        let mut l = Layout::default();
        let (s, p) = one(&mut l);
        assert!(matches!(
            l.create_session("x", None, p, Tag::default()),
            Err(RegistryError::PtyAlreadyBound(_))
        ));
        assert!(matches!(
            l.create_tab(p, Some(s)),
            Err(RegistryError::PtyAlreadyBound(_))
        ));
        let (_, _, pane) = l.locate_pty(p).unwrap();
        assert!(matches!(
            l.split_pane(pane, SplitKind::H, p),
            Err(RegistryError::PtyAlreadyBound(_))
        ));
    }

    #[test]
    fn create_tab_without_session_fails_when_none_active() {
        let mut l = Layout::default();
        assert!(matches!(
            l.create_tab(pty(), None),
            Err(RegistryError::NoActiveSession)
        ));
    }

    #[test]
    fn rename_locks_and_empty_rename_is_a_noop() {
        let mut l = Layout::default();
        let (s, _) = one(&mut l);
        l.rename_session(s, "   ").unwrap();
        assert!(!l.session(s).unwrap().label_locked);
        l.rename_session(s, " api ").unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.label, "api");
        assert!(session.label_locked);
        l.set_session_color(s, Some(" ".into())).unwrap();
        l.set_session_group(s, Some(" work ".into())).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.color, None);
        assert_eq!(session.group.as_deref(), Some("work"));
    }

    #[test]
    fn closing_last_tab_closes_session_and_activates_neighbor() {
        let mut l = Layout::default();
        let (a, _) = one(&mut l);
        let (b, pb) = one(&mut l);
        let tab_b = l.locate_pty(pb).unwrap().1;
        assert_eq!(l.close_tab(tab_b).unwrap(), vec![pb]);
        assert!(l.session(b).is_none());
        assert_eq!(l.active_session, Some(a));
    }

    #[test]
    fn closing_active_tab_goes_to_previously_used_one() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let t0 = l.locate_pty(p0).unwrap().1;
        let t1 = l.create_tab(pty(), Some(s)).unwrap();
        let t2 = l.create_tab(pty(), Some(s)).unwrap();
        l.activate_tab(t0).unwrap();
        l.activate_tab(t2).unwrap();
        l.close_tab(t2).unwrap();
        assert_eq!(l.session(s).unwrap().active_tab, Some(t0));
        let _ = t1;
    }

    fn order(l: &Layout) -> Vec<SessionId> {
        l.sessions.iter().map(|s| s.id).collect()
    }

    #[test]
    fn move_session_goes_before_or_after_anchor() {
        let mut l = Layout::default();
        let (a, _) = one(&mut l);
        let (b, _) = one(&mut l);
        let (c, _) = one(&mut l);
        l.move_session(c, a, false).unwrap();
        assert_eq!(order(&l), vec![c, a, b]);
        l.move_session(c, b, true).unwrap();
        assert_eq!(order(&l), vec![a, b, c]);
        l.move_session(a, b, true).unwrap();
        assert_eq!(order(&l), vec![b, a, c]);
        // Sobre ela mesma: nada muda.
        l.move_session(a, a, true).unwrap();
        assert_eq!(order(&l), vec![b, a, c]);
    }

    #[test]
    fn move_session_refuses_other_group_and_unknown_ids() {
        let mut l = Layout::default();
        let (a, _) = one(&mut l);
        let (b, _) = one(&mut l);
        l.set_session_group(b, Some("work".into())).unwrap();
        assert!(matches!(
            l.move_session(a, b, false),
            Err(RegistryError::OtherGroup(id)) if id == b
        ));
        let ghost = SessionId::new_v4();
        assert!(matches!(
            l.move_session(a, ghost, false),
            Err(RegistryError::SessionNotFound(_))
        ));
        assert_eq!(order(&l), vec![a, b]);
    }

    #[test]
    fn move_session_applies_as_change() {
        let mut l = Layout::default();
        let (a, _) = one(&mut l);
        let (b, _) = one(&mut l);
        let change: crate::ops::Change = serde_json::from_value(serde_json::json!({
            "change": "move_session", "session": b, "anchor": a
        }))
        .unwrap();
        assert_eq!(l.apply(change).unwrap(), crate::ops::Outcome::Done);
        assert_eq!(order(&l), vec![b, a]);
    }

    #[test]
    fn move_tab_reorders_within_session_and_clamps() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let t0 = l.locate_pty(p0).unwrap().1;
        let t1 = l.create_tab(pty(), Some(s)).unwrap();
        l.move_tab(t0, 99).unwrap();
        let order: Vec<TabId> = l.session(s).unwrap().tabs.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![t1, t0]);
    }

    #[test]
    fn split_focus_and_close_pane_promote_sibling() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let (_, tab, pane0) = l.locate_pty(p0).unwrap();
        let p1 = pty();
        let pane1 = l.split_pane(pane0, SplitKind::V, p1).unwrap();
        let t = &l.session(s).unwrap().tabs[0];
        assert_eq!(t.active_pane, Some(pane1));
        l.focus_pane(pane0).unwrap();
        assert_eq!(l.session(s).unwrap().tabs[0].active_pane, Some(pane0));
        assert_eq!(l.close_pane(pane0).unwrap(), vec![p0]);
        let t = &l.session(s).unwrap().tabs[0];
        assert_eq!(t.id, tab);
        assert_eq!(t.root, Some(PaneNode::Leaf { id: pane1, pty: p1 }));
        assert_eq!(t.active_pane, Some(pane1));
        // O último pane leva a aba e a sessão.
        l.close_pane(pane1).unwrap();
        assert!(l.sessions.is_empty());
        assert_eq!(l.active_session, None);
    }

    #[test]
    fn share_on_a_lone_pane_is_not_a_split() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let pane0 = l.locate_pty(p0).unwrap().2;
        assert!(matches!(
            l.set_pane_share(pane0, 0.3),
            Err(RegistryError::NotASplit(_))
        ));
        l.split_pane(pane0, SplitKind::H, pty()).unwrap();
        l.set_pane_share(pane0, 0.3).unwrap();
        let split = l.sessions[0].tabs[0].root.as_ref().unwrap().id();
        l.set_split_ratio(split, 0.05).unwrap();
        let Some(PaneNode::Split { ratio, .. }) = &l.sessions[0].tabs[0].root else {
            panic!("split");
        };
        assert_eq!(*ratio, MIN_RATIO);
    }

    #[test]
    fn replace_pty_keeps_the_pane_and_focuses_it() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let (_, _, pane0) = l.locate_pty(p0).unwrap();
        l.split_pane(pane0, SplitKind::V, pty()).unwrap();
        let new = pty();
        assert_eq!(l.replace_pty(p0, new).unwrap(), pane0);
        assert_eq!(l.locate_pty(new).map(|x| x.2), Some(pane0));
        assert!(l.locate_pty(p0).is_none());
        assert_eq!(l.sessions[0].tabs[0].active_pane, Some(pane0));
        assert!(matches!(
            l.replace_pty(p0, pty()),
            Err(RegistryError::PtyNotVisible(_))
        ));
    }

    #[test]
    fn swap_panes_across_tabs_moves_ids_and_ptys() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let p1 = pty();
        l.create_tab(p1, Some(s)).unwrap();
        let (_, t0, a) = l.locate_pty(p0).unwrap();
        let (_, t1, b) = l.locate_pty(p1).unwrap();
        assert!(matches!(
            l.swap_panes(a, a),
            Err(RegistryError::SamePane(_))
        ));
        l.swap_panes(a, b).unwrap();
        assert_eq!(l.locate_pty(p0), Some((s, t1, a)));
        assert_eq!(l.locate_pty(p1), Some((s, t0, b)));
        assert_eq!(l.sessions[0].tabs[0].active_pane, Some(b));
    }

    #[test]
    fn prune_drops_dead_panes_but_keeps_empty_session() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let (_, _, pane0) = l.locate_pty(p0).unwrap();
        let p1 = pty();
        let pane1 = l.split_pane(pane0, SplitKind::V, p1).unwrap();
        let (dead_session, _) = one(&mut l);
        let old = pty();
        let tab = l.create_tab(old, Some(s)).unwrap();
        let reborn = pty();
        l.remap_ptys(&HashMap::from([(old, reborn)]));
        l.prune_ptys(&HashSet::from([p0, reborn]));
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.tabs[0].active_pane, Some(pane0), "{pane1} saiu");
        assert_eq!(l.locate_pty(reborn).map(|x| x.1), Some(tab));
        assert!(l.session(dead_session).unwrap().tabs.is_empty());
        assert_eq!(l.session(dead_session).unwrap().active_tab, None);
    }

    #[test]
    fn prune_drops_docker_session_left_without_tabs() {
        let mut l = Layout::default();
        let (user, _) = one(&mut l);
        let (docker, _) = one(&mut l);
        l.sessions[1].kind = SessionKind::Docker;
        l.prune_ptys(&HashSet::new());
        assert!(l.session(user).is_some());
        assert!(l.session(docker).is_none());
        assert_eq!(l.active_session, Some(user));
    }

    #[test]
    fn repair_keeps_zoom_only_on_the_active_pane_of_a_split() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let (_, _, pane0) = l.locate_pty(p0).unwrap();
        // Aba de um pane só: não há o que maximizar.
        l.sessions[0].tabs[0].zoomed = Some(pane0);
        l.repair_refs();
        assert_eq!(l.sessions[0].tabs[0].zoomed, None);
        // Split com o foco no pane novo: zoom no outro cai.
        let pane1 = l.split_pane(pane0, SplitKind::V, pty()).unwrap();
        l.sessions[0].tabs[0].zoomed = Some(pane0);
        l.repair_refs();
        assert_eq!(l.sessions[0].tabs[0].zoomed, None);
        l.sessions[0].tabs[0].zoomed = Some(pane1);
        l.repair_refs();
        assert_eq!(l.sessions[0].tabs[0].zoomed, Some(pane1));
    }

    /// Uma aba com `MAX_PANE_DEPTH` níveis de split; devolve a folha do fundo.
    pub(crate) fn deepest(l: &mut Layout) -> PaneId {
        let (_, p0) = one(l);
        let (_, _, mut pane) = l.locate_pty(p0).unwrap();
        for _ in 1..MAX_PANE_DEPTH {
            pane = l.split_pane(pane, SplitKind::V, pty()).unwrap();
        }
        pane
    }

    #[test]
    fn split_stops_at_the_depth_cap() {
        let mut l = Layout::default();
        let pane = deepest(&mut l);
        assert_eq!(l.max_pane_depth(), MAX_PANE_DEPTH);
        let before = l.clone();
        assert!(matches!(
            l.split_pane(pane, SplitKind::H, pty()),
            Err(RegistryError::TooDeep(p)) if p == pane
        ));
        assert_eq!(l, before);
    }

    #[test]
    fn non_finite_ratio_and_share_are_refused() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let (_, _, pane) = l.locate_pty(p0).unwrap();
        let new = l.split_pane(pane, SplitKind::H, pty()).unwrap();
        let split = l.sessions[0].tabs[0].root.as_ref().unwrap().id();
        let before = l.clone();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                l.set_split_ratio(split, bad),
                Err(RegistryError::InvalidRatio(_))
            ));
            assert!(matches!(
                l.set_pane_share(new, bad),
                Err(RegistryError::InvalidRatio(_))
            ));
        }
        assert_eq!(l, before);
    }

    #[test]
    fn short_ids_follow_sidebar_order() {
        let mut l = Layout::default();
        one(&mut l);
        one(&mut l);
        let short = l.session_short_ids();
        assert_eq!(short.len(), 2);
        for (s, short) in l.sessions.iter().zip(short) {
            assert!(s.id.simple().to_string().ends_with(&short));
        }
    }

    #[test]
    fn back_tab_walks_history_and_stops_when_empty() {
        let mut l = Layout::default();
        assert!(matches!(l.back_tab(), Err(RegistryError::NoActiveSession)));
        let (s, p0) = one(&mut l);
        let t0 = l.locate_pty(p0).unwrap().1;
        let t1 = l.create_tab(pty(), Some(s)).unwrap();
        let t2 = l.create_tab(pty(), Some(s)).unwrap();
        assert_eq!(l.session(s).unwrap().active_tab, Some(t2));
        assert!(l.back_tab().unwrap());
        assert_eq!(l.session(s).unwrap().active_tab, Some(t1));
        assert!(l.back_tab().unwrap());
        assert_eq!(l.session(s).unwrap().active_tab, Some(t0));
        assert!(!l.back_tab().unwrap());
    }

    #[test]
    fn view_session_is_a_singleton_with_a_locked_label() {
        let mut l = Layout::default();
        let (user, _) = one(&mut l);
        let page = l.open_view_session("tyba", "settings");
        assert_ne!(page, user);
        let session = l.session(page).unwrap();
        assert!(session.label_locked);
        assert_eq!(session.tabs.len(), 1);
        assert_eq!(session.tabs[0].view.as_deref(), Some("settings"));
        assert!(session.tabs[0].root.is_none());
        l.activate_session(user).unwrap();
        assert_eq!(l.open_view_session("tyba", "settings"), page);
        assert_eq!(l.active_session, Some(page));
        assert_eq!(l.sessions.len(), 2);
    }

    #[test]
    fn content_tab_opens_beside_the_active_one_and_is_a_singleton() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let t0 = l.locate_pty(p0).unwrap().1;
        let t1 = l.create_tab(pty(), Some(s)).unwrap();
        l.activate_tab(t0).unwrap();
        let view = l.open_content_tab(None, "editor:x").unwrap();
        let order: Vec<TabId> = l.session(s).unwrap().tabs.iter().map(|t| t.id).collect();
        assert_eq!(order, vec![t0, view, t1]);
        l.activate_tab(t1).unwrap();
        assert_eq!(l.open_content_tab(Some(s), "editor:x").unwrap(), view);
        assert_eq!(l.session(s).unwrap().active_tab, Some(view));
        assert_eq!(l.session(s).unwrap().tabs.len(), 3);
        // Voltar a partir dela vai para a aba de onde veio.
        assert!(l.back_tab().unwrap());
        assert_eq!(l.session(s).unwrap().active_tab, Some(t1));
    }

    #[test]
    fn move_pane_puts_it_beside_the_anchor_and_the_old_row_evens_out() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let (_, tab, a) = l.locate_pty(p0).unwrap();
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let c = l.split_pane(b, SplitKind::V, pty()).unwrap();
        // a | b | c → a | c, e b embaixo de c com 30%.
        l.focus_pane(b).unwrap();
        l.move_pane(b, c, Side::Down, Some(0.3)).unwrap();
        let root = l.session(s).unwrap().tabs[0].root.clone().unwrap();
        let PaneNode::Split {
            split,
            ratio,
            second,
            ..
        } = &root
        else {
            panic!("split");
        };
        assert_eq!((*split, *ratio), (SplitKind::V, 0.5));
        let PaneNode::Split {
            split,
            ratio,
            first,
            second,
            ..
        } = second.as_ref()
        else {
            panic!("split");
        };
        assert_eq!(*split, SplitKind::H);
        assert!((ratio - 0.7).abs() < 1e-9);
        assert_eq!((first.id(), second.id()), (c, b));
        // O foco seguiu o pane.
        assert_eq!(l.focused_pane(), Some(b));
        assert_eq!(l.locate_pty(p0).map(|x| x.1), Some(tab));
    }

    #[test]
    fn move_pane_refuses_itself_the_last_pane_and_bad_share() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let (_, p1) = one(&mut l);
        let b = l.locate_pty(p1).unwrap().2;
        let before = l.clone();
        assert!(matches!(
            l.move_pane(a, a, Side::Left, None),
            Err(RegistryError::SamePane(_))
        ));
        assert!(matches!(
            l.move_pane(a, b, Side::Left, None),
            Err(RegistryError::LastPaneOfSession(p)) if p == a
        ));
        assert!(matches!(
            l.move_pane(a, b, Side::Left, Some(f64::NAN)),
            Err(RegistryError::InvalidRatio(_))
        ));
        assert_eq!(l, before);
    }

    #[test]
    fn move_last_pane_of_a_tab_closes_only_the_tab() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let p1 = pty();
        let t1 = l.create_tab(p1, Some(s)).unwrap();
        let b = l.locate_pty(p1).unwrap().2;
        l.move_pane(b, a, Side::Left, None).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 1);
        assert!(session.tabs.iter().all(|t| t.id != t1));
        assert_eq!(l.focused_pane(), Some(b));
        let Some(PaneNode::Split { first, .. }) = &session.tabs[0].root else {
            panic!("split");
        };
        assert_eq!(first.id(), b);
    }

    #[test]
    fn move_pane_stops_at_the_depth_cap() {
        let mut l = Layout::default();
        let deep = deepest(&mut l);
        let (_, p) = one(&mut l);
        let lone = l.locate_pty(p).unwrap().2;
        l.split_pane(lone, SplitKind::H, pty()).unwrap();
        let before = l.clone();
        assert!(matches!(
            l.move_pane(lone, deep, Side::Right, None),
            Err(RegistryError::TooDeep(p)) if p == deep
        ));
        assert_eq!(l, before);
    }

    #[test]
    fn move_to_new_tab_leaves_the_rest_and_refuses_a_lone_pane() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        assert!(matches!(
            l.move_pane_to_new_tab(a),
            Err(RegistryError::NotASplit(_))
        ));
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let fresh = l.move_pane_to_new_tab(b).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.active_tab, Some(fresh));
        assert_eq!(session.tabs[0].active_pane, Some(a));
        assert_eq!(session.tabs[1].active_pane, Some(b));
        assert_eq!(l.focused_pane(), Some(b));
    }

    // ---- desfazer fechamento ----

    /// Três panes lado a lado, com o divisor do primeiro arrastado: fechar
    /// reparte a fileira, desfazer devolve a árvore de antes (ratio junto).
    #[test]
    fn put_back_returns_the_pane_to_its_place_with_its_ratios() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let c = l.split_pane(b, SplitKind::V, pty()).unwrap();
        let root_split = l.session(s).unwrap().tabs[0].root.as_ref().unwrap().id();
        l.set_split_ratio(root_split, 0.7).unwrap();
        l.focus_pane(a).unwrap();
        let before = l.session(s).unwrap().tabs[0].root.clone();

        let (ptys, hole) = l.take_pane(b).unwrap();
        assert_eq!(ptys, hole.ptys());
        assert!(matches!(hole.spot, Spot::Pane { .. }));
        assert!(!l.session(s).unwrap().tabs[0]
            .root
            .as_ref()
            .unwrap()
            .contains(b));

        l.put_back(hole).unwrap();
        let tab = &l.session(s).unwrap().tabs[0];
        assert_eq!(tab.root, before, "a árvore de antes, ratios inclusive");
        assert_eq!(tab.active_pane, Some(b));
        assert_eq!(l.focused_pane(), Some(b));
        assert!(tab.root.as_ref().unwrap().contains(c));
    }

    /// Arrastar o divisor depois de fechar não tira o lugar do pane.
    #[test]
    fn put_back_ignores_a_divider_dragged_after_the_close() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let c = l.split_pane(b, SplitKind::V, pty()).unwrap();
        let before = l.session(s).unwrap().tabs[0].root.clone();
        let (_, hole) = l.take_pane(b).unwrap();
        let split = l.session(s).unwrap().tabs[0].root.as_ref().unwrap().id();
        l.set_split_ratio(split, 0.3).unwrap();
        l.put_back(hole).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 1);
        assert_eq!(session.tabs[0].root, before);
        assert!(session.tabs[0].root.as_ref().unwrap().contains(c));
    }

    /// O split mudou depois do fechamento: o pane volta como aba nova.
    #[test]
    fn put_back_opens_a_new_tab_when_the_split_changed() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let pb = l.session(s).unwrap().tabs[0]
            .root
            .as_ref()
            .unwrap()
            .leaf_pty(b)
            .unwrap();
        let (_, hole) = l.take_pane(b).unwrap();
        l.split_pane(a, SplitKind::H, pty()).unwrap();

        l.put_back(hole).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.tabs[1].ptys(), vec![pb]);
        assert_eq!(session.active_tab, Some(session.tabs[1].id));
        assert_eq!(l.locate_pty(pb).map(|p| p.0), Some(s));
    }

    /// A aba fechada volta na posição dela, com os panes e o título.
    #[test]
    fn put_back_returns_a_tab_to_its_index() {
        let mut l = Layout::default();
        let (s, _) = one(&mut l);
        let middle = l.create_tab(pty(), Some(s)).unwrap();
        l.create_tab(pty(), Some(s)).unwrap();
        let pane = l.session(s).unwrap().tabs[1].active_pane.unwrap();
        l.split_pane(pane, SplitKind::H, pty()).unwrap();
        l.sessions[0].tabs[1].title = Some("api".into());
        let before = l.session(s).unwrap().tabs[1].clone();

        let (ptys, hole) = l.take_tab(middle).unwrap();
        assert_eq!(ptys.len(), 2);
        assert_eq!(l.session(s).unwrap().tabs.len(), 2);
        l.put_back(hole).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs[1], before);
        assert_eq!(session.active_tab, Some(middle));
    }

    /// O último pane da aba leva a aba; sem a sessão, volta na ativa.
    #[test]
    fn put_back_falls_into_the_active_session_when_its_own_is_gone() {
        let mut l = Layout::default();
        let (gone, p0) = one(&mut l);
        let (other, _) = one(&mut l);
        let lone = l.locate_pty(p0).unwrap().2;
        let (_, hole) = l.take_pane(lone).unwrap();
        assert!(matches!(hole.spot, Spot::Tab { .. }));
        assert!(l.session(gone).is_none(), "a sessão sem aba saiu");

        l.put_back(hole).unwrap();
        assert_eq!(l.locate_pty(p0).map(|p| p.0), Some(other));
        assert_eq!(l.focused_pane(), l.locate_pty(p0).map(|p| p.2));
    }

    /// Sem sessão nenhuma: uma nova, com o rótulo da antiga.
    #[test]
    fn put_back_into_an_empty_layout_makes_a_session() {
        let mut l = Layout::default();
        let (_, p0) = one(&mut l);
        let tab = l.sessions[0].tabs[0].id;
        let (_, hole) = l.take_tab(tab).unwrap();
        assert!(l.sessions.is_empty());
        l.put_back(hole).unwrap();
        assert_eq!(l.sessions.len(), 1);
        assert_eq!(l.sessions[0].label, "dev");
        assert_eq!(l.locate_pty(p0).map(|p| p.0), l.active_session);
    }

    /// Dois fechados seguidos na mesma aba: desfeitos do último para o
    /// primeiro, cada um acha a árvore que deixou e a aba volta inteira; na
    /// ordem contrária, o primeiro não a acha mais e vira aba nova, e o
    /// segundo volta ao lugar dele.
    #[test]
    fn put_back_of_two_in_a_row_restores_each() {
        let three = |l: &mut Layout| {
            let (s, p0) = one(l);
            let a = l.locate_pty(p0).unwrap().2;
            let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
            let c = l.split_pane(b, SplitKind::V, pty()).unwrap();
            (s, b, c)
        };
        let mut l = Layout::default();
        let (s, b, c) = three(&mut l);
        let whole = l.session(s).unwrap().tabs[0].root.clone();
        let (_, first) = l.take_pane(b).unwrap();
        let (_, second) = l.take_pane(c).unwrap();
        l.put_back(second).unwrap();
        l.put_back(first).unwrap();
        assert_eq!(l.session(s).unwrap().tabs.len(), 1);
        assert_eq!(l.session(s).unwrap().tabs[0].root, whole);

        let mut l = Layout::default();
        let (s, b, c) = three(&mut l);
        let (pb, first) = l.take_pane(b).unwrap();
        let (_, second) = l.take_pane(c).unwrap();
        l.put_back(first).unwrap();
        l.put_back(second).unwrap();
        let session = l.session(s).unwrap();
        assert_eq!(session.tabs.len(), 2, "o primeiro achou a árvore mudada");
        assert_eq!(session.tabs[1].ptys(), pb);
        assert!(session.tabs[0].root.as_ref().unwrap().contains(c));
    }

    /// Recolocar um PTY que já tem pane é recusa, e nada muda.
    #[test]
    fn put_back_refuses_a_pty_already_on_screen() {
        let mut l = Layout::default();
        let (s, p0) = one(&mut l);
        let a = l.locate_pty(p0).unwrap().2;
        let b = l.split_pane(a, SplitKind::V, pty()).unwrap();
        let (ptys, hole) = l.take_pane(b).unwrap();
        l.create_tab(ptys[0], Some(s)).unwrap();
        let snapshot = l.clone();
        assert!(matches!(
            l.put_back(hole),
            Err(RegistryError::PtyAlreadyBound(_))
        ));
        assert_eq!(l, snapshot);
    }
}
