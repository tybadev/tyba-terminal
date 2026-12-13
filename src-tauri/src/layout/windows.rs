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

use std::collections::HashMap;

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
}

impl Windows {
    /// A janela `label` passa a ser a da vez. A que era guarda `active` (a
    /// sessão ativa do layout agora). Devolve a sessão que o layout tem de
    /// ativar para mostrar a de `label`, se for outra.
    pub fn focus(&mut self, label: &str, active: Option<WorkspaceId>) -> Option<WorkspaceId> {
        if self.current.as_deref() == Some(label) {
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
        self.others.remove(label);
        if self.current.as_deref() == Some(label) {
            self.current = None;
        }
    }

    /// Acerta as janelas com as sessões de agora: a que mostrava uma sessão
    /// que sumiu passa à vizinha.
    pub fn sync(&mut self, sessions: &[WorkspaceId]) {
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
fn neighbor(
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
