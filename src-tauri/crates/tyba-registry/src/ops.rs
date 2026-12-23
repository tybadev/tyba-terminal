//! As mutações do registro como dado (S2): a mesma API pelo socket do
//! daemon (macOS e Linux) e dentro do app (Windows). Cada [`Change`] é uma
//! operação do [`Layout`]; o [`Outcome`] devolve só ids, nunca texto.
//!
//! O que é opaco para o registro (`view`, `side_view`, zoom) tem mutação
//! própria ([`Change::SetSidePanel`], [`Change::SetZoom`], as abas de tela):
//! o app não precisa trocar o layout inteiro para isso.
//!
//! Texto acima do teto do campo (`MAX_*_BYTES` em [`crate::layout`]) é
//! recusado antes de mexer em qualquer coisa.

use serde::{Deserialize, Serialize};

use crate::layout::{
    check_len, Layout, Side, Tag, MAX_COLOR_BYTES, MAX_GROUP_BYTES, MAX_LABEL_BYTES,
    MAX_PATH_BYTES, MAX_VIEW_BYTES,
};
use crate::tree::SplitKind;
use crate::{PaneId, PtyId, RegistryError, SessionId, TabId};

/// Listar é o snapshot; o resto é criar, renomear, mover e fechar sessão,
/// aba e pane (ADR de 2026-12-12, "Consequências").
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    CreateSession {
        label: String,
        #[serde(default)]
        repo_root: Option<String>,
        pty: PtyId,
        #[serde(default)]
        lock_label: bool,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        group: Option<String>,
    },
    CloseSession {
        session: SessionId,
    },
    RenameSession {
        session: SessionId,
        label: String,
    },
    SetSessionColor {
        session: SessionId,
        #[serde(default)]
        color: Option<String>,
    },
    SetSessionGroup {
        session: SessionId,
        #[serde(default)]
        group: Option<String>,
    },
    ActivateSession {
        session: SessionId,
    },
    /// Leva a sessão para antes de `anchor` (depois, com `after`).
    MoveSession {
        session: SessionId,
        anchor: SessionId,
        #[serde(default)]
        after: bool,
    },
    CreateTab {
        pty: PtyId,
        #[serde(default)]
        session: Option<SessionId>,
    },
    CloseTab {
        tab: TabId,
    },
    ActivateTab {
        tab: TabId,
    },
    MoveTab {
        tab: TabId,
        to: usize,
    },
    SplitPane {
        pane: PaneId,
        split: SplitKind,
        pty: PtyId,
    },
    ClosePane {
        pane: PaneId,
    },
    FocusPane {
        pane: PaneId,
    },
    MovePane {
        pane: PaneId,
        anchor: PaneId,
        side: Side,
        #[serde(default)]
        share: Option<f64>,
    },
    MovePaneToNewTab {
        pane: PaneId,
    },
    SwapPanes {
        a: PaneId,
        b: PaneId,
    },
    SetSplitRatio {
        split: PaneId,
        ratio: f64,
    },
    ReplacePty {
        old: PtyId,
        new: PtyId,
    },
    /// O pane passa a ocupar `share` do split em volta dele.
    SetPaneShare {
        pane: PaneId,
        share: f64,
    },
    /// Volta para a aba usada antes da atual na sessão ativa. Devolve
    /// `Tab` com a aba que ficou ativa, ou `Done` se não havia para onde.
    BackTab,
    /// Abre (ou foca) a aba de tela `view` na sessão dada ou na ativa.
    OpenContentTab {
        #[serde(default)]
        session: Option<SessionId>,
        view: String,
    },
    /// Abre (ou foca) a página `view` numa sessão própria de rótulo `label`.
    OpenViewSession {
        label: String,
        view: String,
    },
    /// O painel ao lado da coluna de abas: tela opaca, proporção, expandido.
    SetSidePanel {
        session: SessionId,
        #[serde(default)]
        side_view: Option<String>,
        side_ratio: f64,
        side_expanded: bool,
    },
    /// Maximiza um pane da aba (`None` desfaz).
    SetZoom {
        tab: TabId,
        #[serde(default)]
        pane: Option<PaneId>,
    },
}

/// O `Debug` só diz qual mutação: rótulo, pasta, cor e grupo podem trazer
/// segredo (princípio 10) e nunca caem num log.
impl std::fmt::Debug for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("change").and_then(|c| c.as_str()).map(String::from))
            .unwrap_or_default();
        write!(f, "Change::{name}(..)")
    }
}

/// O que a mutação devolve: só ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Done,
    Session {
        id: SessionId,
    },
    Tab {
        id: TabId,
    },
    Pane {
        id: PaneId,
    },
    /// Os PTYs que estavam no que fechou: quem mata os processos é o app.
    Closed {
        ptys: Vec<PtyId>,
    },
}

impl Layout {
    /// Aplica `change`. Com erro, o layout pode ter mudado pela metade: quem
    /// chama trabalha numa cópia (o [`crate::Registry`] já faz isso).
    pub fn apply(&mut self, change: Change) -> Result<Outcome, RegistryError> {
        change.check_lengths()?;
        Ok(match change {
            Change::CreateSession {
                label,
                repo_root,
                pty,
                lock_label,
                color,
                group,
            } => Outcome::Session {
                id: self.create_session(
                    &label,
                    repo_root,
                    pty,
                    Tag {
                        lock_label,
                        color,
                        group,
                    },
                )?,
            },
            Change::CloseSession { session } => Outcome::Closed {
                ptys: self.close_session(session)?,
            },
            Change::RenameSession { session, label } => {
                self.rename_session(session, &label)?;
                Outcome::Done
            }
            Change::SetSessionColor { session, color } => {
                self.set_session_color(session, color)?;
                Outcome::Done
            }
            Change::SetSessionGroup { session, group } => {
                self.set_session_group(session, group)?;
                Outcome::Done
            }
            Change::ActivateSession { session } => {
                self.activate_session(session)?;
                Outcome::Done
            }
            Change::MoveSession {
                session,
                anchor,
                after,
            } => {
                self.move_session(session, anchor, after)?;
                Outcome::Done
            }
            Change::CreateTab { pty, session } => Outcome::Tab {
                id: self.create_tab(pty, session)?,
            },
            Change::CloseTab { tab } => Outcome::Closed {
                ptys: self.close_tab(tab)?,
            },
            Change::ActivateTab { tab } => {
                self.activate_tab(tab)?;
                Outcome::Done
            }
            Change::MoveTab { tab, to } => {
                self.move_tab(tab, to)?;
                Outcome::Done
            }
            Change::SplitPane { pane, split, pty } => Outcome::Pane {
                id: self.split_pane(pane, split, pty)?,
            },
            Change::ClosePane { pane } => Outcome::Closed {
                ptys: self.close_pane(pane)?,
            },
            Change::FocusPane { pane } => {
                self.focus_pane(pane)?;
                Outcome::Done
            }
            Change::MovePane {
                pane,
                anchor,
                side,
                share,
            } => {
                self.move_pane(pane, anchor, side, share)?;
                Outcome::Done
            }
            Change::MovePaneToNewTab { pane } => Outcome::Tab {
                id: self.move_pane_to_new_tab(pane)?,
            },
            Change::SwapPanes { a, b } => {
                self.swap_panes(a, b)?;
                Outcome::Done
            }
            Change::SetSplitRatio { split, ratio } => {
                self.set_split_ratio(split, ratio)?;
                Outcome::Done
            }
            Change::ReplacePty { old, new } => Outcome::Pane {
                id: self.replace_pty(old, new)?,
            },
            Change::SetPaneShare { pane, share } => {
                self.set_pane_share(pane, share)?;
                Outcome::Done
            }
            Change::BackTab => match self.back_tab()? {
                true => {
                    let active = self
                        .active_session
                        .and_then(|id| self.session(id))
                        .and_then(|s| s.active_tab);
                    match active {
                        Some(id) => Outcome::Tab { id },
                        None => Outcome::Done,
                    }
                }
                false => Outcome::Done,
            },
            Change::OpenContentTab { session, view } => Outcome::Tab {
                id: self.open_content_tab(session, &view)?,
            },
            Change::OpenViewSession { label, view } => Outcome::Session {
                id: self.open_view_session(&label, &view),
            },
            Change::SetSidePanel {
                session,
                side_view,
                side_ratio,
                side_expanded,
            } => {
                self.set_side_panel(session, side_view, side_ratio, side_expanded)?;
                Outcome::Done
            }
            Change::SetZoom { tab, pane } => {
                self.set_zoom(tab, pane)?;
                Outcome::Done
            }
        })
    }
}

impl Change {
    /// Cada texto no teto do campo dele.
    fn check_lengths(&self) -> Result<(), RegistryError> {
        match self {
            Change::CreateSession {
                label,
                repo_root,
                color,
                group,
                ..
            } => {
                check_len("label", Some(label), MAX_LABEL_BYTES)?;
                check_len("repo_root", repo_root.as_deref(), MAX_PATH_BYTES)?;
                check_len("color", color.as_deref(), MAX_COLOR_BYTES)?;
                check_len("group", group.as_deref(), MAX_GROUP_BYTES)
            }
            Change::RenameSession { label, .. } => check_len("label", Some(label), MAX_LABEL_BYTES),
            Change::SetSessionColor { color, .. } => {
                check_len("color", color.as_deref(), MAX_COLOR_BYTES)
            }
            Change::SetSessionGroup { group, .. } => {
                check_len("group", group.as_deref(), MAX_GROUP_BYTES)
            }
            Change::OpenContentTab { view, .. } => check_len("view", Some(view), MAX_VIEW_BYTES),
            Change::OpenViewSession { label, view } => {
                check_len("label", Some(label), MAX_LABEL_BYTES)?;
                check_len("view", Some(view), MAX_VIEW_BYTES)
            }
            Change::SetSidePanel { side_view, .. } => {
                check_len("side_view", side_view.as_deref(), MAX_VIEW_BYTES)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn changes_round_trip_and_apply_like_the_methods() {
        let mut l = Layout::default();
        let p0 = Uuid::new_v4();
        let wire = serde_json::to_string(&Change::CreateSession {
            label: "dev".into(),
            repo_root: Some("/tmp/x".into()),
            pty: p0,
            lock_label: true,
            color: None,
            group: None,
        })
        .unwrap();
        let change: Change = serde_json::from_str(&wire).unwrap();
        let Outcome::Session { id: s } = l.apply(change).unwrap() else {
            panic!("sessão");
        };
        assert!(l.sessions[0].label_locked);
        let (_, _, pane) = l.locate_pty(p0).unwrap();
        let p1 = Uuid::new_v4();
        let Outcome::Pane { id: pane1 } = l
            .apply(Change::SplitPane {
                pane,
                split: SplitKind::V,
                pty: p1,
            })
            .unwrap()
        else {
            panic!("pane");
        };
        assert_eq!(l.locate_pty(p1).map(|x| x.2), Some(pane1));
        assert_eq!(
            l.apply(Change::ClosePane { pane: pane1 }).unwrap(),
            Outcome::Closed { ptys: vec![p1] }
        );
        assert_eq!(
            l.apply(Change::CloseSession { session: s }).unwrap(),
            Outcome::Closed { ptys: vec![p0] }
        );
        assert!(matches!(
            l.apply(Change::CloseTab {
                tab: Uuid::new_v4()
            }),
            Err(RegistryError::TabNotFound(_))
        ));
    }

    /// Campo a mais é recusado: um cliente que manda o que o registro não
    /// conhece descobre na hora, em vez de ver o campo sumir.
    #[test]
    fn unknown_fields_are_refused() {
        let json = format!(
            r#"{{"change":"close_tab","tab":"{}","extra":1}}"#,
            Uuid::new_v4()
        );
        assert!(serde_json::from_str::<Change>(&json).is_err());
    }

    /// As ops que o app usa sem trocar o layout inteiro: share do pane,
    /// voltar aba, abas e sessões de tela, painel lateral e zoom.
    #[test]
    fn the_frequent_app_ops_apply() {
        let mut l = Layout::default();
        let p0 = Uuid::new_v4();
        let Outcome::Session { id: s } = l
            .apply(Change::CreateSession {
                label: "dev".into(),
                repo_root: None,
                pty: p0,
                lock_label: false,
                color: None,
                group: None,
            })
            .unwrap()
        else {
            panic!("sessão");
        };
        let tab0 = l.sessions[0].tabs[0].id;
        let pane0 = l.locate_pty(p0).unwrap().2;
        let Outcome::Pane { id: pane1 } = l
            .apply(Change::SplitPane {
                pane: pane0,
                split: SplitKind::V,
                pty: Uuid::new_v4(),
            })
            .unwrap()
        else {
            panic!("pane");
        };
        l.apply(Change::SetPaneShare {
            pane: pane1,
            share: 0.3,
        })
        .unwrap();
        l.apply(Change::SetZoom {
            tab: tab0,
            pane: Some(pane0),
        })
        .unwrap();
        assert_eq!(l.sessions[0].tabs[0].zoomed, Some(pane0));
        assert_eq!(l.sessions[0].tabs[0].active_pane, Some(pane0));
        l.apply(Change::SetZoom {
            tab: tab0,
            pane: None,
        })
        .unwrap();
        assert_eq!(l.sessions[0].tabs[0].zoomed, None);

        let Outcome::Tab { id: view_tab } = l
            .apply(Change::OpenContentTab {
                session: Some(s),
                view: "git:abc".into(),
            })
            .unwrap()
        else {
            panic!("aba");
        };
        assert_eq!(l.sessions[0].active_tab, Some(view_tab));
        assert_eq!(l.apply(Change::BackTab).unwrap(), Outcome::Tab { id: tab0 });
        assert_eq!(l.apply(Change::BackTab).unwrap(), Outcome::Done);

        l.apply(Change::SetSidePanel {
            session: s,
            side_view: Some("diff".into()),
            side_ratio: 0.7,
            side_expanded: true,
        })
        .unwrap();
        assert_eq!(l.sessions[0].side_view.as_deref(), Some("diff"));
        assert_eq!(l.sessions[0].side_ratio, 0.7);
        assert!(l.sessions[0].side_expanded);

        let Outcome::Session { id: settings } = l
            .apply(Change::OpenViewSession {
                label: "Configurações".into(),
                view: "settings".into(),
            })
            .unwrap()
        else {
            panic!("sessão");
        };
        assert_eq!(l.active_session, Some(settings));
        let wire = r#"{"change":"back_tab"}"#;
        assert_eq!(
            serde_json::from_str::<Change>(wire).unwrap(),
            Change::BackTab
        );
    }

    /// Texto acima do teto do campo é recusado e nada muda.
    #[test]
    fn text_above_the_field_cap_is_refused() {
        let mut l = Layout::default();
        let long = "a://:x@".repeat(100);
        let err = l
            .apply(Change::CreateSession {
                label: long.clone(),
                repo_root: None,
                pty: Uuid::new_v4(),
                lock_label: false,
                color: None,
                group: None,
            })
            .unwrap_err();
        assert!(matches!(
            err,
            RegistryError::FieldTooLong {
                field: "label",
                max: crate::layout::MAX_LABEL_BYTES
            }
        ));
        assert!(l.sessions.is_empty());
        assert!(l
            .apply(Change::OpenViewSession {
                label: "ok".into(),
                view: "v".repeat(crate::layout::MAX_VIEW_BYTES + 1),
            })
            .is_err());
    }

    #[test]
    fn debug_shows_the_kind_never_the_text() {
        let change = Change::RenameSession {
            session: Uuid::new_v4(),
            label: "export sk-FAKE0000".into(),
        };
        let shown = format!("{change:?}");
        assert_eq!(shown, "Change::rename_session(..)");
    }
}
