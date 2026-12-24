//! A sessão ativa de cada janela (S3, decisão 5 da ADR de sessões no daemon).
//!
//! **Item 21 da 2.2 (janela separada) inverte a decisão 5**: com
//! [`super::SEPARATE_WINDOWS`] cada janela é dona das suas sessões
//! ([`super::owners`]) e só mostra sessão dela; as regras a mais estão em
//! [`Windows::settle_separate`] e [`Windows::route`]. Desligada, vale o que
//! está descrito abaixo.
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

use super::owners::Owners;
use super::WorkspaceId;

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
    /// Janela separada (item 21 da 2.2): de qual janela é cada sessão. A
    /// conta é feita sempre; só vale para a tela com [`Self::separate`].
    pub(super) owners: Owners,
    /// Cada janela mostra só as suas sessões ([`super::SEPARATE_WINDOWS`]).
    /// Desligado, tudo segue a decisão 5 (todas em todas) e o dono só é
    /// contado.
    pub(super) separate: bool,
    /// A janela que tem de ganhar foco: a sessão que uma ação de fora (CLI,
    /// aviso, "Ir") ativou é de outra janela (Q7). Quem emite o layout tira.
    focus_request: Option<String>,
    /// As janelas da última usada para a mais antiga: o "Mover para a
    /// Janela N" ao fechar sugere a última usada (Q5).
    recent: Vec<String>,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            current: None,
            others: HashMap::new(),
            order: Vec::new(),
            gone: HashSet::new(),
            owners: Owners::default(),
            separate: super::SEPARATE_WINDOWS,
            focus_request: None,
            recent: Vec::new(),
        }
    }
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
        self.recent.retain(|w| w != label);
        self.recent.insert(0, label.to_string());
        match self.others.remove(label) {
            Some(Some(own)) if Some(own) != active => Some(own),
            _ => None,
        }
    }

    /// A janela `label` abriu (de novo): o foco dela volta a valer. Só a
    /// `main` do macOS reabre com o mesmo label — as outras nascem com um
    /// novo.
    pub fn reopened(&mut self, label: &str) {
        self.gone.remove(label);
    }

    /// As janelas `targets` da última usada para a mais antiga; as que
    /// nunca tiveram foco vêm depois, na ordem em que estavam (Q5: o
    /// "Mover" sugere a primeira).
    pub fn by_recent<T>(&self, targets: &mut [T], id: impl Fn(&T) -> &str) {
        let rank = |w: &str| {
            self.recent
                .iter()
                .position(|r| r == w)
                .unwrap_or(usize::MAX)
        };
        targets.sort_by_key(|t| rank(id(t)));
    }

    /// A janela fechou: esquece a sessão dela. A próxima a ganhar foco vira
    /// a da vez sem guardar nada.
    pub fn closed(&mut self, label: &str) {
        self.gone.insert(label.to_string());
        self.recent.retain(|w| w != label);
        self.others.remove(label);
        if self.current.as_deref() == Some(label) {
            self.current = None;
        }
    }

    /// Acerta as janelas com as sessões de agora: a que mostrava uma sessão
    /// que sumiu passa à vizinha; a que ficou sem sessão adota a primeira
    /// quando volta a haver uma.
    pub fn sync(&mut self, sessions: &[WorkspaceId]) {
        let home = self.current.clone();
        self.owners.sync(sessions, home.as_deref());
        if self.separate {
            self.sync_separate(sessions);
            return;
        }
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
        if self.separate {
            return self.settle_separate(origin, before, after, sessions);
        }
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
        let shown = if self.current.as_deref() == Some(label) {
            active
        } else if self.separate && self.owners.is_open(label) {
            // A janela que nunca foi a da vez não herda a do layout: a
            // primeira dela, ou nenhuma (a ⌘⇧N vazia).
            match self.others.get(label) {
                Some(own) => *own,
                None => return self.pick_own(label, None, &self.order),
            }
        } else {
            self.others.get(label).copied().unwrap_or(active)
        };
        if self.separate && !self.owns(label, shown) {
            return self.pick_own(label, shown, &self.order);
        }
        shown
    }

    /// [`Self::focus`] com a regra da janela separada: devolve
    /// `Some(sessão)` quando o layout tem de passar a ativa a `sessão`
    /// (`Some(None)`: a janela nova, vazia, fica sem sessão ativa).
    pub fn focus_to(
        &mut self,
        label: &str,
        active: Option<WorkspaceId>,
    ) -> Option<Option<WorkspaceId>> {
        let own = self.focus(label, active);
        if !self.separate || self.current.as_deref() != Some(label) {
            return own.map(Some);
        }
        let shown = own.or(active);
        if self.owns(label, shown) {
            return own.map(Some);
        }
        let pick = self.pick_own(label, shown, &self.order);
        (pick != active).then_some(pick)
    }

    /// A sessão `id`, escolhida na janela `label` (a lateral, a busca do ⌘P,
    /// o "Ir"): se é de outra janela, ela vai para lá e aquela ganha foco
    /// (Q1, Q7). Devolve se foi para outra janela — a de `label` não muda.
    pub fn route(&mut self, label: Option<&str>, id: WorkspaceId) -> bool {
        if !self.separate {
            return false;
        }
        let here = label.or(self.current.as_deref());
        let Some(owner) = self.owners.owner_of(id).map(str::to_string) else {
            return false;
        };
        // A dona é a da vez: quem chama ativa no layout (e pede o foco, se
        // veio de outra janela).
        if here == Some(owner.as_str())
            || self.gone.contains(&owner)
            || self.current.as_deref() == Some(owner.as_str())
        {
            return false;
        }
        self.others.insert(owner.clone(), Some(id));
        self.focus_request = Some(owner);
        true
    }

    /// A janela que tem de ganhar foco (Q7), uma vez.
    pub fn take_focus_request(&mut self) -> Option<String> {
        self.focus_request.take()
    }

    /// Pede o foco da janela `label` (Q7).
    pub fn request_focus(&mut self, label: &str) {
        self.focus_request = Some(label.to_string());
    }

    /// A janela da vez.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// A sessão é da janela `label` — ou a janela não está na conta (a
    /// janela de teste, o splash): essa vê tudo, como antes. Sem sessão
    /// também conta como dela (a janela vazia).
    fn owns(&self, label: &str, id: Option<WorkspaceId>) -> bool {
        let Some(id) = id else {
            return true;
        };
        !self.owners.is_open(label) || self.owners.owner_of(id) == Some(label)
    }

    /// A sessão a mostrar na janela `label` no lugar de `wanted`, que não é
    /// dela: a vizinha de `wanted` entre as dela (a mesma regra do
    /// registro), senão a primeira dela, senão nenhuma.
    fn pick_own(
        &self,
        label: &str,
        wanted: Option<WorkspaceId>,
        order: &[WorkspaceId],
    ) -> Option<WorkspaceId> {
        let own = self.owners.sessions_of(label, order);
        match wanted {
            Some(gone) if order.contains(&gone) => neighbor(order, gone, &own),
            _ => own.first().copied(),
        }
    }

    /// [`Self::sync`] com a janela separada: cada janela fora da vez fica
    /// numa sessão dela — a vizinha da que saiu (fechada ou movida), senão a
    /// primeira dela, senão nenhuma (a janela vazia).
    fn sync_separate(&mut self, sessions: &[WorkspaceId]) {
        let order = std::mem::take(&mut self.order);
        let mut moved = Vec::new();
        for (label, active) in &self.others {
            // A janela vazia que ganhou sessão (movida para ela) a mostra.
            let adopts = active.is_none() && !self.owners.sessions_of(label, sessions).is_empty();
            if adopts
                || !self.owns(label, *active)
                || active.is_some_and(|id| !sessions.contains(&id))
            {
                moved.push(label.clone());
            }
        }
        for label in moved {
            let wanted = self.others.get(&label).copied().flatten();
            let own = self.owners.sessions_of(&label, sessions);
            let pick = match wanted {
                Some(gone) if order.contains(&gone) => neighbor(&order, gone, &own),
                _ => own.first().copied(),
            };
            self.others.insert(label, pick);
        }
        self.order = sessions.to_vec();
    }

    /// [`Self::settle`] com a janela separada: as sessões novas são da
    /// janela de onde vieram (sem janela, da da vez); a ativação de uma
    /// sessão de outra janela vai para ela e pede o foco dela (Q7), sem
    /// mudar a da vez; e a da vez só mostra sessão dela.
    fn settle_separate(
        &mut self,
        origin: Option<&str>,
        before: Option<WorkspaceId>,
        after: Option<WorkspaceId>,
        sessions: &[WorkspaceId],
    ) -> Option<WorkspaceId> {
        let home = origin.map(str::to_string).or_else(|| self.current.clone());
        self.owners.sync(sessions, home.as_deref());
        let kept = before.filter(|id| sessions.contains(id));
        // Como sem a janela separada: a janela de onde veio vira a da vez,
        // menos quando a mutação fechou a sessão que a da vez mostrava.
        if let Some(window) = origin {
            if self.current.as_deref() != Some(window) && (before.is_none() || kept.is_some()) {
                self.focus(window, kept);
            }
        }
        let Some(here) = self.current.clone() else {
            return after;
        };
        // A sessão que a da vez mostrava sumiu: a vizinha entre as dela,
        // nunca outra janela.
        if before.is_some() && kept.is_none() {
            return if self.owns(&here, after) {
                after
            } else {
                let own = self.owners.sessions_of(&here, sessions);
                before
                    .and_then(|gone| {
                        self.order
                            .contains(&gone)
                            .then(|| neighbor(&self.order, gone, &own))
                    })
                    .flatten()
                    .or_else(|| own.first().copied())
            };
        }
        if after != kept {
            if let Some(id) = after {
                if self.route(Some(&here), id) {
                    return kept;
                }
            }
        }
        if self.owns(&here, after) {
            after
        } else {
            self.pick_own(&here, after, sessions)
        }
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

    /// Q5: o "Mover" ao fechar sugere a última janela usada; a que nunca
    /// teve foco vai para o fim, na ordem de antes.
    #[test]
    fn close_targets_start_with_the_last_used_window() {
        let mut w = Windows::default();
        w.focus("a", None);
        w.focus("c", None);
        w.focus("b", None);
        let mut targets = vec!["a", "d", "c"];
        w.by_recent(&mut targets, |t| t);
        assert_eq!(targets, ["c", "a", "d"]);
        w.closed("c");
        let mut targets = vec!["a", "c"];
        w.by_recent(&mut targets, |t| t);
        assert_eq!(targets, ["a", "c"]);
    }

    /// A regra de antes do item 21 (todas as sessões em toda janela), com
    /// a janela separada desligada à mão: o que estes testes fixam.
    fn decision_5() -> Windows {
        Windows {
            separate: false,
            ..Windows::default()
        }
    }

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
        let mut w = decision_5();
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
        let mut w = decision_5();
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
        let mut w = decision_5();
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
        let mut w = decision_5();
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
