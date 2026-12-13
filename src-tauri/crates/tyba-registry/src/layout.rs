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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    #[default]
    User,
    Docker,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default)]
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
}
