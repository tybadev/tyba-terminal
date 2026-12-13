//! As mutações do registro como dado (S2): a mesma API pelo socket do
//! daemon (macOS e Linux) e dentro do app (Windows). Cada [`Change`] é uma
//! operação do [`Layout`]; o [`Outcome`] devolve só ids, nunca texto.
//!
//! O que é opaco para o registro (`view`, `side_view`, zoom) não tem
//! mutação própria aqui: o app o grava pelo [`crate::Registry::replace`].

use serde::{Deserialize, Serialize};

use crate::layout::{Layout, Side, Tag};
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
        })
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
