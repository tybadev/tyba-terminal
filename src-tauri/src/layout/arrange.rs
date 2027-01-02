//! Arrumar panes sem fechar nada (recomendação 2 do Rex, 2026-12-05): zoom,
//! troca, mover para junto de outro, foco por direção e voltar ao foco
//! anterior. Só a árvore muda; a sessão (o processo) de cada pane segue a
//! mesma, e o id do pane anda junto com ela.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use tyba_registry::{Layout, Side};
use uuid::Uuid;

use super::{
    drop_stale_diff_views, view, Extras, LayoutError, LayoutManager, PaneId, PaneNode, SplitKind,
    TabId, Workspace,
};

/// Quantos focos antigos o "voltar" lembra.
const FOCUS_HISTORY: usize = 32;
/// Folga de arredondamento na geometria (frações da aba).
const EPS: f64 = 1e-6;

/// Lado (do `move`) e direção (do foco).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "left" => Some(Direction::Left),
            "right" => Some(Direction::Right),
            "up" => Some(Direction::Up),
            "down" => Some(Direction::Down),
            _ => None,
        }
    }

    /// O lado do `move` no registro.
    fn side(self) -> Side {
        match self {
            Direction::Left => Side::Left,
            Direction::Right => Side::Right,
            Direction::Up => Side::Up,
            Direction::Down => Side::Down,
        }
    }
}

/// Um retângulo em frações da aba (0..1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

const WHOLE: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1.0,
    h: 1.0,
};

impl PaneNode {
    fn is_leaf(&self, pane: PaneId) -> bool {
        self.leaf_node(pane).is_some()
    }

    fn leaf_node(&self, pane: PaneId) -> Option<&PaneNode> {
        match self {
            PaneNode::Leaf { id, .. } if *id == pane => Some(self),
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => {
                first.leaf_node(pane).or_else(|| second.leaf_node(pane))
            }
        }
    }

    /// A geometria de cada folha, em frações da aba. `V` é lado a lado.
    pub(crate) fn rects(&self, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            PaneNode::Leaf { id, .. } => out.push((*id, area)),
            PaneNode::Split {
                split,
                ratio,
                first,
                second,
                ..
            } => {
                let (a, b) = match split {
                    SplitKind::V => {
                        let w = area.w * ratio;
                        (
                            Rect { w, ..area },
                            Rect {
                                x: area.x + w,
                                w: area.w - w,
                                ..area
                            },
                        )
                    }
                    SplitKind::H => {
                        let h = area.h * ratio;
                        (
                            Rect { h, ..area },
                            Rect {
                                y: area.y + h,
                                h: area.h - h,
                                ..area
                            },
                        )
                    }
                };
                first.rects(a, out);
                second.rects(b, out);
            }
        }
    }
}

/// A geometria das folhas de uma árvore do registro.
fn tab_rects(root: Option<&tyba_registry::PaneNode>) -> Vec<(PaneId, Rect)> {
    let mut rects = Vec::new();
    if let Some(root) = root {
        view::pane(root).rects(WHOLE, &mut rects);
    }
    rects
}

/// O foco saiu de `previous` para `now`: `previous` vai para o fim do
/// histórico (sem repetir).
fn record_focus(extras: &mut Extras, previous: Option<PaneId>, now: PaneId) {
    let Some(previous) = previous.filter(|p| *p != now) else {
        return;
    };
    extras.focus_history.retain(|p| *p != previous);
    extras.focus_history.push(previous);
    let excess = extras.focus_history.len().saturating_sub(FOCUS_HISTORY);
    extras.focus_history.drain(..excess);
}

/// As folhas da aba, em ordem estável (para comparar conjuntos).
fn tab_leaves(root: Option<&tyba_registry::PaneNode>) -> Vec<PaneId> {
    let mut ids: Vec<PaneId> = tab_rects(root).into_iter().map(|(id, _)| id).collect();
    ids.sort();
    ids
}

/// Zoom só vale no pane ativo de uma aba que tem split e cujas folhas são as
/// mesmas do momento do zoom. Qualquer outro caso desfaz: foco foi para
/// outro pane, pane fechou, saiu ou CHEGOU (move, swap entre abas, visor de
/// agente). Um pane novo nunca fica escondido atrás do zoom.
pub(super) fn normalize_zoom(layout: &mut Layout, extras: &mut Extras) {
    let mut kept = HashMap::new();
    for tab in layout.sessions.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        let keep = match (tab.zoomed, &tab.root) {
            (Some(pane), Some(root @ tyba_registry::PaneNode::Split { .. })) => {
                tab.active_pane == Some(pane)
                    && root.is_leaf(pane)
                    && extras.zoom_leaves.get(&tab.id) == Some(&tab_leaves(Some(root)))
            }
            _ => false,
        };
        if keep {
            kept.insert(tab.id, tab_leaves(tab.root.as_ref()));
        } else {
            tab.zoomed = None;
        }
    }
    extras.zoom_leaves = kept;
}

/// Guarda as folhas de cada aba que está com zoom (zoom novo, ou o que voltou
/// do disco).
pub(super) fn remember_zoom_leaves(layout: &Layout, extras: &mut Extras) {
    extras.zoom_leaves = layout
        .sessions
        .iter()
        .flat_map(|w| w.tabs.iter())
        .filter(|t| t.zoomed.is_some())
        .map(|t| (t.id, tab_leaves(t.root.as_ref())))
        .collect();
}

/// Registra no histórico do "voltar" toda troca de foco desde a última
/// mutação, venha de onde vier (clique, split, fechar, trocar de aba,
/// swap, move), e tira dele o pane que já não existe.
pub(super) fn track_focus(layout: &Layout, extras: &mut Extras) {
    let now = layout.focused_pane();
    if now != extras.last_focused {
        if let Some(now) = now {
            record_focus(extras, extras.last_focused, now);
        }
        extras.last_focused = now;
    }
    extras
        .focus_history
        .retain(|p| locate(layout, *p).is_some());
}

/// Fecha `pane` com `close`. Se ele era o ativo da aba, o ativo passa a ser
/// o último da MESMA aba que teve o foco antes dele; sem histórico (app
/// reaberto, aba desfeita), o vizinho no split. Aba e workspace ativos não
/// mudam por causa disto.
pub(super) fn close_to_previous<R>(
    layout: &mut Layout,
    extras: &Extras,
    pane: PaneId,
    close: impl FnOnce(&mut Layout) -> Result<R, tyba_registry::RegistryError>,
) -> Result<R, LayoutError> {
    let heir = locate(layout, pane).and_then(|(wi, ti)| {
        let tab = &layout.sessions[wi].tabs[ti];
        let root = tab.root.as_ref()?;
        if tab.active_pane != Some(pane) {
            return None;
        }
        let mut used = extras.focus_history.iter().rev().copied();
        used.find(|p| *p != pane && root.is_leaf(*p))
            .or_else(|| root.close_hint(pane).map(|(_, neighbor)| neighbor))
    });
    let out = close(layout)?;
    if let Some((heir, (wi, ti))) = heir.and_then(|h| Some((h, locate(layout, h)?))) {
        layout.sessions[wi].tabs[ti].active_pane = Some(heir);
    }
    Ok(out)
}

/// O que o storage grava: `{ <tab>: <pane> }` das abas com zoom.
pub(super) fn zoomed_panes_json(layout: &Layout) -> String {
    let saved: HashMap<String, String> = layout
        .sessions
        .iter()
        .flat_map(|w| w.tabs.iter())
        .filter_map(|t| Some((t.id.to_string(), t.zoomed?.to_string())))
        .collect();
    serde_json::to_string(&saved).unwrap_or_default()
}

/// Volta o zoom salvo, só onde ainda faz sentido (o pane segue na aba e é o
/// ativo dela).
pub(super) fn restore_zoom(workspaces: &mut [Workspace], saved: Option<&str>) {
    let Some(saved) = saved.and_then(|s| serde_json::from_str::<HashMap<String, String>>(s).ok())
    else {
        return;
    };
    for tab in workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        let Some(pane) = saved
            .get(&tab.id.to_string())
            .and_then(|p| Uuid::parse_str(p).ok())
        else {
            continue;
        };
        let fits = matches!(&tab.root, Some(root @ PaneNode::Split { .. }) if root.is_leaf(pane));
        if fits && tab.active_pane == Some(pane) {
            tab.zoomed = Some(pane);
        }
    }
}

/// Onde está a folha `pane`: (workspace, aba).
fn locate(layout: &Layout, pane: PaneId) -> Option<(usize, usize)> {
    layout.sessions.iter().enumerate().find_map(|(wi, ws)| {
        ws.tabs
            .iter()
            .position(|t| t.root.as_ref().is_some_and(|r| r.is_leaf(pane)))
            .map(|ti| (wi, ti))
    })
}

/// Foca a folha `pane` (workspace, aba e pane). O histórico do foco é
/// registrado no fim da mutação ([`track_focus`]).
fn focus_leaf(layout: &mut Layout, pane: PaneId) -> Result<(), LayoutError> {
    locate(layout, pane).ok_or(LayoutError::PaneNotFound(pane))?;
    layout.focus_pane(pane)?;
    drop_stale_diff_views(layout);
    Ok(())
}

/// O pane com foco, ou por que não há: sem workspace ativo, ou a aba ativa
/// é de conteúdo (arquivo, diff…), não de terminal.
fn focused_or_why(layout: &Layout) -> Result<PaneId, LayoutError> {
    if let Some(pane) = layout.focused_pane() {
        return Ok(pane);
    }
    if layout.active_session.is_some() {
        Err(LayoutError::NotATerminalTab)
    } else {
        Err(LayoutError::NoActiveWorkspace)
    }
}

/// O vizinho de `from` na direção `dir`: o mais perto que encosta (ou fica
/// depois) daquele lado e se sobrepõe no outro eixo; empate vai para o que
/// mais se sobrepõe e, depois, para o de centro mais alinhado. Sem vizinho,
/// `None` (não dá a volta).
pub(crate) fn neighbor(rects: &[(PaneId, Rect)], from: PaneId, dir: Direction) -> Option<PaneId> {
    let (_, cur) = rects.iter().find(|(id, _)| *id == from)?;
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| a1.min(b1) - a0.max(b0);
    rects
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|(id, r)| {
            let (gap, shared, center) = match dir {
                Direction::Left => (
                    cur.x - (r.x + r.w),
                    overlap(cur.y, cur.y + cur.h, r.y, r.y + r.h),
                    ((cur.y + cur.h / 2.0) - (r.y + r.h / 2.0)).abs(),
                ),
                Direction::Right => (
                    r.x - (cur.x + cur.w),
                    overlap(cur.y, cur.y + cur.h, r.y, r.y + r.h),
                    ((cur.y + cur.h / 2.0) - (r.y + r.h / 2.0)).abs(),
                ),
                Direction::Up => (
                    cur.y - (r.y + r.h),
                    overlap(cur.x, cur.x + cur.w, r.x, r.x + r.w),
                    ((cur.x + cur.w / 2.0) - (r.x + r.w / 2.0)).abs(),
                ),
                Direction::Down => (
                    r.y - (cur.y + cur.h),
                    overlap(cur.x, cur.x + cur.w, r.x, r.x + r.w),
                    ((cur.x + cur.w / 2.0) - (r.x + r.w / 2.0)).abs(),
                ),
            };
            (gap >= -EPS && shared > EPS).then_some((*id, gap, shared, center))
        })
        .min_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then(b.2.total_cmp(&a.2))
                .then(a.3.total_cmp(&b.3))
        })
        .map(|(id, ..)| id)
}

impl LayoutManager {
    /// A sessão que o pane mostra (terminal ou visor de agente).
    pub fn session_of_pane(&self, pane: PaneId) -> Option<crate::session::SessionId> {
        self.read(|layout| {
            layout
                .sessions
                .iter()
                .flat_map(|w| w.tabs.iter())
                .find_map(|t| t.root.as_ref().and_then(|r| r.leaf_pty(pane)))
        })
    }

    /// Liga ou desliga o zoom do pane: ele passa a ocupar a aba inteira, os
    /// ratios guardados não mudam, e o foco vai para ele. Devolve se ficou
    /// com zoom. Pane sozinho na aba não tem o que maximizar: `NotASplit`.
    pub fn toggle_zoom(&self, pane: PaneId) -> Result<bool, LayoutError> {
        self.mutate(|layout, extras| {
            let (wi, ti) = locate(layout, pane).ok_or(LayoutError::PaneNotFound(pane))?;
            let tab = &mut layout.sessions[wi].tabs[ti];
            if !matches!(tab.root, Some(tyba_registry::PaneNode::Split { .. })) {
                return Err(LayoutError::NotASplit(pane));
            }
            let zoomed = tab.zoomed != Some(pane);
            tab.zoomed = zoomed.then_some(pane);
            let (tab_id, leaves) = (tab.id, tab_leaves(tab.root.as_ref()));
            if zoomed {
                extras.zoom_leaves.insert(tab_id, leaves);
            }
            focus_leaf(layout, pane)?;
            Ok(zoomed)
        })
    }

    /// Troca dois panes de lugar (até entre abas e workspaces). Cada um leva
    /// o próprio id e a sessão. O foco não muda: aba e workspace ativos
    /// ficam; na mesma aba o pane com foco segue com ele (agora no outro
    /// lugar); entre abas, o pane ativo de cada aba passa a ser o que chegou.
    pub fn swap_panes(&self, a: PaneId, b: PaneId) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            layout.swap_panes(a, b)?;
            drop_stale_diff_views(layout);
            Ok(())
        })
    }

    /// Leva o pane para o lado `side` de `anchor` (até em outra aba), com a
    /// sessão e o id de sempre. `share` é a parte (0.1–0.9) do split novo que
    /// o pane ocupa; sem ela, a fileira se reparte por igual, como no split.
    /// De onde ele saiu fecha como o ×: o split some e a fileira se reparte;
    /// aba vazia fecha. O foco segue o pane se estava nele.
    pub fn move_pane(
        &self,
        pane: PaneId,
        anchor: PaneId,
        side: Direction,
        share: Option<f64>,
    ) -> Result<(), LayoutError> {
        self.mutate(|layout, _| {
            layout.move_pane(pane, anchor, side.side(), share)?;
            drop_stale_diff_views(layout);
            Ok(())
        })
    }

    /// Troca o pane com o vizinho daquele lado na aba; o foco vai junto (ver
    /// [`Self::swap_panes`]). Sem lado (o item do menu), o primeiro vizinho
    /// em direita, baixo, esquerda, cima. `None` sem vizinho (nada muda).
    pub fn swap_with_neighbor(
        &self,
        pane: PaneId,
        dir: Option<Direction>,
    ) -> Result<Option<PaneId>, LayoutError> {
        let other = self.read(|layout| {
            let (wi, ti) = locate(layout, pane).ok_or(LayoutError::PaneNotFound(pane))?;
            let rects = tab_rects(layout.sessions[wi].tabs[ti].root.as_ref());
            let order = [
                Direction::Right,
                Direction::Down,
                Direction::Left,
                Direction::Up,
            ];
            let dirs: &[Direction] = match &dir {
                Some(d) => std::slice::from_ref(d),
                None => &order,
            };
            Ok::<_, LayoutError>(dirs.iter().find_map(|d| neighbor(&rects, pane, *d)))
        })?;
        let Some(other) = other else {
            return Ok(None);
        };
        self.swap_panes(pane, other)?;
        Ok(Some(other))
    }

    /// Leva o pane para outra aba: à direita do pane ativo dela, ou, sem
    /// aba, para uma aba nova só dele no mesmo workspace. As recusas são as
    /// do [`Self::move_pane`]; pane sozinho na aba não tem o que levar para
    /// uma aba nova (`NotASplit`), e aba de conteúdo não recebe pane.
    pub fn move_pane_to_tab(&self, pane: PaneId, tab: Option<TabId>) -> Result<(), LayoutError> {
        let Some(tab) = tab else {
            return self.mutate(|layout, _| {
                layout.move_pane_to_new_tab(pane)?;
                drop_stale_diff_views(layout);
                Ok(())
            });
        };
        let anchor = self.read(|layout| {
            let target = layout
                .sessions
                .iter()
                .flat_map(|w| w.tabs.iter())
                .find(|t| t.id == tab)
                .ok_or(LayoutError::TabNotFound(tab))?;
            let root = target.root.as_ref().ok_or(LayoutError::NotATerminalTab)?;
            Ok::<_, LayoutError>(
                target
                    .active_pane
                    .filter(|p| root.is_leaf(*p))
                    .unwrap_or_else(|| root.first_leaf()),
            )
        })?;
        self.move_pane(pane, anchor, Direction::Right, None)
    }

    /// Um pane que precisa do dono (pedido de aprovação, aviso de agente
    /// remoto) nunca fica escondido atrás do zoom: desfaz o zoom da aba que
    /// mostra a sessão quando o maximizado é outro pane. Devolve se mudou.
    pub fn reveal_session(&self, session: crate::session::SessionId) -> Result<bool, LayoutError> {
        self.mutate_saving_if(
            |layout, _| {
                let mut changed = false;
                for tab in layout.sessions.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
                    let (Some(root), Some(zoomed)) = (&tab.root, tab.zoomed) else {
                        continue;
                    };
                    if root.find_leaf_by_pty(session).is_some()
                        && root.leaf_pty(zoomed) != Some(session)
                    {
                        tab.zoomed = None;
                        changed = true;
                    }
                }
                Ok(changed)
            },
            |changed| *changed,
        )
    }

    /// Foca o vizinho do pane com foco na direção `dir`, pela geometria da
    /// aba. `None` quando não há ninguém daquele lado (nada muda).
    pub fn focus_direction(&self, dir: Direction) -> Result<Option<PaneId>, LayoutError> {
        self.mutate_saving_if(
            |layout, _| {
                let from = focused_or_why(layout)?;
                let (wi, ti) = locate(layout, from).ok_or(LayoutError::PaneNotFound(from))?;
                let rects = tab_rects(layout.sessions[wi].tabs[ti].root.as_ref());
                let Some(to) = neighbor(&rects, from, dir) else {
                    return Ok(None);
                };
                focus_leaf(layout, to)?;
                Ok(Some(to))
            },
            Option::is_some,
        )
    }

    /// Volta ao pane que tinha o foco antes (o que já fechou é pulado).
    /// Repetir alterna entre os dois, como o `last-pane` do tmux. `None`
    /// quando não há para onde voltar.
    pub fn focus_back(&self) -> Result<Option<PaneId>, LayoutError> {
        self.mutate_saving_if(
            |layout, extras| {
                let current = layout.focused_pane();
                while let Some(pane) = extras.focus_history.pop() {
                    if Some(pane) == current || locate(layout, pane).is_none() {
                        continue;
                    }
                    focus_leaf(layout, pane)?;
                    return Ok(Some(pane));
                }
                Ok(None)
            },
            Option::is_some,
        )
    }
}

#[cfg(test)]
mod tests;
