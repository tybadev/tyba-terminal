//! Laço de `accept` dos servidores de socket local (hooks e CLI).
//!
//! Um erro no `accept` não pode derrubar o servidor: `EMFILE` com muitos fds
//! abertos ou `ECONNABORTED` de um cliente que desistiu são passageiros, e
//! sair do laço deixava o TYBA surdo aos hooks (ou à CLI) até reiniciar o
//! app, sem aviso. Só o desligamento pedido encerra o laço.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Espera depois de um erro de `accept`, para não girar a CPU enquanto a
/// causa (fds esgotados, por exemplo) não passa.
const BACKOFF: Duration = Duration::from_millis(50);

pub fn serve<S>(
    incoming: impl Iterator<Item = std::io::Result<S>>,
    shutdown: &AtomicBool,
    mut on_conn: impl FnMut(S),
) {
    for stream in incoming {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match stream {
            Ok(stream) => on_conn(stream),
            Err(_) => std::thread::sleep(BACKOFF),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn erro_no_accept_nao_derruba_o_servidor() {
        let shutdown = AtomicBool::new(false);
        let incoming = vec![
            Err(io::Error::from_raw_os_error(24)), // EMFILE
            Ok(1),
            Err(io::Error::new(io::ErrorKind::ConnectionAborted, "desistiu")),
            Ok(2),
        ];
        let mut atendidas = Vec::new();
        serve(incoming.into_iter(), &shutdown, |s| atendidas.push(s));
        assert_eq!(atendidas, vec![1, 2]);
    }

    #[test]
    fn desligamento_encerra_o_laco() {
        let shutdown = AtomicBool::new(true);
        let mut atendidas = Vec::new();
        serve(vec![Ok(1)].into_iter(), &shutdown, |s: i32| {
            atendidas.push(s)
        });
        assert!(atendidas.is_empty());
    }
}
