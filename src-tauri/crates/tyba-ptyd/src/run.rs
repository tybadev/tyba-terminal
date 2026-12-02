//! O laço do daemon: o mesmo para o `tyba _daemon` do app e para o
//! `tyba-ptyd _daemon` do servidor remoto.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{endpoint, host, server};

/// Teto do limite de arquivos abertos que o daemon pede. No macOS o kernel
/// recusa acima de `OPEN_MAX` (10240) mesmo com o rígido "ilimitado".
pub const MAX_OPEN_FILES: libc::rlim_t = 10240;

/// Sobe o limite brando de fds até o rígido (com teto). Cada aba custa uns
/// cinco fds no daemon (pty, duas conexões, cópias do master), e o brando do
/// macOS é 256: sem isto, lá pela 50ª aba o `openpty` falha. Nunca abaixa.
/// Devolve o limite brando que ficou.
pub fn raise_open_files_limit() -> std::io::Result<libc::rlim_t> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wanted = limit.rlim_max.min(MAX_OPEN_FILES);
    if wanted <= limit.rlim_cur {
        return Ok(limit.rlim_cur);
    }
    limit.rlim_cur = wanted;
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(wanted)
}

/// O daemon inteiro em `socket`: devolve o código de saída do processo.
pub fn run(socket: &Path) -> i32 {
    if let Err(e) = raise_open_files_limit() {
        eprintln!("tyba _daemon: limite de arquivos abertos não subiu ({e})");
    }
    serve_until_idle(socket, server::IDLE_EXIT)
}

/// Quanto o daemon novo espera a trava de um anterior que está saindo por
/// ociosidade (D6): o app que bateu nele no último instante sobe outro, e o
/// de saída só solta a trava quando o processo acaba. Menos que os 3 s que
/// o app espera o socket.
const LOCK_PATIENCE: Duration = Duration::from_secs(2);

/// Publica, serve e sai quando fica `grace` sem PTY e sem conexão (D6). A
/// trava e o listener caem juntos ao sair; o nome do socket fica (ver
/// `endpoint`), e o próximo daemon o troca.
pub fn serve_until_idle(socket: &Path, grace: Duration) -> i32 {
    let deadline = Instant::now() + LOCK_PATIENCE;
    let published = loop {
        match endpoint::publish(socket) {
            Ok(published) => break published,
            // Outro daemon já serve (quem pediu este usa aquele) — ou está
            // saindo e ainda segura a trava: espera um pouco antes de desistir.
            Err(endpoint::PublishError::AlreadyServing) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(endpoint::PublishError::AlreadyServing) => return 0,
            Err(e) => {
                eprintln!("tyba _daemon: {e}");
                return 1;
            }
        }
    };
    let server = server::Server::new(Arc::new(host::Host::new()));
    server.exit_when_idle(grace);
    // `published` (listener e trava) vive enquanto o daemon serve.
    server.serve(&published.listener);
    drop(published);
    0
}
