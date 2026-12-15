//! A forma de sempre do layout — a que a tela, a CLI e o `tyba events`
//! recebem (`workspaces`, `name`, folha com `session_id`) — montada a partir
//! do modelo do registro, e o caminho de volta (boot, launch config).
//!
//! O registro fala a língua da CLI (sessão → aba → pane, folha com `pty`); a
//! tela continua recebendo exatamente o JSON de antes.

use std::collections::HashMap;

use tyba_registry as reg;

use super::{screens, LayoutState, PaneNode, Tab, Workspace, WorkspaceId, WorkspaceKind};

pub(super) fn pane(node: &reg::PaneNode) -> PaneNode {
    match node {
        reg::PaneNode::Leaf { id, pty } => PaneNode::Leaf {
            id: *id,
            session_id: *pty,
        },
        reg::PaneNode::Split {
            id,
            split,
            ratio,
            first,
            second,
        } => PaneNode::Split {
            id: *id,
            split: *split,
            ratio: *ratio,
            first: Box::new(pane(first)),
            second: Box::new(pane(second)),
        },
    }
}

fn pane_back(node: PaneNode) -> reg::PaneNode {
    match node {
        PaneNode::Leaf { id, session_id } => reg::PaneNode::Leaf {
            id,
            pty: session_id,
        },
        PaneNode::Split {
            id,
            split,
            ratio,
            first,
            second,
        } => reg::PaneNode::Split {
            id,
            split,
            ratio,
            first: Box::new(pane_back(*first)),
            second: Box::new(pane_back(*second)),
        },
    }
}

pub(super) fn tab(t: &reg::Tab) -> Tab {
    Tab {
        id: t.id,
        title: t.title.clone(),
        view: t.view.clone(),
        active_pane: t.active_pane,
        root: t.root.as_ref().map(pane),
        zoomed: t.zoomed,
        created_at: t.created_at,
    }
}

fn tab_back(t: Tab) -> reg::Tab {
    reg::Tab {
        id: t.id,
        title: t.title,
        view: t.view,
        active_pane: t.active_pane,
        root: t.root.map(pane_back),
        zoomed: t.zoomed,
        created_at: t.created_at,
    }
}

pub(super) fn workspace(s: &reg::Session, screens: screens::Screens) -> Workspace {
    Workspace {
        id: s.id,
        name: s.label.clone(),
        name_locked: s.label_locked,
        repo_root: s.repo_root.clone(),
        color: s.color.clone(),
        group: s.group.clone(),
        kind: match s.kind {
            reg::SessionKind::User => WorkspaceKind::User,
            reg::SessionKind::Docker => WorkspaceKind::Docker,
        },
        launch_config_id: s.launch_config_id,
        active_tab: s.active_tab,
        tabs: s.tabs.iter().map(tab).collect(),
        side_view: s.side_view.clone(),
        side_ratio: s.side_ratio,
        side_expanded: s.side_expanded,
        history: s.history.clone(),
        screens,
        created_at: s.created_at,
    }
}

/// O workspace vira sessão do registro; as telas cheias (só do app) voltam à
/// parte.
pub(super) fn session(w: Workspace) -> (reg::Session, screens::Screens) {
    let session = reg::Session {
        id: w.id,
        label: w.name,
        label_locked: w.name_locked,
        repo_root: w.repo_root,
        color: w.color,
        group: w.group,
        kind: match w.kind {
            WorkspaceKind::User => reg::SessionKind::User,
            WorkspaceKind::Docker => reg::SessionKind::Docker,
        },
        launch_config_id: w.launch_config_id,
        active_tab: w.active_tab,
        tabs: w.tabs.into_iter().map(tab_back).collect(),
        side_view: w.side_view,
        side_ratio: w.side_ratio,
        side_expanded: w.side_expanded,
        history: w.history,
        created_at: w.created_at,
    };
    (session, w.screens)
}

pub(super) fn state(
    layout: &reg::Layout,
    screens: &HashMap<WorkspaceId, screens::Screens>,
) -> LayoutState {
    LayoutState {
        workspaces: layout
            .sessions
            .iter()
            .map(|s| workspace(s, screens.get(&s.id).cloned().unwrap_or_default()))
            .collect(),
        active_workspace: layout.active_session,
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    /// Ida e volta não perde nada: o modelo do registro e a forma da tela
    /// guardam os mesmos campos.
    #[test]
    fn session_round_trips_through_the_view() {
        let mut layout = reg::Layout::default();
        let pty = Uuid::new_v4();
        let id = layout
            .create_session(
                "dev",
                Some("/repo".into()),
                pty,
                reg::Tag {
                    lock_label: true,
                    color: Some("blue".into()),
                    group: Some("work".into()),
                },
            )
            .unwrap();
        let pane = layout.locate_pty(pty).unwrap().2;
        layout
            .split_pane(pane, reg::SplitKind::V, Uuid::new_v4())
            .unwrap();
        layout.create_tab(Uuid::new_v4(), Some(id)).unwrap();
        layout.sessions[0].tabs[0].title = Some("build".into());
        layout.sessions[0].side_view = Some("files:x".into());
        let original = layout.sessions[0].clone();
        let view = workspace(&original, screens::Screens::default());
        assert_eq!(view.name, "dev");
        assert!(matches!(view.tabs[0].root, Some(PaneNode::Split { .. })));
        let (back, _) = session(view);
        assert_eq!(back, original);
    }

    #[test]
    fn leaf_keeps_the_session_id_shape_on_the_wire() {
        let pty = Uuid::new_v4();
        let leaf = reg::PaneNode::leaf(pty);
        let json = serde_json::to_value(pane(&leaf)).unwrap();
        assert_eq!(json["type"], "leaf");
        assert_eq!(json["session_id"], pty.to_string());
        assert!(json.get("pty").is_none());
    }
}
