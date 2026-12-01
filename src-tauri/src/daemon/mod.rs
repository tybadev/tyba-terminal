//! `tyba _daemon`: o processo que segura os PTYs para eles sobreviverem ao
//! app fechado. Só o dono dos terminais — sessões, status, hooks, blocos,
//! guarda-corpo e SQLite continuam no app. Plano em
//! `swell-docs/tyba/features/daemon/daemon.md`.
//!
//! D1: o daemon sozinho. D2: o app fala com ele pelo [`client`] (atrás de
//! `TYBA_DAEMON=1`, só no TYBA Dev). D4: o ⌘Q desliga as sessões que moram
//! nele sem matá-las e o boot as religa. D5: a sessão do Orbit também nasce
//! nele (e ele varre o SID), mas o ⌘Q ainda a mata — até a fatia 3.

pub mod client;
pub mod endpoint;
pub mod host;
pub mod protocol;
pub mod server;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

const DAEMON_MODE: &str = "_daemon";
const SOCKET_FILE: &str = "daemon.sock";

/// Na mesma pasta privada do canal e da CLI (`tyba` ou `tyba-dev`, por
/// usuário): o app instalado e o build de dev têm daemons separados.
pub fn resolve_daemon_socket_path() -> PathBuf {
    crate::hook_ipc::channel::resolve_channel_socket_path().with_file_name(SOCKET_FILE)
}

/// `tyba _daemon` no `main`, antes do app.
pub fn maybe_run_daemon_mode() -> Option<i32> {
    if std::env::args().nth(1).as_deref() != Some(DAEMON_MODE) {
        return None;
    }
    Some(run(resolve_daemon_socket_path()))
}

/// Teto do limite de arquivos abertos que o daemon pede. No macOS o kernel
/// recusa acima de `OPEN_MAX` (10240) mesmo com o rígido "ilimitado".
const MAX_OPEN_FILES: libc::rlim_t = 10240;

/// Sobe o limite brando de fds até o rígido (com teto). Cada aba custa uns
/// cinco fds no daemon (pty, duas conexões, cópias do master), e o brando do
/// macOS é 256: sem isto, lá pela 50ª aba o `openpty` falha. Nunca abaixa.
/// Devolve o limite brando que ficou.
fn raise_open_files_limit() -> std::io::Result<libc::rlim_t> {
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

fn run(socket: PathBuf) -> i32 {
    if let Err(e) = raise_open_files_limit() {
        eprintln!("tyba _daemon: limite de arquivos abertos não subiu ({e})");
    }
    let published = match endpoint::publish(&socket) {
        Ok(published) => published,
        // Outro daemon já serve: quem pediu este usa aquele.
        Err(endpoint::PublishError::AlreadyServing) => return 0,
        Err(e) => {
            eprintln!("tyba _daemon: {e}");
            return 1;
        }
    };
    let server = server::Server::new(Arc::new(host::Host::new()));
    // `published` (listener e trava) vive enquanto o daemon serve.
    server.serve(&published.listener);
    0
}
