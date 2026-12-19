//! Desfazer fechamento (2.2, item 12, decisão do dono de 2026-12-19).
//!
//! Fechar um pane ou uma aba local (pela tela ou pelo `tyba close`) não mata
//! na hora: o layout perde o pane, o lugar dele fica guardado
//! ([`tyba_registry::Hole`]) e a sessão POSIX do PTY para (`SIGSTOP` em cada
//! grupo, [`crate::pty::PtyPool::hold`]) — fechou, o agente não segue agindo
//! escondido. Por [`HOLD`] a tela oferece "Desfazer": `SIGCONT` e o pane volta
//! ao lugar. Prazo vencido, ⌘Q ou processo que morre na espera: o fechamento
//! de sempre (`dispose_shells`, `killpg`), depois de retomar — o que fica é
//! exatamente o que o fechamento de antes deixava.
//!
//! Vários fechados seguidos convivem, cada um com o seu prazo e o seu
//! desfazer. Guardado não vai ao layout salvo; as sessões guardadas ficam
//! anotadas no banco ([`KEY_PARKED`]) para o boot as encerrar se o app cair
//! (o daemon local seguraria o processo parado para sempre).
//!
//! Só onde há `SIGSTOP`: no Windows o `hold` falha e o fechamento é o de
//! sempre, sem oferta de desfazer.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use tyba_registry::Hole;
use uuid::Uuid;

use crate::session::SessionId;

/// Quanto tempo o fechado espera o "Desfazer".
pub const HOLD: Duration = Duration::from_secs(60);
/// Um pane ou uma aba acabou de ser guardado ([`Notice`]).
pub const EVENT_PARKED: &str = "layout://parked";
/// O guardado saiu da espera (desfeito, prazo, morte): o id dele.
pub const EVENT_UNPARKED: &str = "layout://unparked";
/// No banco: as sessões guardadas agora, em JSON. O boot encerra as que
/// achar (o app caiu no meio da espera).
pub const KEY_PARKED: &str = "parked_sessions";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    Pane,
    Tab,
}

/// O que a tela recebe para mostrar o toast com "Desfazer".
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notice {
    pub id: Uuid,
    pub what: What,
    pub hold_ms: u64,
}

pub struct Parked {
    pub id: Uuid,
    pub what: What,
    pub sessions: Vec<SessionId>,
    pub hole: Hole,
    pub deadline: Instant,
}

/// Os guardados à espera. Toda saída é por `take*`: quem tira é o único a
/// cuidar do item, então desfazer e prazo nunca agem duas vezes.
#[derive(Default)]
pub struct Book {
    items: Mutex<Vec<Parked>>,
}

impl Book {
    pub fn park(&self, what: What, sessions: Vec<SessionId>, hole: Hole, now: Instant) -> Uuid {
        let id = Uuid::new_v4();
        self.items.lock().push(Parked {
            id,
            what,
            sessions,
            hole,
            deadline: now + HOLD,
        });
        id
    }

    pub fn take(&self, id: Uuid) -> Option<Parked> {
        let mut items = self.items.lock();
        let at = items.iter().position(|p| p.id == id)?;
        Some(items.remove(at))
    }

    pub fn take_due(&self, now: Instant) -> Vec<Parked> {
        let mut items = self.items.lock();
        let (due, keep) = std::mem::take(&mut *items)
            .into_iter()
            .partition(|p| p.deadline <= now);
        *items = keep;
        due
    }

    /// O guardado que segura `session` (o processo dela morreu na espera).
    pub fn take_holding(&self, session: SessionId) -> Option<Parked> {
        let mut items = self.items.lock();
        let at = items.iter().position(|p| p.sessions.contains(&session))?;
        Some(items.remove(at))
    }

    pub fn take_all(&self) -> Vec<Parked> {
        std::mem::take(&mut *self.items.lock())
    }

    pub fn holds(&self, session: SessionId) -> bool {
        self.items
            .lock()
            .iter()
            .any(|p| p.sessions.contains(&session))
    }

    pub fn sessions(&self) -> Vec<SessionId> {
        self.items
            .lock()
            .iter()
            .flat_map(|p| p.sessions.iter().copied())
            .collect()
    }
}

/// Os guardados do app.
pub static BOOK: LazyLock<Book> = LazyLock::new(Book::default);

/// A sessão está guardada: sem aviso de "agente parou" e fora do `tyba ls`.
pub fn holds(session: SessionId) -> bool {
    BOOK.holds(session)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Parked(Notice),
    Gone(Uuid),
}

/// O que a máquina pede ao resto do app (no app, `lib.rs`; nos testes, um
/// falso que anota).
pub trait Hands {
    /// `SIGSTOP` (`stop`) ou `SIGCONT` na sessão POSIX do PTY.
    fn hold(&self, session: SessionId, stop: bool) -> Result<(), String>;
    /// O fechamento de sempre: `killpg` e limpeza.
    fn dispose(&self, sessions: &[SessionId]);
    fn put_back(&self, hole: Hole) -> Result<(), String>;
    /// As sessões guardadas agora ([`KEY_PARKED`]).
    fn remember(&self, parked: &[SessionId]);
    fn notify(&self, event: Event);
}

/// Guarda o que o layout acabou de tirar. Se alguma sessão não para (o
/// processo saiu, sessão sem pid aqui, Windows), retoma as que pararam e
/// fecha como sempre: sem oferta de desfazer (`None`).
pub fn park(
    book: &Book,
    hands: &impl Hands,
    what: What,
    sessions: Vec<SessionId>,
    hole: Hole,
    now: Instant,
) -> Option<Uuid> {
    for (i, s) in sessions.iter().enumerate() {
        if hands.hold(*s, true).is_err() {
            for stopped in &sessions[..i] {
                let _ = hands.hold(*stopped, false);
            }
            hands.dispose(&sessions);
            return None;
        }
    }
    let id = book.park(what, sessions, hole, now);
    hands.remember(&book.sessions());
    hands.notify(Event::Parked(Notice {
        id,
        what,
        hold_ms: HOLD.as_millis() as u64,
    }));
    Some(id)
}

/// "Desfazer": retoma e recoloca. Sem o item (o prazo venceu, o processo
/// morreu), recusa.
pub fn undo(book: &Book, hands: &impl Hands, id: Uuid) -> Result<(), String> {
    let item = book.take(id).ok_or("o prazo para desfazer acabou")?;
    hands.remember(&book.sessions());
    for s in &item.sessions {
        let _ = hands.hold(*s, false);
    }
    let placed = hands.put_back(item.hole);
    if placed.is_err() {
        hands.dispose(&item.sessions);
    }
    hands.notify(Event::Gone(id));
    placed
}

/// O fim da espera sem desfazer: retoma e fecha pelo caminho de sempre.
fn finish(hands: &impl Hands, item: Parked) {
    for s in &item.sessions {
        let _ = hands.hold(*s, false);
    }
    hands.dispose(&item.sessions);
    hands.notify(Event::Gone(item.id));
}

/// Fecha de vez os guardados cujo prazo venceu. Devolve quantos.
pub fn expire(book: &Book, hands: &impl Hands, now: Instant) -> usize {
    let due = book.take_due(now);
    if due.is_empty() {
        return 0;
    }
    hands.remember(&book.sessions());
    let n = due.len();
    for item in due {
        finish(hands, item);
    }
    n
}

/// O processo de `session` saiu durante a espera: o guardado dela fecha de
/// vez (as outras sessões dele junto). `false` se ela não estava guardada.
pub fn exited(book: &Book, hands: &impl Hands, session: SessionId) -> bool {
    let Some(item) = book.take_holding(session) else {
        return false;
    };
    hands.remember(&book.sessions());
    finish(hands, item);
    true
}

/// ⌘Q: tudo o que espera fecha de vez.
pub fn end_all(book: &Book, hands: &impl Hands) {
    let all = book.take_all();
    if all.is_empty() {
        return;
    }
    hands.remember(&[]);
    for item in all {
        finish(hands, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tyba_registry::{Layout, SplitKind, Tag};

    /// Anota o que a máquina pediu; o layout é um de verdade.
    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        layout: RefCell<Layout>,
        refuse_stop: Option<SessionId>,
        remembered: RefCell<Vec<SessionId>>,
        events: RefCell<Vec<Event>>,
    }

    impl Hands for Fake {
        fn hold(&self, session: SessionId, stop: bool) -> Result<(), String> {
            if stop && self.refuse_stop == Some(session) {
                return Err("saiu".into());
            }
            let sig = if stop { "STOP" } else { "CONT" };
            self.log.borrow_mut().push(format!("{sig} {session}"));
            Ok(())
        }
        fn dispose(&self, sessions: &[SessionId]) {
            for s in sessions {
                self.log.borrow_mut().push(format!("KILL {s}"));
            }
        }
        fn put_back(&self, hole: Hole) -> Result<(), String> {
            self.log.borrow_mut().push("PUT".into());
            self.layout
                .borrow_mut()
                .put_back(hole)
                .map_err(|e| e.to_string())
        }
        fn remember(&self, parked: &[SessionId]) {
            *self.remembered.borrow_mut() = parked.to_vec();
        }
        fn notify(&self, event: Event) {
            self.events.borrow_mut().push(event);
        }
    }

    impl Fake {
        fn log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.borrow_mut())
        }
    }

    /// Uma sessão com dois panes lado a lado; devolve (pane a fechar, PTY dele).
    fn two_panes(fake: &Fake) -> (tyba_registry::PaneId, SessionId) {
        let mut l = fake.layout.borrow_mut();
        let first = Uuid::new_v4();
        let s = l
            .create_session("dev", None, first, Tag::default())
            .unwrap();
        let a = l.locate_pty(first).unwrap().2;
        let pty = Uuid::new_v4();
        let b = l.split_pane(a, SplitKind::V, pty).unwrap();
        assert_eq!(l.locate_pty(pty).map(|p| p.0), Some(s));
        (b, pty)
    }

    fn take(fake: &Fake, pane: tyba_registry::PaneId) -> (Vec<SessionId>, Hole) {
        fake.layout.borrow_mut().take_pane(pane).unwrap()
    }

    #[test]
    fn park_stops_and_undo_resumes_and_puts_back_in_place() {
        let (book, fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let before = fake.layout.borrow().clone();
        let (sessions, hole) = take(&fake, pane);
        let now = Instant::now();

        let id = park(&book, &fake, What::Pane, sessions, hole, now).unwrap();
        assert_eq!(fake.log(), [format!("STOP {pty}")]);
        assert!(book.holds(pty));
        assert_eq!(*fake.remembered.borrow(), [pty]);
        assert_eq!(
            fake.events.borrow()[0],
            Event::Parked(Notice {
                id,
                what: What::Pane,
                hold_ms: 60_000
            })
        );

        undo(&book, &fake, id).unwrap();
        assert_eq!(fake.log(), [format!("CONT {pty}"), "PUT".into()]);
        assert!(!book.holds(pty));
        assert!(fake.remembered.borrow().is_empty());
        assert_eq!(fake.events.borrow()[1], Event::Gone(id));
        let after = fake.layout.borrow();
        assert_eq!(after.sessions[0].tabs, before.sessions[0].tabs);
        // De novo: o item já saiu.
        drop(after);
        assert!(undo(&book, &fake, id).is_err());
    }

    #[test]
    fn a_changed_split_puts_back_as_a_new_tab() {
        let (book, fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let (sessions, hole) = take(&fake, pane);
        let id = park(&book, &fake, What::Pane, sessions, hole, Instant::now()).unwrap();
        {
            let mut l = fake.layout.borrow_mut();
            let left = l.sessions[0].tabs[0].active_pane.unwrap();
            l.split_pane(left, SplitKind::H, Uuid::new_v4()).unwrap();
        }
        undo(&book, &fake, id).unwrap();
        let l = fake.layout.borrow();
        assert_eq!(l.sessions[0].tabs.len(), 2);
        assert_eq!(l.sessions[0].tabs[1].ptys(), [pty]);
    }

    #[test]
    fn the_deadline_resumes_and_closes_by_the_usual_path() {
        let (book, fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let (sessions, hole) = take(&fake, pane);
        let now = Instant::now();
        let id = park(&book, &fake, What::Pane, sessions, hole, now).unwrap();
        fake.log();

        assert_eq!(expire(&book, &fake, now + HOLD - Duration::from_secs(1)), 0);
        assert!(fake.log().is_empty(), "antes do prazo nada acontece");
        assert_eq!(expire(&book, &fake, now + HOLD), 1);
        assert_eq!(fake.log(), [format!("CONT {pty}"), format!("KILL {pty}")]);
        assert!(!book.holds(pty));
        assert!(fake.remembered.borrow().is_empty());
        assert_eq!(fake.events.borrow().last(), Some(&Event::Gone(id)));
        assert!(undo(&book, &fake, id).is_err(), "venceu: sem desfazer");
    }

    #[test]
    fn a_process_dying_while_parked_closes_its_item() {
        let (book, fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let (sessions, hole) = take(&fake, pane);
        let id = park(&book, &fake, What::Pane, sessions, hole, Instant::now()).unwrap();
        fake.log();

        assert!(!exited(&book, &fake, Uuid::new_v4()), "outra sessão: nada");
        assert!(exited(&book, &fake, pty));
        assert_eq!(fake.log(), [format!("CONT {pty}"), format!("KILL {pty}")]);
        assert_eq!(fake.events.borrow().last(), Some(&Event::Gone(id)));
        assert!(undo(&book, &fake, id).is_err());
    }

    #[test]
    fn several_in_a_row_each_keep_their_own_deadline_and_undo() {
        let (book, fake) = (Book::default(), Fake::default());
        let mut parked = Vec::new();
        let start = Instant::now();
        for i in 0..3 {
            let (pane, pty) = two_panes(&fake);
            let (sessions, hole) = take(&fake, pane);
            let at = start + Duration::from_secs(10 * i);
            let id = park(&book, &fake, What::Pane, sessions, hole, at).unwrap();
            parked.push((id, pty));
        }
        assert_eq!(fake.remembered.borrow().len(), 3);
        fake.log();

        // O do meio volta; o primeiro vence; o último segue esperando.
        undo(&book, &fake, parked[1].0).unwrap();
        assert_eq!(fake.log(), [format!("CONT {}", parked[1].1), "PUT".into()]);
        assert_eq!(
            expire(&book, &fake, start + HOLD + Duration::from_secs(5)),
            1
        );
        assert_eq!(
            fake.log(),
            [
                format!("CONT {}", parked[0].1),
                format!("KILL {}", parked[0].1)
            ]
        );
        assert!(book.holds(parked[2].1));
        assert_eq!(*fake.remembered.borrow(), [parked[2].1]);

        end_all(&book, &fake);
        assert_eq!(
            fake.log(),
            [
                format!("CONT {}", parked[2].1),
                format!("KILL {}", parked[2].1)
            ]
        );
        assert!(fake.remembered.borrow().is_empty());
    }

    /// Uma aba com dois panes: um que não para (saiu, Windows) e a aba
    /// fecha como sempre, sem desfazer — e o que já parou é retomado antes.
    #[test]
    fn a_session_that_does_not_stop_closes_as_before() {
        let (book, mut fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let tab = fake.layout.borrow().sessions[0].tabs[0].id;
        let _ = pane;
        let (sessions, hole) = fake.layout.borrow_mut().take_tab(tab).unwrap();
        assert_eq!(sessions.len(), 2);
        fake.refuse_stop = Some(pty);
        let first = sessions[0];
        assert_eq!(
            park(&book, &fake, What::Tab, sessions, hole, Instant::now()),
            None
        );
        assert_eq!(
            fake.log(),
            [
                format!("STOP {first}"),
                format!("CONT {first}"),
                format!("KILL {first}"),
                format!("KILL {pty}")
            ]
        );
        assert!(fake.events.borrow().is_empty(), "sem toast");
        assert!(book.sessions().is_empty());
    }
}
