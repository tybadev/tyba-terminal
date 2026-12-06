//! Arrumar panes sem fechar nada (recomendação 2 do Rex, 2026-12-05): zoom,
//! troca, mover para junto de outro, foco por direção e voltar ao foco
//! anterior. Só a árvore muda; a sessão (o processo) de cada pane segue a
//! mesma, e o id do pane anda junto com ela.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    drop_stale_diff_views, tab_index, Inner, LayoutError, LayoutManager, PaneId, PaneNode,
    SplitKind, Tab, TabId, Workspace, MAX_RATIO, MIN_RATIO,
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

    /// O split que põe um pane deste lado de outro: esquerda/direita é lado
    /// a lado (`V`), cima/baixo é empilhado (`H`).
    fn split(self) -> SplitKind {
        match self {
            Direction::Left | Direction::Right => SplitKind::V,
            Direction::Up | Direction::Down => SplitKind::H,
        }
    }

    /// O pane que chega fica no `first` do split novo?
    fn comes_first(self) -> bool {
        matches!(self, Direction::Left | Direction::Up)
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

impl PaneNode {
    fn is_leaf(&self, pane: PaneId) -> bool {
        self.leaf_node(pane).is_some()
    }

    fn leaf_node(&self, pane: PaneId) -> Option<&PaneNode> {
        match self {
            PaneNode::Leaf { id, .. } | PaneNode::AgentViewer { id, .. } if *id == pane => {
                Some(self)
            }
            PaneNode::Leaf { .. } | PaneNode::AgentViewer { .. } => None,
            PaneNode::Split { first, second, .. } => {
                first.leaf_node(pane).or_else(|| second.leaf_node(pane))
            }
        }
    }

    /// Troca a folha `pane` por `node`, no mesmo lugar.
    fn replace_leaf(&mut self, pane: PaneId, node: PaneNode) -> Result<(), PaneNode> {
        match self {
            PaneNode::Leaf { id, .. } | PaneNode::AgentViewer { id, .. } if *id == pane => {
                *self = node;
                Ok(())
            }
            PaneNode::Leaf { .. } | PaneNode::AgentViewer { .. } => Err(node),
            PaneNode::Split { first, second, .. } => match first.replace_leaf(pane, node) {
                Ok(()) => Ok(()),
                Err(node) => second.replace_leaf(pane, node),
            },
        }
    }

    /// A geometria de cada folha, em frações da aba. `V` é lado a lado.
    pub(crate) fn rects(&self, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            PaneNode::Leaf { id, .. } | PaneNode::AgentViewer { id, .. } => out.push((*id, area)),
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

/// O pane com o foco do app: workspace ativo → aba ativa → pane ativo.
pub(super) fn focused_pane(inner: &Inner) -> Option<PaneId> {
    let ws = inner
        .workspaces
        .iter()
        .find(|w| Some(w.id) == inner.active)?;
    let tab = ws.tabs.iter().find(|t| Some(t.id) == ws.active_tab)?;
    tab.root.as_ref()?;
    tab.active_pane
}

/// O foco saiu de `previous` para `now`: `previous` vai para o fim do
/// histórico (sem repetir).
pub(super) fn record_focus(inner: &mut Inner, previous: Option<PaneId>, now: PaneId) {
    let Some(previous) = previous.filter(|p| *p != now) else {
        return;
    };
    inner.focus_history.retain(|p| *p != previous);
    inner.focus_history.push(previous);
    let excess = inner.focus_history.len().saturating_sub(FOCUS_HISTORY);
    inner.focus_history.drain(..excess);
}

/// As folhas da aba, em ordem estável (para comparar conjuntos).
fn tab_leaves(root: Option<&PaneNode>) -> Vec<PaneId> {
    let mut rects = Vec::new();
    if let Some(root) = root {
        root.rects(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            &mut rects,
        );
    }
    let mut ids: Vec<PaneId> = rects.into_iter().map(|(id, _)| id).collect();
    ids.sort();
    ids
}

/// Zoom só vale no pane ativo de uma aba que tem split e cujas folhas são as
/// mesmas do momento do zoom. Qualquer outro caso desfaz: foco foi para
/// outro pane, pane fechou, saiu ou CHEGOU (move, swap entre abas, visor de
/// agente). Um pane novo nunca fica escondido atrás do zoom.
pub(super) fn normalize_zoom(inner: &mut Inner) {
    let mut kept = std::collections::HashMap::new();
    for tab in inner.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        let keep = match (tab.zoomed, &tab.root) {
            (Some(pane), Some(root @ PaneNode::Split { .. })) => {
                tab.active_pane == Some(pane)
                    && root.is_leaf(pane)
                    && inner.zoom_leaves.get(&tab.id) == Some(&tab_leaves(Some(root)))
            }
            _ => false,
        };
        if keep {
            kept.insert(tab.id, tab_leaves(tab.root.as_ref()));
        } else {
            tab.zoomed = None;
        }
    }
    inner.zoom_leaves = kept;
}

/// Guarda as folhas de cada aba que está com zoom (zoom novo, ou o que voltou
/// do disco).
pub(super) fn remember_zoom_leaves(inner: &mut Inner) {
    inner.zoom_leaves = inner
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .filter(|t| t.zoomed.is_some())
        .map(|t| (t.id, tab_leaves(t.root.as_ref())))
        .collect();
}

/// Registra no histórico do "voltar" toda troca de foco desde a última
/// gravação, venha de onde vier (clique, split, fechar, trocar de aba,
/// swap, move).
pub(super) fn track_focus(inner: &mut Inner) {
    let now = focused_pane(inner);
    if now == inner.last_focused {
        return;
    }
    if let Some(now) = now {
        record_focus(inner, inner.last_focused, now);
    }
    inner.last_focused = now;
}

/// O que o `persist` grava: `{ <tab>: <pane> }` das abas com zoom.
pub(super) fn zoomed_panes_json(inner: &Inner) -> String {
    let saved: HashMap<String, String> = inner
        .workspaces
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
fn locate(inner: &Inner, pane: PaneId) -> Option<(usize, usize)> {
    inner.workspaces.iter().enumerate().find_map(|(wi, ws)| {
        ws.tabs
            .iter()
            .position(|t| t.root.as_ref().is_some_and(|r| r.is_leaf(pane)))
            .map(|ti| (wi, ti))
    })
}

/// Foca a folha `pane` (workspace, aba e pane). O histórico do foco é
/// registrado no `persist` ([`track_focus`]).
fn focus_locked(inner: &mut Inner, pane: PaneId) -> Result<(), LayoutError> {
    let (wi, ti) = locate(inner, pane).ok_or(LayoutError::PaneNotFound(pane))?;
    let ws = &mut inner.workspaces[wi];
    ws.tabs[ti].active_pane = Some(pane);
    let tab_id = ws.tabs[ti].id;
    ws.set_active_tab(tab_id);
    inner.active = Some(ws.id);
    drop_stale_diff_views(inner);
    Ok(())
}

/// O pane com foco, ou por que não há: sem workspace ativo, ou a aba ativa
/// é de conteúdo (arquivo, diff…), não de terminal.
fn focused_or_why(inner: &Inner) -> Result<PaneId, LayoutError> {
    if let Some(pane) = focused_pane(inner) {
        return Ok(pane);
    }
    if inner.active.is_some() {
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
        self.inner
            .read()
            .workspaces
            .iter()
            .flat_map(|w| w.tabs.iter())
            .find_map(|t| t.root.as_ref().and_then(|r| r.leaf_session(pane)))
    }

    /// Liga ou desliga o zoom do pane: ele passa a ocupar a aba inteira, os
    /// ratios guardados não mudam, e o foco vai para ele. Devolve se ficou
    /// com zoom. Pane sozinho na aba não tem o que maximizar: `NotASplit`.
    pub fn toggle_zoom(&self, pane: PaneId) -> Result<bool, LayoutError> {
        let mut inner = self.inner.write();
        let (wi, ti) = locate(&inner, pane).ok_or(LayoutError::PaneNotFound(pane))?;
        let tab = &mut inner.workspaces[wi].tabs[ti];
        if !matches!(tab.root, Some(PaneNode::Split { .. })) {
            return Err(LayoutError::NotASplit(pane));
        }
        let zoomed = tab.zoomed != Some(pane);
        tab.zoomed = zoomed.then_some(pane);
        let (tab_id, leaves) = (tab.id, tab_leaves(tab.root.as_ref()));
        if zoomed {
            inner.zoom_leaves.insert(tab_id, leaves);
        }
        focus_locked(&mut inner, pane)?;
        drop(inner);
        self.persist()?;
        Ok(zoomed)
    }

    /// Troca dois panes de lugar (até entre abas e workspaces). Cada um leva
    /// o próprio id e a sessão. O foco não muda: aba e workspace ativos
    /// ficam; na mesma aba o pane com foco segue com ele (agora no outro
    /// lugar); entre abas, o pane ativo de cada aba passa a ser o que chegou.
    pub fn swap_panes(&self, a: PaneId, b: PaneId) -> Result<(), LayoutError> {
        if a == b {
            return Err(LayoutError::SamePane(a));
        }
        let mut inner = self.inner.write();
        let (wa, ta) = locate(&inner, a).ok_or(LayoutError::PaneNotFound(a))?;
        let (wb, tb) = locate(&inner, b).ok_or(LayoutError::PaneNotFound(b))?;
        let node = |inner: &Inner, w: usize, t: usize, p: PaneId| {
            inner.workspaces[w].tabs[t]
                .root
                .as_ref()
                .and_then(|r| r.leaf_node(p))
                .cloned()
        };
        let (Some(node_a), Some(node_b)) = (node(&inner, wa, ta, a), node(&inner, wb, tb, b))
        else {
            return Err(LayoutError::PaneNotFound(a));
        };
        // Por um lugar vago: na mesma árvore, trocar `a` por `b` direto
        // deixaria dois `b` e a segunda troca poderia achar o errado.
        let hole = Uuid::new_v4();
        let placeholder = PaneNode::Leaf {
            id: hole,
            session_id: hole,
        };
        let mut put = |w: usize, t: usize, at: PaneId, node: PaneNode| {
            inner.workspaces[w].tabs[t]
                .root
                .as_mut()
                .map(|r| r.replace_leaf(at, node).is_ok())
                .unwrap_or(false)
        };
        let done =
            put(wa, ta, a, placeholder) && put(wb, tb, b, node_a) && put(wa, ta, hole, node_b);
        debug_assert!(done, "as duas folhas foram achadas antes");
        // Numa troca entre abas, o pane ativo de cada uma foi embora: passa a
        // ser o que chegou no lugar dele.
        for (w, t) in [(wa, ta), (wb, tb)] {
            let tab = &mut inner.workspaces[w].tabs[t];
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
        drop_stale_diff_views(&mut inner);
        drop(inner);
        self.persist()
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
        if pane == anchor {
            return Err(LayoutError::SamePane(pane));
        }
        let mut inner = self.inner.write();
        let (wi, ti) = locate(&inner, pane).ok_or(LayoutError::PaneNotFound(pane))?;
        let (aw, at) = locate(&inner, anchor).ok_or(LayoutError::PaneNotFound(anchor))?;
        // Tudo conferido ANTES de tirar o pane do lugar: depois disso nada
        // pode falhar, ou o pane (e o processo dele) sumiria da tela.
        let tab = inner.workspaces[wi].tabs[ti].clone();
        let root = tab.root.clone().ok_or(LayoutError::PaneNotFound(pane))?;
        let node = root
            .leaf_node(pane)
            .cloned()
            .ok_or(LayoutError::PaneNotFound(pane))?;
        let anchor_node = inner.workspaces[aw].tabs[at]
            .root
            .as_ref()
            .and_then(|r| r.leaf_node(anchor))
            .cloned()
            .ok_or(LayoutError::PaneNotFound(anchor))?;
        let anchor_tab = inner.workspaces[aw].tabs[at].id;
        let rest = root.clone().remove_leaf(pane);
        // Tirar o último pane fecharia o workspace inteiro (e a launch config
        // dele abriria tudo de novo no próximo clique): recusa.
        if rest.is_none() && inner.workspaces[wi].tabs.len() == 1 {
            return Err(LayoutError::LastPaneOfWorkspace(pane));
        }
        let was_focused = focused_pane(&inner) == Some(pane);

        let hint = root.close_hint(pane);
        match rest {
            Some(mut rest) => {
                if let Some((kind, neighbor)) = hint {
                    rest.equalize_toward(neighbor, kind);
                }
                let active_pane = match tab.active_pane {
                    Some(current) if rest.contains(current) => Some(current),
                    _ => Some(rest.first_leaf()),
                };
                let slot = &mut inner.workspaces[wi].tabs[ti];
                slot.root = Some(rest);
                slot.active_pane = active_pane;
            }
            None => {
                // Só a aba fecha: o workspace tem outras (conferido acima).
                inner.workspaces[wi].remove_tab_at(ti);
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
        // A aba da âncora segue de pé (ela não é a aba que pode ter fechado:
        // a âncora é outra folha), achada pelo id porque os índices mudam.
        if let Some(root) = inner
            .workspaces
            .iter_mut()
            .flat_map(|w| w.tabs.iter_mut())
            .find(|t| t.id == anchor_tab)
            .and_then(|t| t.root.as_mut())
        {
            if root.replace_leaf(anchor, split).is_ok() && share.is_none() {
                root.equalize_toward(pane, kind);
            }
        }
        if was_focused {
            let _ = focus_locked(&mut inner, pane);
        }
        drop_stale_diff_views(&mut inner);
        drop(inner);
        self.persist()
    }

    /// Troca o pane com o vizinho daquele lado na aba; o foco vai junto (ver
    /// [`Self::swap_panes`]). Sem lado (o item do menu), o primeiro vizinho
    /// em direita, baixo, esquerda, cima. `None` sem vizinho (nada muda).
    pub fn swap_with_neighbor(
        &self,
        pane: PaneId,
        dir: Option<Direction>,
    ) -> Result<Option<PaneId>, LayoutError> {
        let other = {
            let inner = self.inner.read();
            let (wi, ti) = locate(&inner, pane).ok_or(LayoutError::PaneNotFound(pane))?;
            let mut rects = Vec::new();
            if let Some(root) = &inner.workspaces[wi].tabs[ti].root {
                root.rects(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    &mut rects,
                );
            }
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
            dirs.iter().find_map(|d| neighbor(&rects, pane, *d))
        };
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
        if let Some(tab) = tab {
            let anchor = {
                let inner = self.inner.read();
                let (wi, ti) = tab_index(&inner.workspaces, tab)?;
                let target = &inner.workspaces[wi].tabs[ti];
                let root = target.root.as_ref().ok_or(LayoutError::NotATerminalTab)?;
                target
                    .active_pane
                    .filter(|p| root.is_leaf(*p))
                    .unwrap_or_else(|| root.first_leaf())
            };
            return self.move_pane(pane, anchor, Direction::Right, None);
        }
        let mut inner = self.inner.write();
        let (wi, ti) = locate(&inner, pane).ok_or(LayoutError::PaneNotFound(pane))?;
        let tab = inner.workspaces[wi].tabs[ti].clone();
        let root = tab.root.clone().ok_or(LayoutError::PaneNotFound(pane))?;
        let node = root
            .leaf_node(pane)
            .cloned()
            .ok_or(LayoutError::PaneNotFound(pane))?;
        let hint = root.close_hint(pane);
        let Some(mut rest) = root.remove_leaf(pane) else {
            return Err(LayoutError::NotASplit(pane));
        };
        if let Some((kind, neighbor)) = hint {
            rest.equalize_toward(neighbor, kind);
        }
        let active_pane = match tab.active_pane {
            Some(current) if rest.contains(current) => Some(current),
            _ => Some(rest.first_leaf()),
        };
        let slot = &mut inner.workspaces[wi].tabs[ti];
        slot.root = Some(rest);
        slot.active_pane = active_pane;
        let fresh = Tab {
            id: Uuid::new_v4(),
            title: None,
            view: None,
            active_pane: Some(pane),
            root: Some(node),
            zoomed: None,
            created_at: chrono::Utc::now(),
        };
        let fresh_id = fresh.id;
        let ws = &mut inner.workspaces[wi];
        ws.tabs.push(fresh);
        ws.set_active_tab(fresh_id);
        let ws_id = ws.id;
        inner.active = Some(ws_id);
        drop_stale_diff_views(&mut inner);
        drop(inner);
        self.persist()
    }

    /// Um pane que precisa do dono (pedido de aprovação, aviso de agente
    /// remoto) nunca fica escondido atrás do zoom: desfaz o zoom da aba que
    /// mostra a sessão quando o maximizado é outro pane. Devolve se mudou.
    pub fn reveal_session(&self, session: crate::session::SessionId) -> Result<bool, LayoutError> {
        let mut changed = false;
        {
            let mut inner = self.inner.write();
            for tab in inner.workspaces.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
                let (Some(root), Some(zoomed)) = (&tab.root, tab.zoomed) else {
                    continue;
                };
                let mut shown = Vec::new();
                root.leaf_sessions(&mut shown);
                if shown.contains(&session) && root.leaf_session(zoomed) != Some(session) {
                    tab.zoomed = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist()?;
        }
        Ok(changed)
    }

    /// Foca o vizinho do pane com foco na direção `dir`, pela geometria da
    /// aba. `None` quando não há ninguém daquele lado (nada muda).
    pub fn focus_direction(&self, dir: Direction) -> Result<Option<PaneId>, LayoutError> {
        let mut inner = self.inner.write();
        let from = focused_or_why(&inner)?;
        let (wi, ti) = locate(&inner, from).ok_or(LayoutError::PaneNotFound(from))?;
        let mut rects = Vec::new();
        if let Some(root) = &inner.workspaces[wi].tabs[ti].root {
            root.rects(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                },
                &mut rects,
            );
        }
        let Some(to) = neighbor(&rects, from, dir) else {
            return Ok(None);
        };
        focus_locked(&mut inner, to)?;
        drop(inner);
        self.persist()?;
        Ok(Some(to))
    }

    /// Volta ao pane que tinha o foco antes (o que já fechou é pulado).
    /// Repetir alterna entre os dois, como o `last-pane` do tmux. `None`
    /// quando não há para onde voltar.
    pub fn focus_back(&self) -> Result<Option<PaneId>, LayoutError> {
        let mut inner = self.inner.write();
        let current = focused_pane(&inner);
        while let Some(pane) = inner.focus_history.pop() {
            if Some(pane) == current || locate(&inner, pane).is_none() {
                continue;
            }
            focus_locked(&mut inner, pane)?;
            drop(inner);
            self.persist()?;
            return Ok(Some(pane));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
