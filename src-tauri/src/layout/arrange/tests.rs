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
fn moving_the_last_pane_of_a_tab_closes_only_the_tab_and_focus_follows() {
    let (mgr, [(a, _), ..]) = three(mem());
    // "web" tem duas abas: tirar o pane de uma fecha só ela.
    let (kept, lonely) = (sid(), sid());
    let web = mgr.create_workspace("web", None, kept).unwrap();
    mgr.create_tab(lonely, Some(web)).unwrap();
    let x = mgr.pane_of_session(lonely).unwrap();
    let workspaces = mgr.state().workspaces.len();

    mgr.move_pane(x, a, Direction::Right, None).unwrap();
    let state = mgr.state();
    assert_eq!(state.workspaces.len(), workspaces, "o workspace fica");
    let web_tabs = state.workspaces.iter().find(|w| w.id == web).unwrap();
    assert_eq!(web_tabs.tabs.len(), 1, "a aba vazia fechou");
    assert_eq!(mgr.pane_of_session(lonely), Some(x));
    assert_eq!(tab(&state).active_pane, Some(x), "o foco seguiu o pane");
}

#[test]
fn moving_the_last_pane_of_a_workspace_is_refused_and_changes_nothing() {
    let (mgr, [(a, _), ..]) = three(mem());
    let lonely = sid();
    mgr.create_workspace("web", None, lonely).unwrap();
    let x = mgr.pane_of_session(lonely).unwrap();
    let before = serde_json::to_value(mgr.state()).unwrap();

    assert!(matches!(
        mgr.move_pane(x, a, Direction::Right, None),
        Err(LayoutError::LastPaneOfWorkspace(_))
    ));
    assert_eq!(serde_json::to_value(mgr.state()).unwrap(), before);
    assert_eq!(mgr.pane_of_session(lonely), Some(x), "o pane segue na tela");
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

// ======================= fechar devolve o foco =======================

/// Uma aba com `n` panes, cada um aberto do anterior; o foco no último.
fn opened(n: usize) -> (LayoutManager, Vec<PaneId>) {
    let mgr = LayoutManager::new(mem());
    let s = sid();
    mgr.create_workspace("dev", None, s).unwrap();
    let mut panes = vec![mgr.pane_of_session(s).unwrap()];
    for i in 1..n {
        let kind = [SplitKind::V, SplitKind::H][i % 2];
        panes.push(mgr.split_pane(panes[i - 1], kind, sid()).unwrap());
    }
    (mgr, panes)
}

/// Dono, 2027-01-02: com 5 panes, fechar jogava o foco sempre no primeiro.
#[test]
fn closing_in_a_row_walks_back_the_opening_order() {
    for n in [2, 3, 5, 8] {
        for park in [false, true] {
            let (mgr, panes) = opened(n);
            for i in (1..n).rev() {
                if park {
                    mgr.park_pane(panes[i]).unwrap();
                } else {
                    mgr.close_pane(panes[i]).unwrap();
                }
                assert_eq!(focused(&mgr), Some(panes[i - 1]), "{n} panes, fechou {i}");
            }
        }
    }
}

#[test]
fn closing_goes_to_the_pane_used_before_not_to_the_neighbor() {
    let (mgr, p) = opened(5);
    mgr.focus_pane(p[1]).unwrap();
    mgr.focus_pane(p[3]).unwrap();
    // Fechar um que não tem o foco não o move, e ele sai do histórico.
    mgr.close_pane(p[4]).unwrap();
    assert_eq!(focused(&mgr), Some(p[3]));
    mgr.close_pane(p[3]).unwrap();
    assert_eq!(focused(&mgr), Some(p[1]));
    mgr.close_pane(p[1]).unwrap();
    assert_eq!(focused(&mgr), Some(p[2]));
}

#[test]
fn closing_never_takes_the_focus_to_another_tab() {
    let (mgr, p) = opened(4);
    let first = tab(&mgr.state()).id;
    let other = sid();
    mgr.create_tab(other, None).unwrap();
    let alone = mgr.pane_of_session(other).unwrap();
    // O pane usado logo antes de p[3] é o da outra aba.
    mgr.focus_pane(p[3]).unwrap();
    mgr.close_pane(p[3]).unwrap();
    assert_eq!(tab(&mgr.state()).id, first);
    assert_eq!(focused(&mgr), Some(p[2]));
    // Fechar numa aba de fundo (o shell saiu) não traz a aba para a frente.
    mgr.focus_pane(alone).unwrap();
    mgr.close_pane(p[2]).unwrap();
    assert_eq!(focused(&mgr), Some(alone));
    mgr.activate_tab(first).unwrap();
    assert_eq!(focused(&mgr), Some(p[1]));
}

#[test]
fn undo_then_close_again_returns_to_the_same_pane() {
    let (mgr, p) = opened(5);
    let (_, hole) = mgr.park_pane(p[4]).unwrap();
    mgr.put_back(hole).unwrap();
    assert_eq!(focused(&mgr), Some(p[4]));
    for i in (1..5).rev() {
        mgr.close_pane(p[i]).unwrap();
        assert_eq!(focused(&mgr), Some(p[i - 1]));
    }
}

/// Aba desfeita e app reaberto: sem histórico, o foco vai para o vizinho.
#[test]
fn without_history_closing_goes_to_the_neighbor() {
    let (mgr, p) = opened(5);
    let (_, hole) = mgr.park_tab(tab(&mgr.state()).id).unwrap();
    mgr.put_back(hole).unwrap();
    mgr.close_pane(p[4]).unwrap();
    assert_eq!(focused(&mgr), Some(p[3]));
}

#[test]
fn closing_the_zoomed_pane_returns_the_focus_without_zoom() {
    let (mgr, p) = opened(5);
    mgr.toggle_zoom(p[4]).unwrap();
    mgr.close_pane(p[4]).unwrap();
    assert_eq!(focused(&mgr), Some(p[3]));
    assert_eq!(tab(&mgr.state()).zoomed, None);
}

#[test]
fn the_focus_history_only_keeps_living_panes() {
    let (mgr, p) = opened(5);
    for pane in &p[1..] {
        mgr.close_pane(*pane).unwrap();
    }
    assert!(mgr.extras.read().focus_history.iter().all(|x| *x == p[0]));
}

// ======================= achados do gate (2026-12-05) =======================

#[test]
fn zoom_drops_when_a_pane_is_moved_into_the_tab_without_focus() {
    let (mgr, [(a, _), ..]) = three(mem());
    let (kept, other) = (sid(), sid());
    let web = mgr.create_workspace("web", None, kept).unwrap();
    mgr.create_tab(other, Some(web)).unwrap();
    let y = mgr.pane_of_session(other).unwrap();
    mgr.focus_pane(a).unwrap();
    mgr.toggle_zoom(a).unwrap();
    // `y` não tem o foco: o ativo da aba continua `a`.
    mgr.move_pane(y, a, Direction::Right, None).unwrap();
    let state = mgr.state();
    assert_eq!(tab(&state).active_pane, Some(a));
    assert_eq!(
        tab(&state).zoomed,
        None,
        "pane novo escondido atrás do zoom"
    );
}

#[test]
fn zoom_drops_when_a_swap_brings_a_pane_from_another_tab() {
    let (mgr, [(a, _), (b, _), _]) = three(mem());
    let other = sid();
    mgr.create_workspace("web", None, other).unwrap();
    let x = mgr.pane_of_session(other).unwrap();
    mgr.focus_pane(a).unwrap();
    mgr.toggle_zoom(a).unwrap();
    mgr.swap_panes(b, x).unwrap();
    assert_eq!(tab(&mgr.state()).zoomed, None);
}

#[test]
fn zoom_survives_a_change_that_keeps_the_same_panes() {
    let (mgr, [(a, _), ..]) = three(mem());
    mgr.toggle_zoom(a).unwrap();
    mgr.set_pane_share(a, 0.4).unwrap();
    assert_eq!(tab(&mgr.state()).zoomed, Some(a));
}

#[test]
fn directional_focus_on_a_content_tab_says_so() {
    let (mgr, _) = three(mem());
    mgr.open_view_tab("settings").unwrap();
    let err = mgr.focus_direction(Direction::Left).unwrap_err();
    assert!(matches!(err, LayoutError::NotATerminalTab), "{err}");
    assert!(err.to_string().contains("não é de terminal"));
}

#[test]
fn back_remembers_focus_changed_by_split_tab_switch_and_swap() {
    // split: o foco vai para o pane novo; voltar volta ao que dividiu.
    let (mgr, [(a, _), ..]) = three(mem());
    mgr.focus_pane(a).unwrap();
    let fresh = mgr.split_pane(a, SplitKind::H, sid()).unwrap();
    assert_eq!(focused(&mgr), Some(fresh));
    assert_eq!(mgr.focus_back().unwrap(), Some(a), "split");

    // activate_tab: trocar de aba também conta.
    let (mgr, [(a, _), ..]) = three(mem());
    mgr.focus_pane(a).unwrap();
    let ws = mgr.state().active_workspace.unwrap();
    let other = sid();
    let first_tab = tab(&mgr.state()).id;
    mgr.create_tab(other, Some(ws)).unwrap();
    mgr.activate_tab(first_tab).unwrap();
    assert_eq!(focused(&mgr), Some(a));
    let x = mgr.pane_of_session(other).unwrap();
    let second_tab = mgr
        .state()
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .find(|t| t.active_pane == Some(x))
        .unwrap()
        .id;
    mgr.activate_tab(second_tab).unwrap();
    assert_eq!(mgr.focus_back().unwrap(), Some(a), "activate_tab");

    // swap entre abas: o pane ativo da aba muda; voltar acha o de antes.
    let (mgr, [(a, _), ..]) = three(mem());
    let far = sid();
    mgr.create_workspace("web", None, far).unwrap();
    let y = mgr.pane_of_session(far).unwrap();
    mgr.focus_pane(a).unwrap();
    mgr.swap_panes(a, y).unwrap();
    assert_eq!(focused(&mgr), Some(y));
    assert_eq!(mgr.focus_back().unwrap(), Some(a), "swap");
}

// ======================== trocar com o vizinho (UI) ========================

#[test]
fn swap_with_neighbor_takes_the_pane_on_that_side_and_focus_follows() {
    let (mgr, [(a, _), (b, _), (c, _)]) = three(mem());
    assert_eq!(focused(&mgr), Some(c));
    assert_eq!(
        mgr.swap_with_neighbor(c, Some(Direction::Up)).unwrap(),
        Some(b)
    );
    assert_eq!(order(&mgr.state()), vec![a, c, b]);
    assert_eq!(focused(&mgr), Some(c), "o foco vai junto");
    assert_eq!(
        mgr.swap_with_neighbor(c, Some(Direction::Up)).unwrap(),
        None,
        "sem vizinho em cima, nada muda"
    );
    assert_eq!(order(&mgr.state()), vec![a, c, b]);
}

#[test]
fn swap_with_neighbor_without_side_tries_right_down_left_up() {
    // `a` só tem vizinhos à direita: o primeiro da lista.
    let (mgr, [(a, _), (b, _), _]) = three(mem());
    assert_eq!(mgr.swap_with_neighbor(a, None).unwrap(), Some(b));
    // `c` (embaixo à direita) não tem ninguém à direita nem embaixo: esquerda.
    let (mgr, [(a, _), _, (c, _)]) = three(mem());
    assert_eq!(mgr.swap_with_neighbor(c, None).unwrap(), Some(a));
}

// ====================== pane que precisa do dono =========================

#[test]
fn a_session_that_needs_the_owner_is_never_hidden_behind_the_zoom() {
    let (mgr, [(a, sa), (_, sb), _]) = three(mem());
    mgr.toggle_zoom(a).unwrap();
    // O maximizado é da própria sessão: nada muda.
    assert!(!mgr.reveal_session(sa).unwrap());
    assert_eq!(tab(&mgr.state()).zoomed, Some(a));
    // Sessão fora de tela: nada muda.
    assert!(!mgr.reveal_session(sid()).unwrap());
    assert_eq!(tab(&mgr.state()).zoomed, Some(a));
    // `b` está escondido atrás do zoom de `a`: o zoom cai.
    assert!(mgr.reveal_session(sb).unwrap());
    assert_eq!(tab(&mgr.state()).zoomed, None);
}

// ========================= mover para outra aba ==========================

#[test]
fn move_to_another_tab_goes_beside_its_active_pane() {
    let (mgr, [(a, sa), (b, _), (c, _)]) = three(mem());
    let ws = mgr.state().active_workspace.unwrap();
    let other = sid();
    let web = mgr.create_tab(other, Some(ws)).unwrap();
    let x = mgr.pane_of_session(other).unwrap();

    mgr.move_pane_to_tab(a, Some(web)).unwrap();
    let state = mgr.state();
    let tabs: Vec<&Tab> = state.workspaces.iter().flat_map(|w| &w.tabs).collect();
    let web_tab = tabs.iter().find(|t| t.id == web).unwrap();
    let mut rects = Vec::new();
    web_tab.root.as_ref().unwrap().rects(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        &mut rects,
    );
    let ids: Vec<PaneId> = rects.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, vec![x, a], "à direita do ativo");
    assert_eq!(mgr.pane_of_session(sa), Some(a), "a sessão vai junto");
    let first = tabs
        .iter()
        .find(|t| t.root.as_ref().is_some_and(|r| r.is_leaf(b)))
        .unwrap();
    assert!(first.root.as_ref().unwrap().is_leaf(c));
}

#[test]
fn move_to_a_new_tab_opens_a_tab_with_only_the_pane() {
    let (mgr, [(a, sa), (b, _), (c, _)]) = three(mem());
    let tabs_before = mgr.state().workspaces[0].tabs.len();

    mgr.move_pane_to_tab(c, None).unwrap();
    let state = mgr.state();
    assert_eq!(state.workspaces[0].tabs.len(), tabs_before + 1);
    let now = tab(&state);
    assert_eq!(now.active_pane, Some(c), "a aba nova fica ativa");
    assert!(matches!(now.root, Some(PaneNode::Leaf { id, .. }) if id == c));
    let old = &state.workspaces[0].tabs[0];
    assert!(old.root.as_ref().unwrap().is_leaf(a));
    assert!(old.root.as_ref().unwrap().is_leaf(b));
    assert_eq!(mgr.pane_of_session(sa), Some(a));
}

#[test]
fn move_to_a_new_tab_refuses_a_lonely_pane_and_the_last_of_the_workspace() {
    let mgr = LayoutManager::new(mem());
    let only = sid();
    mgr.create_workspace("dev", None, only).unwrap();
    let x = mgr.pane_of_session(only).unwrap();
    let before = serde_json::to_value(mgr.state()).unwrap();
    assert!(matches!(
        mgr.move_pane_to_tab(x, None),
        Err(LayoutError::NotASplit(_))
    ));
    assert_eq!(serde_json::to_value(mgr.state()).unwrap(), before);

    // Último pane do workspace indo para a aba de outro workspace.
    let (mgr, _) = three(mem());
    let dev_tab = mgr.state().workspaces[0].tabs[0].id;
    let lonely = sid();
    mgr.create_workspace("web", None, lonely).unwrap();
    let y = mgr.pane_of_session(lonely).unwrap();
    assert!(matches!(
        mgr.move_pane_to_tab(y, Some(dev_tab)),
        Err(LayoutError::LastPaneOfWorkspace(_))
    ));
}
