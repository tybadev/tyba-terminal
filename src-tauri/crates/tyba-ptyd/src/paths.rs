//! Onde mora o socket do daemon: uma implementação só para o app
//! (`tyba _daemon`, canal e CLI) e para o `tyba-ptyd` (remoto, bloco R1).
//!
//! A pasta é por usuário e por perfil (`tag`: `tyba` ou `tyba-dev`, que o
//! chamador decide): `$XDG_RUNTIME_DIR/<tag>` (no macOS, o temp dir do
//! usuário por `confstr`), senão `temp_dir()/<tag>-channel-<uid>`.

use std::path::{Path, PathBuf};

/// O nome do socket da versão `app` do TYBA na versão `v` do protocolo
/// (D7 (c)). Curto de propósito: o caminho inteiro cabe no `sun_path` (~104
/// bytes) mesmo num `TMPDIR` comprido. O semver só tem `[0-9A-Za-z.+-]`.
pub fn socket_name(v: u32, app: &str) -> String {
    format!("daemon-v{v}-{app}.sock")
}

/// A pasta privada do canal, da CLI e do daemon. Puro sobre o runtime dir
/// e o uid: o chamador resolve os dois, e o teste não muta `std::env`.
/// Fora do runtime dir, um dir por uid sob `temp_dir()` — o mesmo padrão de
/// `session::integration_dir`, para não colidir numa `/tmp` compartilhada.
pub fn private_dir(runtime_dir: Option<&Path>, tag: &str, uid: &str) -> PathBuf {
    match runtime_dir {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(tag),
        _ => std::env::temp_dir().join(format!("{tag}-channel-{uid}")),
    }
}

#[cfg(unix)]
pub fn current_uid() -> String {
    unsafe { libc::getuid() }.to_string()
}

#[cfg(not(unix))]
pub fn current_uid() -> String {
    "user".to_string()
}

/// O runtime dir do app local: no macOS o temp dir do usuário, no resto o
/// `XDG_RUNTIME_DIR`.
pub fn local_runtime_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return darwin_user_temp_dir();
    #[cfg(not(target_os = "macos"))]
    return std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
}

/// macOS não tem `XDG_RUNTIME_DIR`. O equivalente é o temp dir por usuário
/// do sistema (`/var/folders/.../T/`, 0700 e do dono), lido por `confstr` —
/// nunca de `$TMPDIR`: um `.envrc` ou profile mudando o env não pode apontar
/// o `_jail` para um socket de outro lugar, e app (lançado pelo launchd) e
/// shell chegam no MESMO caminho.
#[cfg(target_os = "macos")]
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
        )
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    buf.truncate(len - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

/// O socket do daemon desta versão (protocolo e app) em `dir`. A versão é a
/// do crate, igual à do app por regra (um teste do app confere).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn daemon_socket(dir: &Path) -> PathBuf {
    dir.join(socket_name(
        crate::protocol::PROTOCOL_VERSION,
        crate::VERSION,
    ))
}

/// O socket do daemon do app local (`tyba _daemon`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn local_daemon_socket(tag: &str) -> PathBuf {
    daemon_socket(&private_dir(
        local_runtime_dir().as_deref(),
        tag,
        &current_uid(),
    ))
}

/// Onde o systemd-logind marca quem tem linger (`loginctl enable-linger`).
pub const LINGER_DIR: &str = "/var/lib/systemd/linger";

/// O usuário tem linger: `<linger_dir>/<usuário>` existe.
pub fn lingers(linger_dir: &Path, user: Option<&str>) -> bool {
    user.is_some_and(|u| !u.is_empty() && !u.contains('/') && linger_dir.join(u).exists())
}

/// O runtime dir do daemon remoto (decisão do dono, 2026-12-02): sem linger,
/// o logind apaga `/run/user/<uid>` quando a última sessão acaba, e o daemon
/// que sobreviveu ao `ssh` fica sem endereço. Só com linger o
/// `XDG_RUNTIME_DIR` vale; sem ele, a pasta por uid sob `temp_dir()`.
pub fn remote_runtime_dir(xdg_runtime_dir: Option<PathBuf>, lingers: bool) -> Option<PathBuf> {
    xdg_runtime_dir.filter(|_| lingers)
}

/// Onde o `ensure` procura e sobe o daemon num servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSockets {
    /// Onde sobe (e procura) o daemon do remoto.
    pub socket: PathBuf,
    /// O socket de um TYBA de mesa vivo no mesmo servidor, procurado antes
    /// (decisão 4 do dono: dividir o daemon). `None` quando é o mesmo
    /// caminho de `socket`.
    pub desktop: Option<PathBuf>,
}

/// [`RemoteSockets`] no Linux, puro sobre o env e o linger. Sem linger, o
/// daemon sobe na `/tmp` (decisão 5: nada de depender de linger), mas um
/// TYBA de mesa já vivo no `XDG_RUNTIME_DIR` — o mesmo caminho do
/// [`local_daemon_socket`] — é procurado primeiro.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn remote_sockets(
    xdg_runtime_dir: Option<PathBuf>,
    lingers: bool,
    tag: &str,
    uid: &str,
) -> RemoteSockets {
    let desktop = daemon_socket(&private_dir(xdg_runtime_dir.as_deref(), tag, uid));
    let socket = daemon_socket(&private_dir(
        remote_runtime_dir(xdg_runtime_dir, lingers).as_deref(),
        tag,
        uid,
    ));
    RemoteSockets {
        desktop: (desktop != socket).then_some(desktop),
        socket,
    }
}

/// Os sockets do daemon do `tyba-ptyd` num servidor. No macOS, o mesmo do
/// app local (não há logind): divide o daemon com um TYBA de mesa da mesma
/// versão. No Linux, [`remote_sockets`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn remote_daemon_sockets(tag: &str) -> RemoteSockets {
    #[cfg(target_os = "macos")]
    return RemoteSockets {
        socket: local_daemon_socket(tag),
        desktop: None,
    };
    #[cfg(not(target_os = "macos"))]
    return remote_sockets(
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        lingers(Path::new(LINGER_DIR), user_name().as_deref()),
        tag,
        &current_uid(),
    );
}

/// As pastas onde um daemon anterior (v7) do remoto pode estar, puro sobre o
/// env: a do remoto com linger e sem linger (o v7 pode ter subido antes de
/// o linger mudar) e a do TYBA de mesa, sem repetição. Nunca um caminho de
/// quem chama.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn remote_search_dirs(xdg_runtime_dir: Option<PathBuf>, tag: &str, uid: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for lingers in [true, false] {
        let sockets = remote_sockets(xdg_runtime_dir.clone(), lingers, tag, uid);
        for socket in std::iter::once(sockets.socket).chain(sockets.desktop) {
            if let Some(dir) = socket.parent() {
                if !dirs.iter().any(|d| d == dir) {
                    dirs.push(dir.to_path_buf());
                }
            }
        }
    }
    dirs
}

/// [`remote_search_dirs`] neste servidor. No macOS, só a pasta do app local
/// (o remoto não depende de linger lá).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn remote_daemon_dirs(tag: &str) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    return local_daemon_socket(tag)
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    #[cfg(not(target_os = "macos"))]
    return remote_search_dirs(
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        tag,
        &current_uid(),
    );
}

/// O nome do usuário pelo uid (`getpwuid_r`), nunca pelo `$USER` do env.
/// Sem nome (conta só no LDAP num binário estático, por exemplo), não há
/// linger: cai na `/tmp`, que é o lado seguro.
#[cfg(target_os = "linux")]
fn user_name() -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
    name.to_str().ok().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_name_carries_protocol_and_app_version() {
        assert_eq!(socket_name(6, "2.0.0"), "daemon-v6-2.0.0.sock");
    }

    #[test]
    fn private_dir_prefers_the_runtime_dir_and_falls_back_per_uid() {
        assert_eq!(
            private_dir(Some(Path::new("/run/user/1000")), "tyba", "1000"),
            Path::new("/run/user/1000/tyba")
        );
        let fallback = std::env::temp_dir().join("tyba-channel-1000");
        assert_eq!(private_dir(None, "tyba", "1000"), fallback);
        assert_eq!(private_dir(Some(Path::new("")), "tyba", "1000"), fallback);
    }

    /// Linger lido de uma pasta sintética: só o arquivo do próprio usuário
    /// conta, e nome vazio, ausente ou com `/` nunca.
    #[test]
    fn linger_is_the_users_file_in_the_linger_dir() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("alice"), b"").unwrap();
        assert!(lingers(root.path(), Some("alice")));
        assert!(!lingers(root.path(), Some("bob")));
        assert!(!lingers(root.path(), None));
        assert!(!lingers(root.path(), Some("")));
        assert!(!lingers(root.path(), Some("../alice")));
    }

    /// Sem linger, o remoto não usa o `XDG_RUNTIME_DIR` (o logind o apaga) e
    /// cai na pasta por uid da `/tmp`; com linger, usa.
    #[test]
    fn remote_uses_the_runtime_dir_only_with_linger() {
        let xdg = PathBuf::from("/run/user/1000");
        assert_eq!(
            remote_runtime_dir(Some(xdg.clone()), true),
            Some(xdg.clone())
        );
        assert_eq!(remote_runtime_dir(Some(xdg), false), None);
        assert_eq!(remote_runtime_dir(None, true), None);
        assert_eq!(
            private_dir(remote_runtime_dir(None, false).as_deref(), "tyba", "1000"),
            std::env::temp_dir().join("tyba-channel-1000")
        );
    }

    /// Sem linger, o daemon sobe na `/tmp`, mas o do TYBA de mesa (no
    /// `XDG_RUNTIME_DIR`, como o app local) é procurado antes; com linger, é
    /// um caminho só.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn remote_looks_for_the_desktop_daemon_before_the_tmp_fallback() {
        let xdg = PathBuf::from("/run/user/1000");
        let desktop = daemon_socket(Path::new("/run/user/1000/tyba"));
        let tmp = daemon_socket(&std::env::temp_dir().join("tyba-channel-1000"));
        assert_eq!(
            remote_sockets(Some(xdg.clone()), false, "tyba", "1000"),
            RemoteSockets {
                socket: tmp.clone(),
                desktop: Some(desktop.clone()),
            }
        );
        assert_eq!(
            remote_sockets(Some(xdg), true, "tyba", "1000"),
            RemoteSockets {
                socket: desktop,
                desktop: None,
            }
        );
        assert_eq!(
            remote_sockets(None, false, "tyba", "1000"),
            RemoteSockets {
                socket: tmp,
                desktop: None,
            }
        );
    }

    /// O v7 que subiu antes de o linger mudar é procurado nas duas pastas do
    /// remoto (com e sem linger) e na do TYBA de mesa, seja qual for o linger
    /// de agora; sem `XDG_RUNTIME_DIR`, só a `/tmp`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn previous_is_searched_with_and_without_linger() {
        let run = PathBuf::from("/run/user/1000/tyba");
        let tmp = std::env::temp_dir().join("tyba-channel-1000");
        assert_eq!(
            remote_search_dirs(Some(PathBuf::from("/run/user/1000")), "tyba", "1000"),
            vec![run, tmp.clone()]
        );
        assert_eq!(remote_search_dirs(None, "tyba", "1000"), vec![tmp]);
    }
}
