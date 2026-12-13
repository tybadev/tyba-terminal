//! O laço do daemon: o mesmo para o `tyba _daemon` do app e para o
//! `tyba-ptyd _daemon` do servidor remoto.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::registry_host::RegistrySetup;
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
/// `registry`: onde guardar o registro de sessões (v9); `None` recusa os
/// pedidos de registro (o `tyba-ptyd` remoto, até a S6).
pub fn run(socket: &Path, registry: Option<RegistrySetup>) -> i32 {
    if let Err(e) = raise_open_files_limit() {
        eprintln!("tyba _daemon: limite de arquivos abertos não subiu ({e})");
    }
    let published = match publish_patiently(socket) {
        Ok(published) => published,
        Err(code) => return code,
    };
    // Publicado, o stderr não diz mais nada a ninguém: o `_remote ensure` o
    // lê num pipe só até o daemon subir e sai, e um `eprintln!` num pipe
    // fechado derrubaria o daemon (EPIPE). Só no processo do daemon, nunca
    // no `serve_until_idle` dos testes.
    silence_stderr();
    serve(published, server::IDLE_EXIT, registry)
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
    match publish_patiently(socket) {
        Ok(published) => serve(published, grace, None),
        Err(code) => code,
    }
}

/// Publica o socket; `Err` é o código de saída de quem desiste.
fn publish_patiently(socket: &Path) -> Result<endpoint::Published, i32> {
    let deadline = Instant::now() + LOCK_PATIENCE;
    loop {
        match endpoint::publish(socket) {
            Ok(published) => return Ok(published),
            // Outro daemon já serve (quem pediu este usa aquele) — ou está
            // saindo e ainda segura a trava: espera um pouco antes de desistir.
            Err(endpoint::PublishError::AlreadyServing) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(endpoint::PublishError::AlreadyServing) => return Err(0),
            Err(e) => {
                eprintln!("tyba _daemon: {e}");
                return Err(1);
            }
        }
    }
}

fn serve(published: endpoint::Published, grace: Duration, registry: Option<RegistrySetup>) -> i32 {
    let server = server::Server::with_registry(Arc::new(host::Host::new()), registry);
    server.exit_when_idle(grace);
    // `published` (listener e trava) vive enquanto o daemon serve.
    server.serve(&published.listener);
    drop(published);
    0
}

/// Troca o fd 2 por `/dev/null`. Falhar aqui só deixa o stderr como estava.
fn silence_stderr() {
    let null = b"/dev/null\0";
    let fd = unsafe { libc::open(null.as_ptr() as *const libc::c_char, libc::O_WRONLY) };
    if fd >= 0 && fd != libc::STDERR_FILENO {
        unsafe {
            libc::dup2(fd, libc::STDERR_FILENO);
            libc::close(fd);
        }
    }
}
