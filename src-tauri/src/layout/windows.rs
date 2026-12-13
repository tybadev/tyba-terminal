//! A sessão ativa de cada janela (S3, decisão 5 da ADR de sessões no daemon).
//!
//! A lateral de toda janela lista todas as sessões; cada janela mostra a
//! sessão ativa **dela**. O layout (o registro) guarda uma sessão ativa só,
//! `active_session`: é a da **janela da vez** — a última que ganhou foco ou
//! agiu. As outras janelas guardam a delas aqui, chaveadas pelo label da
//! janela do Tauri. Assim todo caminho que hoje age "na sessão ativa" (atalho,
//! menu, CLI, notificação) age na da janela da vez sem saber de janelas, e o
//! que é gravado é a sessão ativa da última janela usada.
//!
//! Na troca de janela, a que sai guarda a sessão ativa do layout e a que entra
//! devolve a dela ao layout ([`Windows::focus`]). Sessão que some (fechada
//! aqui, por outra janela ou por outro cliente do registro) é trocada, na
//! janela que a mostrava, pela vizinha — a mesma regra do registro: a que
//! estava depois dela, senão a última ([`Windows::sync`]).
//!
//! **Uma mutação que ativa a sessão S nunca muda a sessão de outra janela**
//! (gate da S3a, F1). O registro ativa a sessão do alvo como efeito colateral
//! de abrir aba, dividir, focar pane etc.; [`Windows::settle`] decide, depois
//! da mutação, o que fica:
//! - vinda do webview da janela W ([`in_window`]): W passa a ser a da vez e
//!   mostra S; a que era a da vez guarda a sessão que mostrava. Nenhuma outra
//!   janela muda (é o clique em W antes de o foco chegar).
//! - vinda de fora (CLI, agente, sem janela): se outra janela já mostra S,
//!   a ativação é desfeita e nada muda em janela nenhuma; se nenhuma mostra,
//!   a janela da vez vai para S — o mesmo que fazia com uma janela só.
//! - se a sessão que a janela da vez mostrava sumiu na mutação (fechada), vale
//!   a vizinha que o registro escolheu, e nenhuma outra janela muda.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;

use super::WorkspaceId;

#[derive(Default)]
pub struct Windows {
    /// A janela da vez: a sessão ativa dela é a do layout.
    current: Option<String>,
    /// As outras janelas que já foram a da vez, com a sessão ativa de cada
    /// uma. Janela que nunca foi a da vez (a nova, antes do primeiro foco)
    /// não está aqui e mostra a do layout.
    others: HashMap<String, Option<WorkspaceId>>,
    /// A ordem das sessões na última [`Self::sync`]: de onde sai a vizinha
    /// de uma sessão que sumiu.
    order: Vec<WorkspaceId>,
    /// As janelas que fecharam: um foco atrasado de uma delas não a recoloca
    /// no mapa (gate da S3a). Os labels de janela nova são únicos.
    gone: HashSet<String>,
}

thread_local! {
    /// A janela do webview cujo comando está mutando o layout nesta thread.
    static WINDOW: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Enquanto vive, as mutações do layout nesta thread vêm da janela `label`
/// (o comando do webview dela). Não é `Send`: não atravessa um `.await`.
pub struct InWindow {
    previous: Option<String>,
    _thread: PhantomData<*const ()>,
}

/// As mutações a seguir, nesta thread, vêm da janela `label`.
pub fn in_window(label: &str) -> InWindow {
    let previous = WINDOW.with(|w| w.replace(Some(label.to_string())));
    InWindow {
        previous,
        _thread: PhantomData,
    }
}

impl Drop for InWindow {
    fn drop(&mut self) {
        let previous = self.previous.take();
        WINDOW.with(|w| *w.borrow_mut() = previous);
    }
}

/// A janela de onde vem a mutação em curso nesta thread, se veio de uma.
pub(super) fn origin() -> Option<String> {
    WINDOW.with(|w| w.borrow().clone())
}

impl Windows {
    /// A janela `label` passa a ser a da vez. A que era guarda `active` (a
    /// sessão ativa do layout agora). Devolve a sessão que o layout tem de
    /// ativar para mostrar a de `label`, se for outra.
    /// Janela que já fechou é ignorada.
    pub fn focus(&mut self, label: &str, active: Option<WorkspaceId>) -> Option<WorkspaceId> {
        if self.current.as_deref() == Some(label) || self.gone.contains(label) {
            return None;
        }
        if let Some(previous) = self.current.take() {
            self.others.insert(previous, active);
        }
        self.current = Some(label.to_string());
        match self.others.remove(label) {
            Some(Some(own)) if Some(own) != active => Some(own),
            _ => None,
        }
    }

    /// A janela fechou: esquece a sessão dela. A próxima a ganhar foco vira
    /// a da vez sem guardar nada.
    pub fn closed(&mut self, label: &str) {
        self.gone.insert(label.to_string());
        self.others.remove(label);
        if self.current.as_deref() == Some(label) {
            self.current = None;
        }
    }

    /// Acerta as janelas com as sessões de agora: a que mostrava uma sessão
    /// que sumiu passa à vizinha; a que ficou sem sessão adota a primeira
    /// quando volta a haver uma.
    pub fn sync(&mut self, sessions: &[WorkspaceId]) {
        for active in self.others.values_mut().filter(|a| a.is_none()) {
            *active = sessions.first().copied();
        }
        if self.order.as_slice() != sessions {
            let order = std::mem::take(&mut self.order);
            for active in self.others.values_mut() {
                if let Some(id) = *active {
                    if !sessions.contains(&id) {
                        *active = neighbor(&order, id, sessions);
                    }
                }
            }
            self.order = sessions.to_vec();
        }
    }

    /// Depois de uma mutação que mudou a sessão ativa do layout de `before`
    /// para `after` (o registro ativa a do alvo), a sessão ativa que o layout
    /// fica tendo — a regra está no topo do módulo. `sessions`: as de depois
    /// da mutação. Chamar depois de [`Self::sync`] com as de antes.
    pub fn settle(
        &mut self,
        origin: Option<&str>,
        before: Option<WorkspaceId>,
        after: Option<WorkspaceId>,
        sessions: &[WorkspaceId],
    ) -> Option<WorkspaceId> {
        let Some(kept) = before.filter(|id| sessions.contains(id)) else {
            return after;
        };
        if after == before {
            return after;
        }
        match origin {
            Some(window) => {
                if self.current.as_deref() != Some(window) {
                    self.focus(window, Some(kept));
                }
                after
            }
            None if self.others.values().any(|own| *own == after) => before,
            None => after,
        }
    }

    /// A sessão ativa da janela `label`, com `active` a do layout. Chamar
    /// depois de [`Self::sync`].
    pub fn active_of(&self, label: &str, active: Option<WorkspaceId>) -> Option<WorkspaceId> {
        if self.current.as_deref() == Some(label) {
            return active;
        }
        self.others.get(label).copied().unwrap_or(active)
    }
}

/// A vizinha de `gone` em `order` que ainda existe em `sessions`: a primeira
/// depois dela, senão a última antes dela. Sem nenhuma (sessão que nunca
/// esteve na ordem), a primeira de agora.
pub(super) fn neighbor(
    order: &[WorkspaceId],
    gone: WorkspaceId,
    sessions: &[WorkspaceId],
) -> Option<WorkspaceId> {
    let alive = |id: &&WorkspaceId| sessions.contains(id);
    let Some(at) = order.iter().position(|id| *id == gone) else {
        return sessions.first().copied();
    };
    order[at + 1..]
        .iter()
        .find(alive)
        .or_else(|| order[..at].iter().rev().find(alive))
        .copied()
        .or_else(|| sessions.first().copied())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn ids(n: usize) -> Vec<WorkspaceId> {
        (0..n).map(|_| Uuid::new_v4()).collect()
    }

    #[test]
    fn each_window_keeps_its_own_session() {
        let s = ids(2);
        let mut w = Windows::default();
        w.sync(&s);
        // A janela principal na primeira sessão.
        assert_eq!(w.focus("main", Some(s[0])), None);
        // ⌘⇧N: a nova começa na sessão de quem a abriu.
        assert_eq!(w.active_of("nova", Some(s[0])), Some(s[0]));
        assert_eq!(w.focus("nova", Some(s[0])), None);
        // Na nova, o dono vai para a segunda (o layout ativa s[1]).
        assert_eq!(w.active_of("nova", Some(s[1])), Some(s[1]));
        assert_eq!(w.active_of("main", Some(s[1])), Some(s[0]));
        // De volta à principal: o layout volta para s[0].
        assert_eq!(w.focus("main", Some(s[1])), Some(s[0]));
        assert_eq!(w.active_of("nova", Some(s[0])), Some(s[1]));
        assert_eq!(w.active_of("main", Some(s[0])), Some(s[0]));
        // Foco de novo na mesma janela não troca nada.
        assert_eq!(w.focus("main", Some(s[0])), None);
    }

    #[test]
    fn a_window_on_the_same_session_does_not_reactivate() {
        let s = ids(1);
        let mut w = Windows::default();
        w.focus("main", Some(s[0]));
        w.focus("nova", Some(s[0]));
        assert_eq!(w.focus("main", Some(s[0])), None);
    }

    #[test]
    fn a_closed_session_moves_the_other_window_to_the_neighbor() {
        let s = ids(3);
        let mut w = Windows::default();
        w.sync(&s);
        w.focus("a", Some(s[1]));
        w.focus("b", Some(s[1]));
        // "a" ficou em s[1]; a sessão fecha (em "b", ou fora do app).
        w.sync(&[s[0], s[2]]);
        assert_eq!(w.active_of("a", Some(s[0])), Some(s[2]));
        // Fechando a última da fila, a vizinha é a anterior.
        w.sync(&[s[0]]);
        assert_eq!(w.active_of("a", Some(s[0])), Some(s[0]));
        // Sem sessão nenhuma, a janela fica sem sessão ativa.
        w.sync(&[]);
        assert_eq!(w.active_of("a", None), None);
    }

    #[test]
    fn several_sessions_gone_at_once_skip_to_a_live_one() {
        let s = ids(4);
        let mut w = Windows::default();
        w.sync(&s);
        w.focus("a", Some(s[1]));
        // "a" sai em s[1]; "b" vai para s[0].
        w.focus("b", Some(s[1]));
        w.sync(&[s[0], s[3]]);
        assert_eq!(w.active_of("a", Some(s[0])), Some(s[3]));
    }

    /// Gate da S3a: a janela que ficou sem sessão adota a primeira quando
    /// volta a haver uma.
    #[test]
    fn a_window_without_session_adopts_the_first_one() {
        let mut w = Windows::default();
        w.focus("a", None);
        w.focus("b", None);
        let s = ids(1);
        w.sync(&s);
        assert_eq!(w.active_of("a", Some(s[0])), Some(s[0]));
        assert_eq!(w.focus("a", Some(s[0])), None);
    }

    /// Gate da S3a (F1): a regra do [`Windows::settle`].
    #[test]
    fn settle_never_changes_another_window() {
        let s = ids(3);
        let mut w = Windows::default();
        w.sync(&s);
        w.focus("b", Some(s[1]));
        w.focus("a", Some(s[1]));
        // "a" da vez em s[0] (o layout), "b" em s[1].
        // De fora, na sessão de "b": desfeita.
        assert_eq!(w.settle(None, Some(s[0]), Some(s[1]), &s), Some(s[0]));
        // De fora, numa que ninguém mostra: a da vez vai.
        assert_eq!(w.settle(None, Some(s[0]), Some(s[2]), &s), Some(s[2]));
        // A da vez fechou a sua: a vizinha do registro.
        assert_eq!(w.settle(None, Some(s[0]), Some(s[1]), &s[1..]), Some(s[1]));
        // Do webview de "b": "b" vira a da vez e "a" guarda s[0].
        assert_eq!(w.settle(Some("b"), Some(s[0]), Some(s[1]), &s), Some(s[1]));
        assert_eq!(w.active_of("a", Some(s[1])), Some(s[0]));
        assert_eq!(w.active_of("b", Some(s[1])), Some(s[1]));
    }

    /// Gate da S3a: o foco atrasado de uma janela que já fechou não a
    /// recoloca no mapa.
    #[test]
    fn a_late_focus_of_a_closed_window_leaves_no_entry() {
        let s = ids(2);
        let mut w = Windows::default();
        w.focus("a", Some(s[0]));
        // "a" guarda s[0]; "b", a da vez, fecha.
        w.focus("b", Some(s[0]));
        w.closed("b");
        assert_eq!(w.focus("b", Some(s[1])), None);
        assert_eq!(w.current, None);
        assert!(!w.others.contains_key("b"));
        assert_eq!(w.focus("a", Some(s[1])), Some(s[0]));
        assert!(!w.others.contains_key("b"));
    }

    #[test]
    fn a_closed_window_is_forgotten() {
        let s = ids(2);
        let mut w = Windows::default();
        w.focus("a", Some(s[0]));
        w.focus("b", Some(s[0]));
        w.closed("a");
        assert_eq!(w.active_of("a", Some(s[1])), Some(s[1]));
        // A janela da vez que fecha não deixa nada para a próxima guardar.
        w.closed("b");
        assert_eq!(w.focus("c", Some(s[1])), None);
        assert!(w.others.is_empty());
    }
}
