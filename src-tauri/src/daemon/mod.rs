//! `tyba _daemon`: o processo que segura os PTYs para eles sobreviverem ao
//! app fechado. Só o dono dos terminais — sessões, status, hooks, blocos,
//! guarda-corpo e SQLite continuam no app. Plano em
//! `swell-docs/tyba/features/daemon/daemon.md`.
//!
//! D1: o daemon sozinho. D2: o app fala com ele pelo [`client`]. D4: o ⌘Q
//! desliga as sessões que moram nele sem matá-las e o boot as religa. D5: a
//! sessão do Orbit também nasce nele (e ele varre o SID) e atravessa o ⌘Q
//! como as da grade. D6: sem PTY e sem app ligado por
//! [`server::IDLE_EXIT`], ele sai sozinho. D7: é o caminho padrão no macOS e
//! no Linux; sem daemon (não subiu) e no Windows, os PTYs nascem no app.

pub mod client;
pub mod previous;
// O lado servidor mora no crate `tyba-ptyd` (sem Tauri); daqui, os caminhos
// de sempre.
pub use tyba_ptyd::{endpoint, host, protocol, server};

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAEMON_MODE: &str = "_daemon";

/// Na mesma pasta privada do canal e da CLI (`tyba` ou `tyba-dev`, por
/// usuário): o app instalado e o build de dev têm daemons separados. Um
/// socket (e uma trava) por versão do protocolo e por versão do app (D6; a
/// do app no D7, decisão (c) do dono): o app atualizado sobe o daemon dele
/// com o de antes ainda vivo, e encontra o de antes pelo nome
/// ([`previous`]). Builds Dev da mesma versão dividem o daemon.
pub fn resolve_daemon_socket_path() -> PathBuf {
    let (v, app) = previous::own_ident();
    let app = app.expect("este app tem versão");
    crate::hook_ipc::channel::resolve_channel_socket_path()
        .with_file_name(previous::socket_name(v, &app))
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
    serve_until_idle(&socket, server::IDLE_EXIT)
}

/// Quanto o daemon novo espera a trava de um anterior que está saindo por
/// ociosidade (D6): o app que bateu nele no último instante sobe outro, e o
/// de saída só solta a trava quando o processo acaba. Menos que os 3 s que
/// o app espera o socket.
const LOCK_PATIENCE: Duration = Duration::from_secs(2);

/// Publica, serve e sai quando fica `grace` sem PTY e sem conexão (D6). A
/// trava e o listener caem juntos ao sair; o nome do socket fica (ver
/// `endpoint`), e o próximo daemon o troca.
fn serve_until_idle(socket: &Path, grace: Duration) -> i32 {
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

#[cfg(test)]
mod version_tests {
    /// O nome do socket leva a versão do app: o `tyba-ptyd` remoto só acha o
    /// mesmo socket se as versões andarem juntas.
    #[test]
    fn ptyd_crate_version_matches_the_app() {
        assert_eq!(tyba_ptyd::VERSION, env!("CARGO_PKG_VERSION"));
    }
}
