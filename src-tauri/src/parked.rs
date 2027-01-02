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
use serde::{Deserialize, Serialize};
use tyba_registry::{Hole, Spot};
use uuid::Uuid;

use crate::session::SessionId;

/// Quanto tempo o fechado espera o "Desfazer" — e o toast fica na tela, que
/// some quando o prazo vence. Eram 60s: o toast parecia preso (dono,
/// 2027-01-01).
pub const HOLD: Duration = Duration::from_secs(5);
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
    /// O pane fechado (no fechamento de pane), que volta com o mesmo id no
    /// lugar: a tela solta a marca de "fechando" dele.
    pub pane: Option<Uuid>,
    pub hold_ms: u64,
    /// A janela (item 21) dona do que fechou: o toast vai só a ela, e o
    /// "Desfazer" sai de lá. `None`: a todas (janela separada desligada, ou
    /// sem dono conhecido).
    #[serde(skip)]
    pub window: Option<String>,
}

/// O pane que o fechamento de pane tirou, pelo buraco.
fn closed_pane(what: What, hole: &Hole) -> Option<Uuid> {
    match (&hole.spot, what) {
        (Spot::Pane { pane, .. }, _) => Some(*pane),
        (Spot::Tab { tab, .. }, What::Pane) => tab.root.as_ref().map(|r| r.first_leaf()),
        (Spot::Tab { .. }, What::Tab) => None,
    }
}

pub struct Parked {
    pub id: Uuid,
    pub what: What,
    pub sessions: Vec<SessionId>,
    pub hole: Hole,
    pub deadline: Instant,
}

/// Os guardados à espera. Toda saída é por `take*`: quem tira é o único a
/// cuidar do item, então desfazer e prazo nunca agem duas vezes. Toda
/// mudança anota a lista no banco (`remember`) ainda sob o lock: a lista
/// gravada é sempre a do estado daquele momento.
#[derive(Default)]
pub struct Book {
    items: Mutex<Vec<Parked>>,
}

type Remember<'a> = &'a dyn Fn(&[SessionId]);

fn sessions_of(items: &[Parked]) -> Vec<SessionId> {
    items
        .iter()
        .flat_map(|p| p.sessions.iter().copied())
        .collect()
}

impl Book {
    fn edit<R>(&self, remember: Remember, f: impl FnOnce(&mut Vec<Parked>) -> R) -> R {
        let mut items = self.items.lock();
        let before = sessions_of(&items);
        let out = f(&mut items);
        let after = sessions_of(&items);
        if after != before {
            remember(&after);
        }
        out
    }

    fn park(
        &self,
        remember: Remember,
        what: What,
        sessions: Vec<SessionId>,
        hole: Hole,
        now: Instant,
    ) -> Uuid {
        let id = Uuid::new_v4();
        self.edit(remember, |items| {
            items.push(Parked {
                id,
                what,
                sessions,
                hole,
                deadline: now + HOLD,
            })
        });
        id
    }

    fn take(&self, remember: Remember, id: Uuid) -> Option<Parked> {
        self.edit(remember, |items| {
            let at = items.iter().position(|p| p.id == id)?;
            Some(items.remove(at))
        })
    }

    fn take_due(&self, remember: Remember, now: Instant) -> Vec<Parked> {
        self.edit(remember, |items| {
            let (due, keep) = std::mem::take(items)
                .into_iter()
                .partition(|p| p.deadline <= now);
            *items = keep;
            due
        })
    }

    /// O guardado que segura `session` (o processo dela morreu na espera).
    fn take_holding(&self, remember: Remember, session: SessionId) -> Option<Parked> {
        self.edit(remember, |items| {
            let at = items.iter().position(|p| p.sessions.contains(&session))?;
            Some(items.remove(at))
        })
    }

    fn take_all(&self, remember: Remember) -> Vec<Parked> {
        self.edit(remember, std::mem::take)
    }

    pub fn holds(&self, session: SessionId) -> bool {
        self.items
            .lock()
            .iter()
            .any(|p| p.sessions.contains(&session))
    }

    pub fn sessions(&self) -> Vec<SessionId> {
        sessions_of(&self.items.lock())
    }
}

/// Os guardados do app.
pub static BOOK: LazyLock<Book> = LazyLock::new(Book::default);

/// A sessão está guardada: sem aviso de "agente parou", fora do `tyba ls`,
/// do "Encerrar todas" e da pergunta do ⌘Q.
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
    /// O descarte falhou no meio: `SIGKILL` direto na sessão POSIX, sem
    /// limpeza. Nunca fica processo retomado e vivo.
    fn kill_now(&self, sessions: &[SessionId]);
    fn put_back(&self, hole: Hole) -> Result<(), String>;
    /// As sessões guardadas agora por esta instância ([`KEY_PARKED`]).
    /// Chamado sob o lock do [`Book`].
    fn remember(&self, parked: &[SessionId]);
    fn notify(&self, event: Event);
}

/// Guarda o que o layout acabou de tirar. Se alguma sessão não para (o
/// processo saiu, líder que não dá para confirmar, Windows), retoma as que
/// pararam e fecha como sempre: sem oferta de desfazer (`None`).
pub fn park(
    book: &Book,
    hands: &impl Hands,
    what: What,
    sessions: Vec<SessionId>,
    hole: Hole,
    window: Option<String>,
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
    let pane = closed_pane(what, &hole);
    let id = book.park(&|s| hands.remember(s), what, sessions, hole, now);
    hands.notify(Event::Parked(Notice {
        id,
        what,
        pane,
        hold_ms: HOLD.as_millis() as u64,
        window,
    }));
    Some(id)
}

/// "Desfazer": retoma e recoloca. Sem o item (já desfeito, o prazo venceu,
/// o processo morreu), recusa.
pub fn undo(book: &Book, hands: &impl Hands, id: Uuid) -> Result<(), String> {
    let item = book.take(&|s| hands.remember(s), id).ok_or(GONE)?;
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

/// A recusa do [`undo`] sem item: a tela a ignora (o segundo clique).
pub const GONE: &str = "parked.gone";

/// O fim da espera sem desfazer: retoma e fecha pelo caminho de sempre. Se
/// isso falhar no meio (pânico), `SIGKILL` direto: o item retomado nunca
/// fica vivo.
fn finish(hands: &impl Hands, item: Parked) {
    let Parked { id, sessions, .. } = item;
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for s in &sessions {
            let _ = hands.hold(*s, false);
        }
        hands.dispose(&sessions);
    }));
    if done.is_err() {
        hands.kill_now(&sessions);
    }
    hands.notify(Event::Gone(id));
}

/// Fecha de vez os guardados cujo prazo venceu. Devolve quantos.
pub fn expire(book: &Book, hands: &impl Hands, now: Instant) -> usize {
    let due = book.take_due(&|s| hands.remember(s), now);
    let n = due.len();
    for item in due {
        finish(hands, item);
    }
    n
}

/// O processo de `session` saiu durante a espera: o guardado dela fecha de
/// vez (as outras sessões dele junto). `false` se ela não estava guardada.
pub fn exited(book: &Book, hands: &impl Hands, session: SessionId) -> bool {
    let Some(item) = book.take_holding(&|s| hands.remember(s), session) else {
        return false;
    };
    finish(hands, item);
    true
}

/// ⌘Q: tudo o que espera fecha de vez.
pub fn end_all(book: &Book, hands: &impl Hands) {
    for item in book.take_all(&|s| hands.remember(s)) {
        finish(hands, item);
    }
}

// ---- a anotação no banco, por instância ----

/// Quem guardou: o pid e o início do processo do app (o pid sozinho pode
/// ter voltado para outro processo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub pid: u32,
    pub start: Option<u64>,
}

/// Uma linha de [`KEY_PARKED`]: o que uma instância guardou. Sem `owner`: a
/// anotação de antes (só a lista), de dono desconhecido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub owner: Option<Owner>,
    pub sessions: Vec<SessionId>,
}

/// Lê [`KEY_PARKED`]. A forma antiga (uma lista solta) vira uma linha sem
/// dono; lixo vira nada.
pub fn parse_entries(json: &str) -> Vec<Entry> {
    if let Ok(entries) = serde_json::from_str::<Vec<Entry>>(json) {
        return entries;
    }
    match serde_json::from_str::<Vec<SessionId>>(json) {
        Ok(sessions) if !sessions.is_empty() => vec![Entry {
            owner: None,
            sessions,
        }],
        _ => Vec::new(),
    }
}

/// Troca a linha de `me` pelas `sessions` dele (sem nenhuma, a linha sai);
/// as das outras instâncias ficam como estão.
pub fn with_own(mut entries: Vec<Entry>, me: &Owner, sessions: &[SessionId]) -> Vec<Entry> {
    entries.retain(|e| e.owner.as_ref() != Some(me));
    if !sessions.is_empty() {
        entries.push(Entry {
            owner: Some(me.clone()),
            sessions: sessions.to_vec(),
        });
    }
    entries
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alive {
    Yes,
    No,
    /// Não dá para saber (sem o início do processo, ou sem dono).
    Unknown,
}

/// O boot depois de uma queda: o que encerrar e o que deixar anotado. Dono
/// vivo (outra instância aberta, como o TYBA Dev de uso ao lado do build de
/// teste) fica intocado. Dono morto: encerra. Dono que não dá para saber:
/// encerra só se não há outra instância aberta — o critério do
/// `orphans_to_kill`; havendo, nada morre e a linha fica para o próximo boot.
pub fn left_behind(
    entries: Vec<Entry>,
    alive: impl Fn(&Owner) -> Alive,
    another_instance: impl FnOnce() -> bool,
) -> (Vec<SessionId>, Vec<Entry>) {
    let mut another = Some(another_instance);
    let mut other_open = None;
    let mut end = Vec::new();
    let mut keep = Vec::new();
    for entry in entries {
        let state = entry.owner.as_ref().map_or(Alive::Unknown, &alive);
        let dead = match state {
            Alive::Yes => false,
            Alive::No => true,
            Alive::Unknown => {
                !*other_open.get_or_insert_with(|| another.take().is_none_or(|f| f()))
            }
        };
        if dead {
            end.extend(entry.sessions);
        } else {
            keep.push(entry);
        }
    }
    (end, keep)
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
        panic_dispose: bool,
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
            if self.panic_dispose {
                panic!("descarte quebrado");
            }
            for s in sessions {
                self.log.borrow_mut().push(format!("KILL {s}"));
            }
        }
        fn kill_now(&self, sessions: &[SessionId]) {
            for s in sessions {
                self.log.borrow_mut().push(format!("SIGKILL {s}"));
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

        let id = park(&book, &fake, What::Pane, sessions, hole, None, now).unwrap();
        assert_eq!(fake.log(), [format!("STOP {pty}")]);
        assert!(book.holds(pty));
        assert_eq!(*fake.remembered.borrow(), [pty]);
        assert_eq!(
            fake.events.borrow()[0],
            Event::Parked(Notice {
                id,
                what: What::Pane,
                pane: Some(pane),
                hold_ms: HOLD.as_millis() as u64,
                window: None,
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
        let id = park(
            &book,
            &fake,
            What::Pane,
            sessions,
            hole,
            None,
            Instant::now(),
        )
        .unwrap();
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
        let id = park(&book, &fake, What::Pane, sessions, hole, None, now).unwrap();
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
        let id = park(
            &book,
            &fake,
            What::Pane,
            sessions,
            hole,
            None,
            Instant::now(),
        )
        .unwrap();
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
            let id = park(&book, &fake, What::Pane, sessions, hole, None, at).unwrap();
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
            park(
                &book,
                &fake,
                What::Tab,
                sessions,
                hole,
                None,
                Instant::now()
            ),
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

    /// O descarte que entra em pânico no fim do prazo: o item já retomado
    /// leva SIGKILL direto, e a espera dos outros segue.
    #[test]
    fn a_broken_dispose_still_kills_the_resumed_item() {
        let (book, mut fake) = (Book::default(), Fake::default());
        let (pane, pty) = two_panes(&fake);
        let (sessions, hole) = take(&fake, pane);
        let now = Instant::now();
        park(&book, &fake, What::Pane, sessions, hole, None, now).unwrap();
        fake.log();
        fake.panic_dispose = true;
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let n = expire(&book, &fake, now + HOLD);
        std::panic::set_hook(hook);
        assert_eq!(n, 1);
        assert_eq!(
            fake.log(),
            [format!("CONT {pty}"), format!("SIGKILL {pty}")]
        );
        assert!(!book.holds(pty));
    }

    #[test]
    fn a_second_undo_is_gone() {
        let (book, fake) = (Book::default(), Fake::default());
        let (pane, _) = two_panes(&fake);
        let (sessions, hole) = take(&fake, pane);
        let id = park(
            &book,
            &fake,
            What::Pane,
            sessions,
            hole,
            None,
            Instant::now(),
        )
        .unwrap();
        undo(&book, &fake, id).unwrap();
        assert_eq!(undo(&book, &fake, id), Err(GONE.to_string()));
    }

    fn owner(pid: u32) -> Owner {
        Owner {
            pid,
            start: Some(u64::from(pid) * 10),
        }
    }

    #[test]
    fn entries_keep_each_instance_apart() {
        let (a, b) = (owner(100), owner(200));
        let (s1, s2, s3) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let entries = with_own(Vec::new(), &a, &[s1]);
        let entries = with_own(entries, &b, &[s2, s3]);
        let entries = with_own(entries, &a, &[]);
        assert_eq!(
            entries,
            [Entry {
                owner: Some(b.clone()),
                sessions: vec![s2, s3]
            }]
        );
        let json = serde_json::to_string(&entries).unwrap();
        assert_eq!(parse_entries(&json), entries);
        // A forma de antes: lista solta, sem dono.
        let old = serde_json::to_string(&[s1]).unwrap();
        assert_eq!(
            parse_entries(&old),
            [Entry {
                owner: None,
                sessions: vec![s1]
            }]
        );
        assert!(parse_entries("[]").is_empty());
        assert!(parse_entries("lixo").is_empty());
    }

    /// O boot (`end_parked_left_behind`): dono morto encerra; vivo fica
    /// intocado; sem saber o dono, com outra instância aberta, nada morre.
    #[test]
    fn left_behind_ends_only_what_a_dead_instance_parked() {
        let (dead, alive, unknown) = (
            owner(1),
            owner(2),
            Owner {
                pid: 3,
                start: None,
            },
        );
        let (d, a, u, o) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let entries = vec![
            Entry {
                owner: Some(dead.clone()),
                sessions: vec![d],
            },
            Entry {
                owner: Some(alive.clone()),
                sessions: vec![a],
            },
            Entry {
                owner: Some(unknown.clone()),
                sessions: vec![u],
            },
            Entry {
                owner: None,
                sessions: vec![o],
            },
        ];
        let liveness = |o: &Owner| match o.pid {
            1 => Alive::No,
            2 => Alive::Yes,
            _ => Alive::Unknown,
        };

        // Outra instância aberta: só o da morta encerra.
        let asked = std::cell::Cell::new(0);
        let (end, keep) = left_behind(entries.clone(), liveness, || {
            asked.set(asked.get() + 1);
            true
        });
        assert_eq!(end, [d]);
        assert_eq!(keep.len(), 3);
        assert_eq!(asked.get(), 1, "pergunta uma vez só");
        assert!(keep.iter().any(|e| e.sessions == [a]));

        // Ninguém mais aberto: o de dono desconhecido também encerra; o vivo
        // nunca.
        let (end, keep) = left_behind(entries, liveness, || false);
        assert_eq!(end, [d, u, o]);
        assert_eq!(
            keep,
            [Entry {
                owner: Some(alive),
                sessions: vec![a]
            }]
        );
    }
}
