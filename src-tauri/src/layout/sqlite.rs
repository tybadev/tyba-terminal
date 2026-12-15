//! O [`Storage`] do registro sobre o SQLite de sempre (`tyba.db`): as mesmas
//! tabelas de layout e as mesmas chaves de configuração, no mesmo formato. O
//! arquivo próprio do registro só entra quando ele for para o daemon (S2).
//!
//! O que chega aqui já vem redigido pelo [`tyba_registry::Registry`] (nome de
//! workspace e título de aba).

use std::collections::HashSet;
use std::sync::Arc;

use tyba_registry::{Layout, Storage, StorageError};
use uuid::Uuid;

use super::{
    arrange, content_view_session, rows_to_workspaces, side_view_session, view, workspaces_to_rows,
    KEY_ACTIVE_WORKSPACE, KEY_ZOOMED_PANES,
};
use crate::session::store::{Store, StoreError};
use crate::session::SessionId;

pub(super) struct SqliteStorage {
    store: Arc<Store>,
}

impl SqliteStorage {
    pub(super) fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
}

fn other(e: StoreError) -> StorageError {
    StorageError::Other(e.to_string())
}

impl Storage for SqliteStorage {
    /// O layout salvo, com as migrações de linha do app e sem poda: todo
    /// processo citado conta como vivo. O boot do app não passa por aqui (ele
    /// poda o que não voltou e remapeia o que reabriu, em `load_remapped`);
    /// é a leitura que a cópia para o registro do daemon vai usar (S2).
    fn load(&self) -> Result<Option<Layout>, StorageError> {
        let rows = self.store.load_layout().map_err(other)?;
        if rows.workspaces.is_empty() {
            return Ok(None);
        }
        let mut cited: HashSet<SessionId> = rows
            .panes
            .iter()
            .filter_map(|p| p.session_id.as_deref())
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect();
        cited.extend(
            rows.tabs
                .iter()
                .filter_map(|t| t.view.as_deref().and_then(content_view_session)),
        );
        cited.extend(
            rows.workspaces
                .iter()
                .filter_map(|w| w.side_view.as_deref().and_then(side_view_session)),
        );
        let mut workspaces = rows_to_workspaces(&rows, &cited);
        // O zoom mora fora das linhas (gate da S1b: a cópia para o registro
        // do daemon não pode perdê-lo).
        let zoom = self.store.get_setting(KEY_ZOOMED_PANES).map_err(other)?;
        arrange::restore_zoom(&mut workspaces, zoom.as_deref());
        let mut layout = Layout {
            sessions: workspaces.into_iter().map(|w| view::session(w).0).collect(),
            active_session: self
                .store
                .get_setting(KEY_ACTIVE_WORKSPACE)
                .map_err(other)?
                .and_then(|s| Uuid::parse_str(&s).ok()),
        };
        layout.repair_refs();
        Ok(Some(layout))
    }

    fn save(&self, layout: &Layout) -> Result<(), StorageError> {
        let views: Vec<_> = layout
            .sessions
            .iter()
            .map(|s| view::workspace(s, Default::default()))
            .collect();
        self.store
            .save_layout(&workspaces_to_rows(&views))
            .map_err(other)?;
        self.store
            .set_setting(
                KEY_ACTIVE_WORKSPACE,
                &layout
                    .active_session
                    .map(|id| id.to_string())
                    .unwrap_or_default(),
            )
            .map_err(other)?;
        self.store
            .set_setting(KEY_ZOOMED_PANES, &arrange::zoomed_panes_json(layout))
            .map_err(other)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_layout_loads_back_without_pruning() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let storage = SqliteStorage::new(Arc::clone(&store));
        assert!(storage.load().unwrap().is_none());
        let mut layout = Layout::default();
        let pty = Uuid::new_v4();
        let s = layout
            .create_session("dev", None, pty, Default::default())
            .unwrap();
        let pane = layout.locate_pty(pty).unwrap().2;
        layout
            .split_pane(pane, tyba_registry::SplitKind::H, Uuid::new_v4())
            .unwrap();
        layout.create_tab(Uuid::new_v4(), Some(s)).unwrap();
        storage.save(&layout).unwrap();
        let mut loaded = storage.load().unwrap().unwrap();
        // O histórico de abas é memória de uso: não vai para o disco.
        layout.sessions[0].history.clear();
        loaded.sessions[0].history.clear();
        assert_eq!(loaded, layout);
    }

    /// O zoom mora numa chave à parte e volta no `load` (o que a cópia para
    /// o registro do daemon lê).
    #[test]
    fn the_zoom_loads_back() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let storage = SqliteStorage::new(Arc::clone(&store));
        let mut layout = Layout::default();
        let pty = Uuid::new_v4();
        layout
            .create_session("dev", None, pty, Default::default())
            .unwrap();
        let pane = layout.locate_pty(pty).unwrap().2;
        let right = layout
            .split_pane(pane, tyba_registry::SplitKind::H, Uuid::new_v4())
            .unwrap();
        let tab = layout.sessions[0].tabs[0].id;
        layout.set_zoom(tab, Some(right)).unwrap();
        storage.save(&layout).unwrap();
        let loaded = storage.load().unwrap().unwrap();
        assert_eq!(loaded.sessions[0].tabs[0].zoomed, Some(right));
    }
}
