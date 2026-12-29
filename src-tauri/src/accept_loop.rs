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

#[cfg(unix)]
pub use unix::{socket_id, wake, Incoming};

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    /// `accept` que o `stop` acorda sem depender do path do socket.
    ///
    /// O aviso antigo era um `UnixStream::connect(socket_path)`, e o
    /// `accept()` bloqueante só acordava se essa conexão chegasse NESTE
    /// listener. Bastava ela falhar (arquivo de socket apagado, fds
    /// esgotados) ou cair no listener de outro servidor que religou no mesmo
    /// path para a accept-thread dormir para sempre — e o `join()` do `stop`
    /// com ela. Aqui a thread espera no `poll` o listener E a ponta de um
    /// par de sockets que só o `stop` encerra ([`wake`]): acordar não abre
    /// fd nem passa pelo sistema de arquivos, então não tem como falhar nem
    /// errar de dono.
    pub struct Incoming {
        pub listener: UnixListener,
        pub wake: UnixStream,
    }

    impl Iterator for Incoming {
        type Item = io::Result<UnixStream>;

        fn next(&mut self) -> Option<Self::Item> {
            loop {
                let mut fds = [
                    libc::pollfd {
                        fd: self.listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `fds` é um array válido de 2 `pollfd` vivo durante
                // a chamada, e os dois fds pertencem a `self`.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
                if fds[1].revents != 0 {
                    return None;
                }
                // O listener é não-bloqueante: se o cliente desistiu entre o
                // `poll` e o `accept`, volta para o `poll` em vez de dormir
                // num `accept` que o `stop` não alcança.
                match self.listener.accept() {
                    Ok((stream, _)) => return Some(stream.set_nonblocking(false).map(|()| stream)),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Some(Err(err)),
                }
            }
        }
    }

    /// O aviso de parada: recebe a ponta que o servidor guardou.
    ///
    /// É um `shutdown`, não só soltar o fd. No macOS o `socketpair` da std
    /// só vira `CLOEXEC` numa segunda chamada, e um filho aberto por outra
    /// thread nessa janela herda uma cópia da ponta: fechar a nossa não
    /// encerraria o socket, e a accept-thread dormiria até esse filho sair.
    /// O `shutdown` vale para o socket, com quantas cópias do fd houver.
    pub fn wake(end: UnixStream) {
        let _ = end.shutdown(std::net::Shutdown::Both);
    }

    /// `(dev, ino)` do arquivo de socket em `path`: o servidor guarda o do
    /// arquivo que criou e só apaga o path enquanto ele ainda for esse.
    pub fn socket_id(path: &Path) -> Option<(u64, u64)> {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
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

    /// No macOS o `socketpair` da std só vira `CLOEXEC` numa segunda
    /// chamada: um filho aberto por outra thread nessa janela herda a ponta
    /// de acordar e a mantém aberta enquanto viver.
    #[cfg(unix)]
    #[test]
    fn the_stop_wakes_the_accept_thread_while_a_copy_of_the_wake_end_lives() {
        use std::os::unix::net::{UnixListener, UnixStream};

        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("s.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (end, wake_rx) = UnixStream::pair().unwrap();
        let _inherited = end.try_clone().unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut incoming = Incoming {
                listener,
                wake: wake_rx,
            };
            let _ = tx.send(incoming.next().is_none());
        });
        wake(end);

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "a accept-thread não acordou com uma cópia da ponta ainda aberta"
        );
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
