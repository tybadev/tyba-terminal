//! A pasta do nó (`tailscaled.state`, com a chave da máquina e a do nó):
//! `<base>/tailnet/node`, onde `base` é a pasta de dados privada do app.
//!
//! Itens do gate do T1 que ficaram para cá:
//! - **symlink em ancestral:** cada componente abaixo da base é aberto com
//!   `openat(O_NOFOLLOW | O_DIRECTORY)` a partir do descritor do anterior, então
//!   um link em qualquer nível é recusado (o auxiliar só olha o último);
//! - **dono e modo:** cada componente é do uid do app e `0700`; a base é do
//!   uid e sem escrita de grupo/outros;
//! - **corrida checagem→`up`:** a identidade (`dev`, `ino`) da pasta conferida
//!   fica presa, e [`StateDir::verify`] refaz a caminhada pelo caminho e a
//!   compara antes e depois do `up`. Trocar um componente no meio exige
//!   escrever numa pasta `0700` do próprio uid — e esse uid já lê as chaves do
//!   nó (fora do modelo de ameaça, como `~/.ssh`).
//!
//! **Um nó por pasta:** [`prepare`] toma `flock(LOCK_EX | LOCK_NB)` no arquivo
//! [`LOCK_FILE`] dentro da pasta do nó e o [`StateDir`] guarda a trava enquanto
//! vive (o `Session` o guarda enquanto o auxiliar vive). Um segundo nó na
//! mesma pasta — outra instância do app — recebe `busy` em vez de dois
//! `tsnet` escrevendo o mesmo `tailscaled.state`. A trava ocupada espera até
//! [`BUSY_WAIT`] antes do `busy` ([`lock_file_waiting`]: o fd herdado por um
//! `fork` de outra thread até o `exec`).

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{self as rfs, Mode, OFlags};

/// Os componentes abaixo da base, em ordem.
const COMPONENTS: [&str; 2] = ["tailnet", "node"];

/// A trava exclusiva do nó, dentro da pasta dele.
pub const LOCK_FILE: &str = "tyba.lock";

#[derive(Debug)]
pub struct StateDir {
    path: PathBuf,
    id: (u64, u64),
    // Mantém a pasta conferida aberta enquanto o nó vive.
    _fd: OwnedFd,
    // O `flock` exclusivo; solto quando o descritor fecha.
    _lock: OwnedFd,
}

impl StateDir {
    /// Caminho absoluto e limpo, como o auxiliar exige.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Refaz a caminhada pelo caminho e confere que chega na mesma pasta.
    pub fn verify(&self) -> Result<(), String> {
        let base = self
            .path
            .parent()
            .and_then(Path::parent)
            .ok_or("state_dir")?;
        let (fd, id) = walk(base, false)?;
        drop(fd);
        if id != self.id {
            return Err("state_dir_swapped".into());
        }
        Ok(())
    }
}

/// Cria o que faltar (`0700`) e confere a pasta do nó.
pub fn prepare(base: &Path) -> Result<StateDir, String> {
    let base = std::fs::canonicalize(base).map_err(|_| "state_base".to_string())?;
    let (fd, id) = walk(&base, true)?;
    let lock = lock_file_waiting(&fd, LOCK_FILE)?;
    let mut path = base;
    for c in COMPONENTS {
        path.push(c);
    }
    Ok(StateDir {
        path,
        id,
        _fd: fd,
        _lock: lock,
    })
}

/// Abre (ou cria, `0600`) o arquivo de trava `name` pelo descritor da pasta e
/// toma a trava exclusiva sem esperar. Ocupada → `busy`. Também usada pelos
/// pareamentos ([`super::pairing`]).
pub(super) fn lock_file(dir: &OwnedFd, name: &str) -> Result<OwnedFd, String> {
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rfs::openat(dir, name, flags, Mode::from_raw_mode(0o600))
        .map_err(|_| "state_dir".to_string())?;
    let st = rfs::fstat(&fd).map_err(|_| "state_dir".to_string())?;
    // SAFETY: geteuid não tem pré-condição nem falha.
    let me = unsafe { libc::geteuid() };
    // `st_mode`/`S_IFMT` são u16 no macOS e u32 no Linux: o cast é necessário
    // num e redundante no outro.
    #[allow(clippy::unnecessary_cast)]
    let regular = (st.st_mode as u32) & (libc::S_IFMT as u32) == libc::S_IFREG as u32;
    if st.st_uid != me || !regular {
        return Err("state_dir".into());
    }
    match rfs::flock(&fd, rfs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(fd),
        Err(rustix::io::Errno::WOULDBLOCK) => Err("busy".into()),
        Err(_) => Err("state_dir".into()),
    }
}

/// Quanto [`lock_file_waiting`] espera a trava ocupada.
pub(super) const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// [`lock_file`], esperando até [`BUSY_WAIT`] se a trava estiver ocupada. O
/// fd é `O_CLOEXEC`, mas um `fork` de outra thread (PTY, git, o auxiliar) o
/// herda até o `exec`, e o `flock` vai junto: logo depois de soltar, a
/// reabertura pode dar `busy` por um instante sem que haja outra instância.
/// Uma instância de verdade segura a trava por mais que isso: `busy` no fim.
pub(super) fn lock_file_waiting(dir: &OwnedFd, name: &str) -> Result<OwnedFd, String> {
    let deadline = std::time::Instant::now() + BUSY_WAIT;
    loop {
        match lock_file(dir, name) {
            Err(e) if e == "busy" && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            r => return r,
        }
    }
}

fn walk(base: &Path, create: bool) -> Result<(OwnedFd, (u64, u64)), String> {
    walk_in(base, &COMPONENTS, create)
}

/// Uma pasta privada qualquer abaixo da base (cria o que faltar), com as
/// mesmas conferências da pasta do nó. Usada pela chave do aparelho
/// ([`super::identity`]).
pub(super) fn private_dir(base: &Path, components: &[&str]) -> Result<OwnedFd, String> {
    let base = std::fs::canonicalize(base).map_err(|_| "state_base".to_string())?;
    walk_in(&base, components, true).map(|(fd, _)| fd)
}

fn walk_in(
    base: &Path,
    components: &[&str],
    create: bool,
) -> Result<(OwnedFd, (u64, u64)), String> {
    // SAFETY: geteuid não tem pré-condição nem falha.
    let me = unsafe { libc::geteuid() };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = rfs::open(base, flags, Mode::empty()).map_err(|_| "state_base".to_string())?;
    let st = rfs::fstat(&fd).map_err(|_| "state_base".to_string())?;
    check_base(st.st_uid, st.st_mode as u32, me)?;
    let mut id = (0, 0);
    for &c in components {
        if create {
            match rfs::mkdirat(&fd, c, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(_) => return Err("state_dir".into()),
            }
        }
        // ELOOP/ENOTDIR num link: recusado aqui, em qualquer nível.
        let next =
            rfs::openat(&fd, c, flags, Mode::empty()).map_err(|_| "state_dir".to_string())?;
        let st = rfs::fstat(&next).map_err(|_| "state_dir".to_string())?;
        check_component(st.st_uid, st.st_mode as u32, me)?;
        id = (st.st_dev as u64, st.st_ino as u64);
        fd = next;
    }
    Ok((fd, id))
}

fn check_base(uid: u32, mode: u32, me: u32) -> Result<(), String> {
    if uid != me || mode & 0o022 != 0 {
        return Err("state_base".into());
    }
    Ok(())
}

fn check_component(uid: u32, mode: u32, me: u32) -> Result<(), String> {
    if uid != me || mode & 0o7777 != 0o700 {
        return Err("state_dir".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn base() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn creates_private_chain_and_verifies() {
        let b = base();
        let sd = prepare(b.path()).unwrap();
        assert!(sd.path().is_absolute());
        assert!(sd.path().ends_with("tailnet/node"));
        assert_eq!(mode(sd.path().parent().unwrap()), 0o700);
        assert_eq!(mode(sd.path()), 0o700);
        sd.verify().unwrap();
        // De novo, já existente: mesma pasta (depois de soltar a trava).
        let id = sd.id;
        drop(sd);
        let again = prepare(b.path()).unwrap();
        assert_eq!(again.id, id);
    }

    #[test]
    fn second_node_in_the_same_dir_is_busy_until_the_first_ends() {
        let b = base();
        let first = prepare(b.path()).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(prepare(b.path()).unwrap_err(), "busy");
        assert!(t.elapsed() >= BUSY_WAIT, "esperou antes de dar busy");
        drop(first);
        let second = prepare(b.path()).unwrap();
        assert_eq!(
            mode(&second.path().join(LOCK_FILE)),
            0o600,
            "a trava é privada"
        );
    }

    #[test]
    fn lock_file_that_is_a_link_is_refused() {
        let b = base();
        drop(prepare(b.path()).unwrap());
        let node = b.path().join("tailnet/node");
        std::fs::remove_file(node.join(LOCK_FILE)).unwrap();
        symlink("/dev/null", node.join(LOCK_FILE)).unwrap();
        assert_eq!(prepare(b.path()).unwrap_err(), "state_dir");
    }

    #[test]
    fn symlink_in_any_component_is_refused() {
        let elsewhere = base();
        std::fs::create_dir(elsewhere.path().join("node")).unwrap();
        std::fs::set_permissions(
            elsewhere.path().join("node"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        // Ancestral (`tailnet`) é link.
        let b = base();
        symlink(elsewhere.path(), b.path().join("tailnet")).unwrap();
        assert_eq!(prepare(b.path()).unwrap_err(), "state_dir");
        // Último (`node`) é link.
        let b = base();
        std::fs::create_dir(b.path().join("tailnet")).unwrap();
        std::fs::set_permissions(
            b.path().join("tailnet"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        symlink(elsewhere.path().join("node"), b.path().join("tailnet/node")).unwrap();
        assert_eq!(prepare(b.path()).unwrap_err(), "state_dir");
    }

    #[test]
    fn loose_modes_are_refused() {
        let b = base();
        std::fs::create_dir(b.path().join("tailnet")).unwrap();
        std::fs::set_permissions(
            b.path().join("tailnet"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(prepare(b.path()).unwrap_err(), "state_dir");
        // Base gravável por outros.
        let b = base();
        std::fs::set_permissions(b.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(prepare(b.path()).unwrap_err(), "state_base");
    }

    #[test]
    fn owner_must_be_me() {
        assert!(check_component(1000, 0o40700, 1000).is_ok());
        assert!(check_component(1001, 0o40700, 1000).is_err());
        assert!(check_component(1000, 0o40750, 1000).is_err());
        assert!(check_component(1000, 0o41700, 1000).is_err());
        assert!(check_base(1000, 0o40755, 1000).is_ok());
        assert!(check_base(0, 0o40755, 1000).is_err());
        assert!(check_base(1000, 0o40775, 1000).is_err());
    }

    #[test]
    fn swap_after_check_is_caught() {
        let b = base();
        let sd = prepare(b.path()).unwrap();
        let tn = b.path().join("tailnet");
        std::fs::rename(tn.join("node"), tn.join("old")).unwrap();
        std::fs::create_dir(tn.join("node")).unwrap();
        std::fs::set_permissions(tn.join("node"), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(sd.verify().unwrap_err(), "state_dir_swapped");
        // Trocar um ancestral por link também.
        std::fs::rename(&tn, b.path().join("tn2")).unwrap();
        symlink(b.path().join("tn2"), &tn).unwrap();
        assert_eq!(sd.verify().unwrap_err(), "state_dir");
    }
}
