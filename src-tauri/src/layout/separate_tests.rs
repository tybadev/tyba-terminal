//! Janela separada (item 21 da 2.2) no `LayoutManager`, com a flag ligada
//! à mão: o que a fatia 2 vai ligar.

use std::sync::Arc;

use uuid::Uuid;

use super::*;
use crate::session::store::Store;

const SECOND: &str = "tyba-2";

fn sid() -> SessionId {
    Uuid::new_v4()
}

fn manager_on(store: Arc<Store>, separate: bool) -> LayoutManager {
    let mgr = LayoutManager::new(store);
    mgr.windows.lock().separate = separate;
    mgr
}

/// O boot: o layout lido, depois as janelas.
fn booted(separate: bool) -> LayoutManager {
    let mgr = manager_on(Arc::new(Store::open_in_memory().unwrap()), separate);
    mgr.restore_windows();
    mgr.window_opened(FIRST_WINDOW);
    mgr
}

fn shown(mgr: &LayoutManager, label: &str) -> Option<WorkspaceId> {
    mgr.state_for_window(label).active_workspace
}

fn listed(mgr: &LayoutManager, label: &str) -> Vec<WorkspaceId> {
    mgr.windows_view(label).sessions
}

/// Q6: o upgrade (sessões de antes, nada de janela salvo) põe tudo na
/// Janela 1, e isso fica gravado.
#[test]
fn the_upgrade_puts_every_session_in_window_one() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let before = manager_on(Arc::clone(&store), true);
    let a = before.create_workspace("a", None, sid()).unwrap();
    let b = before.create_workspace("b", None, sid()).unwrap();
    assert!(before.restore_windows().is_empty());
    let view = before.windows_view(FIRST_WINDOW);
    assert_eq!(view.name.as_deref(), Some("Janela 1"));
    assert!(!view.show_name);
    assert_eq!(view.sessions, vec![a, b]);
    let saved: owners::Saved =
        serde_json::from_str(&store.get_setting(KEY_WINDOWS).unwrap().unwrap()).unwrap();
    assert_eq!(saved.owners.len(), 2);
}

/// Q2: a ⌘⇧N nasce vazia; o nome vai no cabeçalho com 2+ janelas.
#[test]
fn a_new_window_starts_empty() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    assert_eq!(mgr.window_opened(SECOND).name, "Janela 2");
    assert_eq!(shown(&mgr, SECOND), None);
    assert!(listed(&mgr, SECOND).is_empty());
    assert!(mgr.windows_view(SECOND).show_name);
    // O foco nela deixa o layout sem sessão ativa…
    assert!(mgr.window_focused(SECOND).unwrap());
    assert_eq!(mgr.state().active_workspace, None);
    // …e a principal continua na dela.
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
    // A sessão criada nela é dela.
    let b = {
        let _w = in_window(SECOND);
        mgr.create_workspace("b", None, sid()).unwrap()
    };
    assert_eq!(mgr.window_of(b).as_deref(), Some(SECOND));
    assert_eq!(listed(&mgr, SECOND), vec![b]);
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a]);
    assert_eq!(shown(&mgr, SECOND), Some(b));
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
}

/// Sem a flag (a fatia 1): a ⌘⇧N nasce na sessão de quem abriu e toda
/// janela lista todas — a decisão 5, como antes. O dono é só contado.
#[test]
fn with_the_flag_off_every_window_lists_every_session() {
    let mgr = booted(false);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.window_opened(SECOND);
    assert_eq!(shown(&mgr, SECOND), Some(a));
    let b = {
        let _w = in_window(SECOND);
        mgr.create_workspace("b", None, sid()).unwrap()
    };
    assert_eq!(mgr.window_of(b).as_deref(), Some(SECOND));
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a, b]);
    assert_eq!(listed(&mgr, SECOND), vec![a, b]);
    assert!(!mgr.windows_view(SECOND).separate);
    // De fora, numa sessão da outra janela: ninguém pede foco.
    mgr.activate_workspace(a).unwrap();
    assert_eq!(mgr.take_focus_request(), None);
}

/// Q4: mover leva a sessão sem tirar o foco; a janela de onde saiu vai à
/// vizinha entre as suas, e a vazia de destino passa a mostrá-la.
#[test]
fn moving_a_session_keeps_each_window_on_its_own() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let b = mgr.create_workspace("b", None, sid()).unwrap();
    let c = mgr.create_workspace("c", None, sid()).unwrap();
    mgr.activate_workspace_in(FIRST_WINDOW, b).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(b, SECOND).unwrap();
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a, c]);
    assert_eq!(listed(&mgr, SECOND), vec![b]);
    // A da vez (principal) foi à vizinha, a seguinte.
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(c));
    assert_eq!(mgr.state().active_workspace, Some(c));
    assert_eq!(shown(&mgr, SECOND), Some(b));
    // Ninguém pediu foco.
    assert_eq!(mgr.take_focus_request(), None);
    let summary: Vec<(String, usize)> = mgr
        .windows_view(FIRST_WINDOW)
        .windows
        .into_iter()
        .map(|w| (w.name, w.sessions))
        .collect();
    assert_eq!(
        summary,
        vec![("Janela 1".to_string(), 2), ("Janela 2".to_string(), 1)]
    );
    assert!(mgr.move_session_to_window(b, "nada").is_err());
}

/// Q7: a ação de fora (CLI, agente) numa sessão de outra janela vai para a
/// janela dona e pede o foco dela; a da vez não muda.
#[test]
fn an_outside_action_focuses_the_owning_window() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let pb = sid();
    let b = mgr.create_workspace("b", None, pb).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(b, SECOND).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    assert_eq!(mgr.state().active_workspace, Some(a));
    mgr.take_focus_request();
    // `tyba focus` no pane de "b", de fora.
    let pane = mgr.pane_of_session(pb).unwrap();
    mgr.focus_pane(pane).unwrap();
    assert_eq!(mgr.take_focus_request().as_deref(), Some(SECOND));
    assert_eq!(mgr.state().active_workspace, Some(a));
    assert_eq!(shown(&mgr, SECOND), Some(b));
    // O foco chega: a segunda vira a da vez, em "b".
    assert!(mgr.window_focused(SECOND).unwrap());
    assert_eq!(mgr.state().active_workspace, Some(b));
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
}

/// Q1: escolher na janela uma sessão de outra (a busca do ⌘P, a seção
/// Agentes) leva à janela dona; a que escolheu fica onde estava.
#[test]
fn choosing_another_windows_session_goes_to_its_window() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let b = mgr.create_workspace("b", None, sid()).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(b, SECOND).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.activate_workspace_in(FIRST_WINDOW, a).unwrap();
    mgr.activate_workspace_in(FIRST_WINDOW, b).unwrap();
    assert_eq!(mgr.take_focus_request().as_deref(), Some(SECOND));
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
    assert_eq!(shown(&mgr, SECOND), Some(b));
    // Da segunda (sem foco ainda), uma da principal, que é a da vez.
    mgr.activate_workspace_in(SECOND, a).unwrap();
    assert_eq!(mgr.take_focus_request().as_deref(), Some(FIRST_WINDOW));
    assert_eq!(mgr.state().active_workspace, Some(a));
}

/// Q5: o plano de fechar e as duas respostas.
#[test]
fn closing_a_window_moves_or_kills_its_sessions() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let b = mgr.create_workspace("b", None, sid()).unwrap();
    let c = mgr.create_workspace("c", None, sid()).unwrap();
    mgr.window_opened(SECOND);
    mgr.window_opened("tyba-3");
    mgr.move_session_to_window(b, SECOND).unwrap();
    mgr.move_session_to_window(c, "tyba-3").unwrap();
    let plan = mgr.close_window_plan(SECOND).unwrap();
    assert!(plan.asks());
    assert_eq!(plan.sessions, vec![b]);
    // "Mover para a Janela 3".
    mgr.close_window(SECOND, Some("tyba-3")).unwrap();
    assert_eq!(listed(&mgr, "tyba-3"), vec![b, c]);
    assert!(mgr.close_window_plan(SECOND).is_err());
    // "Encerrar": as sessões fecham (o caminho de sempre), depois a janela.
    for ws in mgr.close_window_plan("tyba-3").unwrap().sessions {
        mgr.close_workspace(ws).unwrap();
    }
    mgr.close_window("tyba-3", None).unwrap();
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a]);
    // A última janela não pergunta.
    let last = mgr.close_window_plan(FIRST_WINDOW).unwrap();
    assert!(last.last && !last.asks());
    // O número 2 ficou livre.
    assert_eq!(mgr.window_opened("tyba-4").name, "Janela 2");
}

/// Fechar a janela da vez com sessões, sem destino: vão para a primeira, e
/// a principal (agora a da vez) mostra uma sessão dela.
#[test]
fn closing_the_current_window_hands_its_sessions_to_the_first() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.window_opened(SECOND);
    let b = {
        let _w = in_window(SECOND);
        mgr.create_workspace("b", None, sid()).unwrap()
    };
    assert_eq!(mgr.state().active_workspace, Some(b));
    mgr.close_window(SECOND, None).unwrap();
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a, b]);
    mgr.window_focused(FIRST_WINDOW).unwrap();
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
}

/// Q3 e Q6: nome e janelas voltam no boot seguinte; a órfã vai para a
/// primeira; com a flag, as outras janelas reabrem.
#[test]
fn windows_come_back_with_their_sessions_and_names() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let ptys = [sid(), sid(), sid()];
    let (a, b, c) = {
        let mgr = manager_on(Arc::clone(&store), true);
        mgr.restore_windows();
        mgr.window_opened(FIRST_WINDOW);
        let a = mgr.create_workspace("a", None, ptys[0]).unwrap();
        let b = mgr.create_workspace("b", None, ptys[1]).unwrap();
        let c = mgr.create_workspace("c", None, ptys[2]).unwrap();
        mgr.window_opened(SECOND);
        mgr.rename_window(SECOND, "Backend").unwrap();
        mgr.move_session_to_window(b, SECOND).unwrap();
        mgr.move_session_to_window(c, SECOND).unwrap();
        (a, b, c)
    };
    // O dono de "c" aponta para uma janela que não existe mais.
    let mut saved: owners::Saved =
        serde_json::from_str(&store.get_setting(KEY_WINDOWS).unwrap().unwrap()).unwrap();
    saved.owners.insert(c, "tyba-sumiu".into());
    store
        .set_setting(KEY_WINDOWS, &serde_json::to_string(&saved).unwrap())
        .unwrap();
    let mgr = manager_on(Arc::clone(&store), true);
    mgr.load(&ptys.into_iter().collect());
    assert_eq!(mgr.read(session_ids), vec![a, b, c]);
    assert_eq!(mgr.restore_windows(), vec![SECOND.to_string()]);
    assert_eq!(mgr.windows_view(SECOND).name.as_deref(), Some("Backend"));
    assert_eq!(listed(&mgr, SECOND), vec![b]);
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a, c]);
}

/// A janela extra que só tinha o quadro de agentes (tela removida) reabre
/// vazia, e a principal fica com as suas.
#[test]
fn a_window_with_only_the_retired_agent_board_reopens_empty() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let pty = sid();
    let a = {
        let mgr = manager_on(Arc::clone(&store), true);
        mgr.restore_windows();
        mgr.window_opened(FIRST_WINDOW);
        let a = mgr.create_workspace("a", None, pty).unwrap();
        mgr.open_view_tab(RETIRED_VIEW_AGENT_BOARD).unwrap();
        let board = mgr
            .read(session_ids)
            .into_iter()
            .find(|id| *id != a)
            .unwrap();
        mgr.window_opened(SECOND);
        mgr.move_session_to_window(board, SECOND).unwrap();
        assert_eq!(listed(&mgr, SECOND), vec![board]);
        a
    };
    let mgr = manager_on(store, true);
    mgr.load(&HashSet::from([pty]));
    assert_eq!(mgr.restore_windows(), vec![SECOND.to_string()]);
    mgr.window_opened(FIRST_WINDOW);
    mgr.window_opened(SECOND);
    assert!(listed(&mgr, SECOND).is_empty());
    assert_eq!(shown(&mgr, SECOND), None);
    assert_eq!(listed(&mgr, FIRST_WINDOW), vec![a]);
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
}

/// Com a flag desligada o boot junta tudo na Janela 1 e não reabre nada.
#[test]
fn with_the_flag_off_restore_reopens_nothing() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    {
        let mgr = manager_on(Arc::clone(&store), false);
        mgr.restore_windows();
        mgr.create_workspace("a", None, sid()).unwrap();
        mgr.window_opened(SECOND);
        mgr.window_opened("tyba-3");
        mgr.save_windows_if_changed();
    }
    let mgr = manager_on(store, false);
    assert!(mgr.restore_windows().is_empty());
    assert_eq!(mgr.windows_view(FIRST_WINDOW).windows.len(), 1);
}

/// O nome da janela vai redigido para o disco (princípio 10).
#[test]
fn the_window_name_is_redacted_on_disk() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mgr = manager_on(Arc::clone(&store), true);
    mgr.restore_windows();
    let secret = "AKIAIOSFODNN7EXAMPLE";
    mgr.rename_window(FIRST_WINDOW, secret).unwrap();
    let json = store.get_setting(KEY_WINDOWS).unwrap().unwrap();
    assert!(!json.contains(secret), "{json}");
    // Em branco volta ao padrão.
    mgr.rename_window(FIRST_WINDOW, "  ").unwrap();
    assert_eq!(
        mgr.windows_view(FIRST_WINDOW).name.as_deref(),
        Some("Janela 1")
    );
}

/// Fechar a sessão que a janela mostra: a vizinha entre as **dela**, nunca
/// a de outra janela que o registro escolheria.
#[test]
fn closing_the_shown_session_picks_a_neighbor_of_the_same_window() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let b = mgr.create_workspace("b", None, sid()).unwrap();
    let c = mgr.create_workspace("c", None, sid()).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(b, SECOND).unwrap();
    mgr.activate_workspace_in(FIRST_WINDOW, a).unwrap();
    {
        let _w = in_window(FIRST_WINDOW);
        mgr.close_workspace(a).unwrap();
    }
    assert_eq!(mgr.state().active_workspace, Some(c));
    assert_eq!(shown(&mgr, SECOND), Some(b));
    assert_eq!(mgr.take_focus_request(), None);
    // A última dela fechada: a janela fica vazia.
    {
        let _w = in_window(FIRST_WINDOW);
        mgr.close_workspace(c).unwrap();
    }
    assert_eq!(shown(&mgr, FIRST_WINDOW), None);
    assert_eq!(shown(&mgr, SECOND), Some(b));
}

/// Q5: fechar sugere a última janela usada, não a primeira aberta.
#[test]
fn closing_suggests_the_last_used_window() {
    let mgr = booted(true);
    mgr.window_opened(SECOND);
    mgr.window_opened("tyba-3");
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.window_focused("tyba-3").unwrap();
    mgr.window_focused(SECOND).unwrap();
    let plan = mgr.close_window_plan(SECOND).unwrap();
    let targets: Vec<&str> = plan.targets.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(targets, vec!["tyba-3", FIRST_WINDOW]);
}

/// A `main` do macOS fechada com outra janela aberta sai da conta e volta
/// com o mesmo label: o foco dela volta a valer.
#[test]
fn a_window_reopened_with_the_same_label_takes_focus_again() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    mgr.window_opened(SECOND);
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.close_window(FIRST_WINDOW, Some(SECOND)).unwrap();
    assert!(!mgr.window_is_open(FIRST_WINDOW));
    assert_eq!(mgr.window_of(a).as_deref(), Some(SECOND));
    mgr.window_opened(FIRST_WINDOW);
    mgr.window_focused(FIRST_WINDOW).unwrap();
    assert_eq!(mgr.current_window().as_deref(), Some(FIRST_WINDOW));
    // Volta vazia: a sessão ficou com quem a recebeu.
    assert_eq!(listed(&mgr, FIRST_WINDOW), Vec::<WorkspaceId>::new());
    assert_eq!(shown(&mgr, FIRST_WINDOW), None);
}

/// Q7: o pane diz de qual janela é; a sessão que cada janela mostra.
#[test]
fn a_pane_knows_its_window() {
    let mgr = booted(true);
    let pane = sid();
    let a = mgr.create_workspace("a", None, pane).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(a, SECOND).unwrap();
    assert_eq!(mgr.window_of_session(pane).as_deref(), Some(SECOND));
    assert_eq!(mgr.active_workspace_in(SECOND), Some(a));
    assert_eq!(mgr.focused_session_in(SECOND), Some(pane));
    assert_eq!(mgr.active_workspace_in(FIRST_WINDOW), None);
    assert_eq!(mgr.window_of_session(sid()), None);
}

/// Q7: o `tyba new-tab` de um pane da Janela 2, com o dono na Janela 1, é
/// o que o `control_dispatch` faz: a aba nova vai para a sessão que a
/// Janela 2 mostra, como vinda dela, e a vez volta à Janela 1. Nenhuma
/// janela pede foco e a Janela 1 não muda.
#[test]
fn the_cli_in_a_pane_acts_in_its_window_without_taking_the_turn() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    let pane = sid();
    let b = mgr.create_workspace("b", None, pane).unwrap();
    mgr.window_opened(SECOND);
    mgr.move_session_to_window(b, SECOND).unwrap();
    mgr.window_focused(SECOND).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
    let _ = mgr.take_focus_request();

    let window = mgr.window_of_session(pane).unwrap();
    assert_eq!(window, SECOND);
    let before = mgr.current_window();
    let ws = mgr.active_workspace_in(&window).unwrap();
    {
        let _in_window = in_window(&window);
        mgr.create_tab(sid(), Some(ws)).unwrap();
    }
    mgr.window_focused(before.as_deref().unwrap()).unwrap();

    assert_eq!(mgr.current_window().as_deref(), Some(FIRST_WINDOW));
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
    assert_eq!(shown(&mgr, SECOND), Some(b));
    assert_eq!(mgr.take_focus_request(), None);
    let tabs = mgr
        .state()
        .workspaces
        .iter()
        .find(|w| w.id == b)
        .unwrap()
        .tabs
        .len();
    assert_eq!(tabs, 2);
}

/// Desfazer fechamento com a janela separada: o toast é da janela dona do
/// pane (lida antes de fechar, porque o último pane leva a sessão junto), e
/// o "Desfazer" dela recoloca ali, sem mexer na outra janela. Com o toast
/// em todas, o clique na Janela 1 recolocava como aba na sessão dela.
#[test]
fn undoing_a_close_comes_back_in_the_window_that_owned_it() {
    let mgr = booted(true);
    let a = mgr.create_workspace("a", None, sid()).unwrap();
    mgr.window_focused(FIRST_WINDOW).unwrap();
    mgr.window_opened(SECOND);
    mgr.window_focused(SECOND).unwrap();
    let pane = sid();
    let b = {
        let _w = in_window(SECOND);
        mgr.create_workspace("b", None, pane).unwrap()
    };
    assert_eq!(mgr.undo_window_of_session(pane).as_deref(), Some(SECOND));

    let pane_id = mgr.pane_of_session(pane).unwrap();
    let (_, hole) = {
        let _w = in_window(SECOND);
        mgr.park_pane(pane_id).unwrap()
    };
    assert!(mgr.state().workspaces.iter().all(|w| w.id != b));
    assert_eq!(mgr.undo_window_of_session(pane), None);

    {
        let _w = in_window(SECOND);
        mgr.put_back(hole).unwrap();
    }
    let back = mgr.workspace_of_session(pane).unwrap();
    assert_eq!(mgr.window_of(back).as_deref(), Some(SECOND));
    assert_eq!(shown(&mgr, SECOND), Some(back));
    assert_eq!(shown(&mgr, FIRST_WINDOW), Some(a));
    let first_tabs = mgr
        .state()
        .workspaces
        .iter()
        .find(|w| w.id == a)
        .unwrap()
        .tabs
        .len();
    assert_eq!(first_tabs, 1);
}

/// Sem a janela separada todas as janelas mostram todas as sessões: o
/// toast segue indo a todas.
#[test]
fn with_the_flag_off_the_undo_toast_goes_to_every_window() {
    let mgr = booted(false);
    let pane = sid();
    mgr.create_workspace("a", None, pane).unwrap();
    assert_eq!(mgr.undo_window_of_session(pane), None);
}
