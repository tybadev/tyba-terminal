//! Leitura de socket Unix que espera no `poll` antes de cada `recv`.
//!
//! No macOS, um `shutdown` que chega bem quando a thread está ENTRANDO no
//! `recv` bloqueante perde o aviso: o fim do fluxo fica marcado no socket,
//! mas o `recv` segue dormindo enquanto o par mantiver o fd aberto. Vale
//! para o `shutdown` do par e para o feito no MESMO socket, por um clone,
//! de outra thread; um segundo `shutdown` não solta, o `close` do par solta
//! (medido no 27.3, num par de sockets: 25 a 60 presas em 20 mil; com
//! `poll` antes, 0 em 40 mil). O `poll` confere o estado ao entrar, então
//! vê o fim já marcado.
//!
//! O `poll` espera sem prazo: só serve a leitura que não depende do
//! `set_read_timeout` do socket (quem lê com prazo tira o prazo antes de
//! passar a ler por aqui).

use std::io::{BufReader, Read};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;

/// Espera o socket ter o que ler ou acabar.
pub fn wait_readable(stream: &UnixStream) {
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Um sinal no meio (EINTR) repete: seguir dali para o `read` reabriria a
    // janela. Qualquer outro erro, o `read` decide.
    loop {
        // SAFETY: um `pollfd` válido, do socket vivo durante a chamada.
        let ready = unsafe { libc::poll(&mut fd, 1, -1) };
        if ready >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
}

/// O socket lido direto (bombas que copiam de um lado para o outro).
pub struct Woken(pub UnixStream);

impl Read for Woken {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        wait_readable(&self.0);
        self.0.read(buf)
    }
}

/// O socket lido por um `BufReader` (leitura de quadros): só espera quando o
/// buffer está vazio, que é quando o `read` vai ao socket.
pub struct WokenRead<'a>(pub &'a mut BufReader<UnixStream>);

impl Read for WokenRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.0.buffer().is_empty() {
            wait_readable(self.0.get_ref());
        }
        self.0.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// O par faz `shutdown` bem quando a leitura começa — a corrida em que o
    /// `recv` puro do macOS perde o fim do fluxo. Cada volta tem de ver o
    /// fim; sem o `poll`, alguma das 2000 fica presa.
    fn sees_a_racing_shutdown(read: fn(UnixStream) -> Option<usize>) {
        for round in 0..2000 {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(read(theirs));
            });
            // Atraso variado, para o `shutdown` cair antes, durante e
            // depois da entrada da outra thread na leitura.
            for _ in 0..(round % 50) * 20 {
                std::hint::spin_loop();
            }
            ours.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Some(0)),
                "volta {round}: a leitura não viu o fim do fluxo"
            );
        }
    }

    #[test]
    fn woken_read_sees_a_shutdown_that_races_with_the_start_of_the_read() {
        sees_a_racing_shutdown(|stream| {
            let mut input = BufReader::new(stream);
            WokenRead(&mut input).read(&mut [0u8; 1]).ok()
        });
    }

    #[test]
    fn woken_sees_a_shutdown_that_races_with_the_start_of_the_read() {
        sees_a_racing_shutdown(|stream| Woken(stream).read(&mut [0u8; 1]).ok());
    }
}
