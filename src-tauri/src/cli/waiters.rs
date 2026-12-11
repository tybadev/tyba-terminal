//! Quem espera o fim de um comando: o `tyba run --wait` e o `tyba wait`.
//!
//! A CLI registra o pane ANTES de digitar o comando (ou de olhar se há um
//! rodando); a thread de leitura do PTY, quando fecha um bloco (`133;D`),
//! entrega o primeiro bloco daquele pane a todos que esperam e tira os
//! registros. Pane que morre antes cancela: o canal cai e quem espera fica
//! sabendo. Sem ninguém esperando, `offer` não copia nada.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{LazyLock, Mutex};

/// O bloco que fechou, ainda cru: a redação acontece do lado da CLI, antes de
/// qualquer byte sair do app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub exit_code: Option<i32>,
    pub bytes: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
}

type Waiting = Vec<(u64, SyncSender<Done>)>;

static WAITERS: LazyLock<Mutex<HashMap<String, Waiting>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// Passa a esperar o próximo bloco de `session`. Vários podem esperar o mesmo
/// pane (um `run --wait` e um `wait`, dois `wait`): todos recebem o bloco. O
/// número devolvido é deste registro, para [`withdraw`].
pub fn register(session: &str) -> (u64, Receiver<Done>) {
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = sync_channel(1);
    if let Ok(mut map) = WAITERS.lock() {
        map.entry(session.to_string())
            .or_default()
            .push((ticket, tx));
    }
    (ticket, rx)
}

/// Quem registrou `ticket` desistiu; os outros do mesmo pane seguem.
pub fn withdraw(session: &str, ticket: u64) {
    if let Ok(mut map) = WAITERS.lock() {
        if let Some(list) = map.get_mut(session) {
            list.retain(|(t, _)| *t != ticket);
            if list.is_empty() {
                map.remove(session);
            }
        }
    }
}

/// O pane morreu: todos que esperavam recebem `Disconnected`.
pub fn cancel(session: &str) {
    if let Ok(mut map) = WAITERS.lock() {
        map.remove(session);
    }
}

/// Chamado a cada bloco fechado. `done` só roda (e copia os bytes) quando há
/// alguém esperando aquele pane.
pub fn offer(session: &str, done: impl FnOnce() -> Done) {
    let waiting = WAITERS.lock().ok().and_then(|mut map| map.remove(session));
    if let Some(list) = waiting {
        let done = done();
        for (_, tx) in list {
            let _ = tx.try_send(done.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(code: i32) -> Done {
        Done {
            exit_code: Some(code),
            bytes: b"oi".to_vec(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn the_first_block_goes_to_the_waiter_and_the_next_one_to_nobody() {
        let (_, rx) = register("w-first");
        offer("w-first", || done(3));
        assert_eq!(rx.recv().unwrap().exit_code, Some(3));
        let mut copied = false;
        offer("w-first", || {
            copied = true;
            done(4)
        });
        assert!(!copied, "sem ninguém esperando, nada é copiado");
    }

    #[test]
    fn cancel_wakes_the_waiter_with_a_disconnect() {
        let (_, rx) = register("w-cancel");
        cancel("w-cancel");
        assert!(rx.recv().is_err());
    }

    #[test]
    fn another_pane_does_not_answer() {
        let (_, rx) = register("w-a");
        offer("w-b", || done(0));
        assert!(rx.try_recv().is_err());
        cancel("w-a");
    }

    #[test]
    fn two_waiters_on_one_pane_both_get_the_block() {
        let (_, a) = register("w-two");
        let (_, b) = register("w-two");
        offer("w-two", || done(7));
        assert_eq!(a.recv().unwrap().exit_code, Some(7));
        assert_eq!(b.recv().unwrap().exit_code, Some(7));
    }

    #[test]
    fn withdraw_drops_only_that_waiter() {
        let (gone, a) = register("w-withdraw");
        let (_, b) = register("w-withdraw");
        withdraw("w-withdraw", gone);
        assert!(a.recv().is_err(), "quem desistiu fica sem canal");
        offer("w-withdraw", || done(2));
        assert_eq!(b.recv().unwrap().exit_code, Some(2));
    }
}
