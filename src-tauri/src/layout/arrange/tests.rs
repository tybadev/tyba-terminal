use std::collections::HashSet;
use std::sync::Arc;

use super::*;
use crate::layout::{LayoutState, Tab};
use crate::session::store::Store;
use crate::session::SessionId;

fn sid() -> SessionId {
    Uuid::new_v4()
}

/// Uma aba: `a` à esquerda; à direita `b` em cima e `c` embaixo.
/// Devolve o manager e (pane, sessão) de cada um, o foco em `c`.
fn three(store: Arc<Store>) -> (LayoutManager, [(PaneId, SessionId); 3]) {
    let mgr = LayoutManager::new(store);
    let (sa, sb, sc) = (sid(), sid(), sid());
    mgr.create_workspace("dev", None, sa).unwrap();
    let a = mgr.pane_of_session(sa).unwrap();
    let b = mgr.split_pane(a, SplitKind::V, sb).unwrap();
    let c = mgr.split_pane(b, SplitKind::H, sc).unwrap();
    (mgr, [(a, sa), (b, sb), (c, sc)])
}

fn mem() -> Arc<Store> {
    Arc::new(Store::open_in_memory().unwrap())
}

fn tab(state: &LayoutState) -> &Tab {
    let ws = state
        .workspaces
        .iter()
        .find(|w| Some(w.id) == state.active_workspace)
        .unwrap();
    ws.tabs
        .iter()
        .find(|t| Some(t.id) == ws.active_tab)
        .unwrap()
}

fn ratios(node: &PaneNode, out: &mut Vec<f64>) {
    if let PaneNode::Split {
        ratio,
        first,
        second,
        ..
    } = node
    {
        out.push(*ratio);
        ratios(first, out);
        ratios(second, out);
    }
}

/// Os panes da aba ativa na ordem da árvore (esquerda→direita, cima→baixo).
fn order(state: &LayoutState) -> Vec<PaneId> {
    let mut rects = Vec::new();
    tab(state).root.as_ref().unwrap().rects(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        &mut rects,
    );
    rects.into_iter().map(|(id, _)| id).collect()
}

fn focused(mgr: &LayoutManager) -> Option<PaneId> {
    tab(&mgr.state()).active_pane
}

// ================================== zoom ==================================

#[test]
fn zoom_toggles_focuses_and_keeps_the_ratios() {
    let (mgr, [(a, _), ..]) = three(mem());
    mgr.set_pane_share(a, 0.3).unwrap();
    let mut before = Vec::new();
    ratios(tab(&mgr.state()).root.as_ref().unwrap(), &mut before);

    assert!(mgr.toggle_zoom(a).unwrap());
    let state = mgr.state();
    assert_eq!(tab(&state).zoomed, Some(a));
    assert_eq!(tab(&state).active_pane, Some(a), "zoom foca");
    let mut during = Vec::new();
    ratios(tab(&state).root.as_ref().unwrap(), &mut during);
    assert_eq!(before, during, "zoom não mexe nos ratios");

    assert!(!mgr.toggle_zoom(a).unwrap());
    assert_eq!(tab(&mgr.state()).zoomed, None);
}

#[test]
fn zoom_on_a_lonely_pane_is_refused() {
    let mgr = LayoutManager::new(mem());
    let s = sid();
    mgr.create_workspace("dev", None, s).unwrap();
    let pane = mgr.pane_of_session(s).unwrap();
    assert!(matches!(
        mgr.toggle_zoom(pane),
        Err(LayoutError::NotASplit(_))
    ));
}

#[test]
fn focus_elsewhere_split_or_close_undo_the_zoom() {
    let (mgr, [(a, _), (b, _), (c, _)]) = three(mem());
    mgr.toggle_zoom(a).unwrap();
    mgr.focus_pane(b).unwrap();
    assert_eq!(tab(&mgr.state()).zoomed, None, "foco em outro pane");

    mgr.toggle_zoom(a).unwrap();
    mgr.split_pane(a, SplitKind::H, sid()).unwrap();
    assert_eq!(tab(&mgr.state()).zoomed, None, "split");

    mgr.toggle_zoom(c).unwrap();
    mgr.close_pane(c).unwrap();
    assert_eq!(tab(&mgr.state()).zoomed, None, "fechou o pane");
}

#[test]
fn zoom_survives_a_reload() {
    let store = mem();
    let (mgr, panes) = three(store.clone());
    mgr.toggle_zoom(panes[1].0).unwrap();

    let reloaded = LayoutManager::new(store);
    let valid: HashSet<SessionId> = panes.iter().map(|(_, s)| *s).collect();
    reloaded.load(&valid);
    assert_eq!(tab(&reloaded.state()).zoomed, Some(panes[1].0));
}

// ================================== swap ==================================

#[test]
fn swap_exchanges_places_keeps_sessions_and_focus() {
    let (mgr, [(a, sa), (b, _), (c, sc)]) = three(mem());
    mgr.focus_pane(a).unwrap();
    let mut before = Vec::new();
    ratios(tab(&mgr.state()).root.as_ref().unwrap(), &mut before);

    mgr.swap_panes(a, c).unwrap();
    let state = mgr.state();
    assert_eq!(order(&state), vec![c, b, a]);
    assert_eq!(mgr.pane_of_session(sa), Some(a), "o pane leva a sessão");
    assert_eq!(mgr.pane_of_session(sc), Some(c));
    assert_eq!(tab(&state).active_pane, Some(a), "o foco não muda");
    let mut after = Vec::new();
    ratios(tab(&state).root.as_ref().unwrap(), &mut after);
    assert_eq!(before, after);
}

#[test]
fn swap_between_tabs_keeps_the_active_tab() {
    let (mgr, [(a, sa), ..]) = three(mem());
    let other = sid();
    mgr.create_workspace("web", None, other).unwrap();
    let x = mgr.pane_of_session(other).unwrap();
    let active_before = mgr.state().active_workspace;

    mgr.swap_panes(a, x).unwrap();
    let state = mgr.state();
    assert_eq!(state.active_workspace, active_before);
    assert_eq!(
        tab(&state).active_pane,
        Some(a),
        "o que chegou vira o ativo"
    );
    assert_eq!(mgr.pane_of_session(sa), Some(a));
    assert!(mgr
        .state()
        .workspaces
        .iter()
        .flat_map(|w| &w.tabs)
        .all(|t| t
            .root
            .as_ref()
            .is_some_and(|r| r.is_leaf(t.active_pane.unwrap()))));
}

#[test]
fn swap_with_itself_or_unknown_pane_is_an_error() {
    let (mgr, [(a, _), ..]) = three(mem());
    assert!(matches!(
        mgr.swap_panes(a, a),
        Err(LayoutError::SamePane(_))
    ));
    assert!(matches!(
        mgr.swap_panes(a, Uuid::new_v4()),
        Err(LayoutError::PaneNotFound(_))
    ));
}

// ================================== move ==================================

#[test]
fn move_puts_the_pane_beside_the_anchor_with_its_share() {
    let (mgr, [(a, sa), (b, _), (c, _)]) = three(mem());
    // `a` vai para baixo de `c`, com 30%: a aba passa a ser só a coluna
    // direita, empilhada b / c / a.
    mgr.move_pane(a, c, Direction::Down, Some(0.3)).unwrap();
    let state = mgr.state();
    assert_eq!(order(&state), vec![b, c, a]);
    assert_eq!(mgr.pane_of_session(sa), Some(a), "a sessão vai junto");
    let mut rects = Vec::new();
    tab(&state).root.as_ref().unwrap().rects(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        &mut rects,
    );
    let (_, ra) = rects.iter().find(|(id, _)| *id == a).unwrap();
    assert!((ra.w - 1.0).abs() < 1e-9, "a coluna da esquerda sumiu");
    assert!(ra.y > 0.5, "embaixo");
}

#[test]
fn move_without_share_evens_the_row_and_left_goes_first() {
    let (mgr, [(a, _), (b, _), (c, _)]) = three(mem());
    mgr.move_pane(c, a, Direction::Left, None).unwrap();
    let state = mgr.state();
    assert_eq!(order(&state), vec![c, a, b]);
    let mut rects = Vec::new();
    tab(&state).root.as_ref().unwrap().rects(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        &mut rects,
    );
    // Três lado a lado: terços.
    for (_, r) in &rects {
        assert!((r.w - 1.0 / 3.0).abs() < 1e-9, "{rects:?}");
    }
}

#[test]
fn moving_the_last_pane_of_a_tab_closes_it_and_focus_follows() {
    let (mgr, [(a, _), ..]) = three(mem());
    let lonely = sid();
    mgr.create_workspace("web", None, lonely).unwrap();
    let x = mgr.pane_of_session(lonely).unwrap();
    let workspaces = mgr.state().workspaces.len();

    mgr.move_pane(x, a, Direction::Right, None).unwrap();
    let state = mgr.state();
    assert_eq!(
        state.workspaces.len(),
        workspaces - 1,
        "workspace vazio fechou"
    );
    assert_eq!(mgr.pane_of_session(lonely), Some(x));
    assert_eq!(tab(&state).active_pane, Some(x), "o foco seguiu o pane");
}

#[test]
fn move_onto_itself_is_an_error() {
    let (mgr, [(a, _), ..]) = three(mem());
    assert!(matches!(
        mgr.move_pane(a, a, Direction::Left, None),
        Err(LayoutError::SamePane(_))
    ));
}

// ============================ foco por direção ============================

#[test]
fn directional_focus_goes_to_the_nearest_neighbor_and_does_not_wrap() {
    let (mgr, [(a, _), (b, _), (c, _)]) = three(mem());
    assert_eq!(focused(&mgr), Some(c));
    assert_eq!(mgr.focus_direction(Direction::Up).unwrap(), Some(b));
    assert_eq!(mgr.focus_direction(Direction::Left).unwrap(), Some(a));
    assert_eq!(
        mgr.focus_direction(Direction::Left).unwrap(),
        None,
        "sem volta"
    );
    assert_eq!(focused(&mgr), Some(a));
    assert_eq!(mgr.focus_direction(Direction::Down).unwrap(), None);
}

#[test]
fn neighbor_prefers_the_one_that_overlaps_more() {
    let r = |x, y, w, h| Rect { x, y, w, h };
    let (me, top, bottom) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    // Eu à esquerda ocupando de 0.2 a 1.0; à direita, top 0–0.4, bottom 0.4–1.
    let rects = vec![
        (me, r(0.0, 0.2, 0.5, 0.8)),
        (top, r(0.5, 0.0, 0.5, 0.4)),
        (bottom, r(0.5, 0.4, 0.5, 0.6)),
    ];
    assert_eq!(neighbor(&rects, me, Direction::Right), Some(bottom));
    assert_eq!(neighbor(&rects, top, Direction::Down), Some(bottom));
    assert_eq!(neighbor(&rects, top, Direction::Left), Some(me));
}

// ============================== voltar o foco ==============================

#[test]
fn focus_back_toggles_and_skips_closed_panes() {
    let (mgr, [(a, _), (b, _), (c, _)]) = three(mem());
    mgr.focus_pane(a).unwrap();
    mgr.focus_pane(b).unwrap();
    assert_eq!(mgr.focus_back().unwrap(), Some(a));
    assert_eq!(mgr.focus_back().unwrap(), Some(b), "alterna");

    mgr.focus_pane(c).unwrap();
    mgr.close_pane(b).unwrap();
    // O anterior (b) fechou: volta para o de antes dele.
    assert_eq!(mgr.focus_back().unwrap(), Some(a));
}

#[test]
fn focus_back_without_history_changes_nothing() {
    let mgr = LayoutManager::new(mem());
    let s = sid();
    mgr.create_workspace("dev", None, s).unwrap();
    assert_eq!(mgr.focus_back().unwrap(), None);
}
