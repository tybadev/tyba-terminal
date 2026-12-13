//! O sal do pid mascarado do portão, guardado (requisito do gate do T5 para
//! o T6).
//!
//! O par vê o pid do daemon deste lado como `SHA-256(sal ‖ pid)` (o `HelloOk`
//! do portão). O cliente do R2 compara esse pid entre um `hello` e outro para
//! saber se o daemon é o mesmo (`DaemonClient::reopen`, e o `replaced` do
//! `RemoteLink`): outro pid = as sessões de antes não existem mais. As sessões
//! vivem no `tyba-ptyd`, que sobrevive ao app; se o sal mudasse a cada
//! subida do app, o par veria "outro daemon" depois de um simples reinício
//! do app que serve e daria tudo por perdido. Com o sal guardado, o mesmo
//! daemon dá o mesmo pid mascarado, e um daemon novo de verdade (pid novo)
//! segue aparecendo como outro, como no R2.
//!
//! `<base>/tailnet/gate/pid.salt`: 16 bytes aleatórios, `0600`, numa pasta
//! `0700` conferida como a do nó (`statedir`). Não é segredo forte (só
//! esconde o pid de um par que já tem shell), mas não sai desta máquina.
//! Publicado com `linkat`, que não sobrescreve: duas subidas ao mesmo tempo
//! ficam com o mesmo sal.

use std::io::{Read, Write};
use std::path::Path;

use rustix::fs::{self as rfs, AtFlags, Mode, OFlags};

const DIR: [&str; 2] = ["tailnet", "gate"];
pub const FILE: &str = "pid.salt";
pub const LEN: usize = 16;

fn me() -> u32 {
    // SAFETY: geteuid não tem pré-condição nem falha.
    unsafe { libc::geteuid() }
}

/// O sal guardado, ou um novo (gravado) se ainda não há. Flag desligada →
/// `disabled`, sem tocar em disco (como [`super::super::pairing::Pairings::open`]).
pub fn pid_salt(enabled: bool, base: &Path) -> Result<[u8; LEN], String> {
    if !enabled {
        return Err("disabled".into());
    }
    let dir = super::super::statedir::private_dir(base, &DIR)?;
    if let Some(s) = load(&dir)? {
        return Ok(s);
    }
    let fresh = uuid::Uuid::new_v4().into_bytes();
    match create(&dir, &fresh) {
        Ok(()) => Ok(fresh),
        // Outra subida gravou antes: vale o dela.
        Err(e) if e == "exists" => load(&dir)?.ok_or_else(|| "salt_file".to_string()),
        Err(e) => Err(e),
    }
}

fn load(dir: &std::os::fd::OwnedFd) -> Result<Option<[u8; LEN]>, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rfs::openat(dir, FILE, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        // ELOOP: o arquivo é um link.
        Err(_) => return Err("salt_file".into()),
    };
    let st = rfs::fstat(&fd).map_err(|_| "salt_file".to_string())?;
    #[allow(clippy::unnecessary_cast)]
    let regular = (st.st_mode as u32) & (libc::S_IFMT as u32) == libc::S_IFREG as u32;
    if !regular || st.st_uid != me() || (st.st_mode as u32) & 0o7777 != 0o600 {
        return Err("salt_file".into());
    }
    if st.st_size as u64 != LEN as u64 {
        return Err("salt_corrupt".into());
    }
    let mut out = [0u8; LEN];
    std::fs::File::from(fd)
        .read_exact(&mut out)
        .map_err(|_| "salt_file".to_string())?;
    Ok(Some(out))
}

fn create(dir: &std::os::fd::OwnedFd, salt: &[u8; LEN]) -> Result<(), String> {
    let tmp = format!(
        ".{FILE}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rfs::openat(dir, tmp.as_str(), flags, Mode::from_raw_mode(0o600))
        .map_err(|_| "salt_file".to_string())?;
    let result = (|| {
        // O umask pode tirar bits; o modo final é exatamente 0600.
        rfs::fchmod(&fd, Mode::from_raw_mode(0o600)).map_err(|_| "salt_file")?;
        let mut f = std::fs::File::from(fd);
        f.write_all(salt).map_err(|_| "salt_file")?;
        f.sync_all().map_err(|_| "salt_file")?;
        match rfs::linkat(dir, tmp.as_str(), dir, FILE, AtFlags::empty()) {
            Ok(()) => Ok(()),
            Err(rustix::io::Errno::EXIST) => Err("exists"),
            Err(_) => Err("salt_file"),
        }
    })();
    let _ = rfs::unlinkat(dir, tmp.as_str(), AtFlags::empty());
    let _ = rfs::fsync(dir);
    result.map_err(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn base() -> tempfile::TempDir {
        let d = tempfile::Builder::new().prefix("ts").tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[test]
    fn the_salt_survives_a_restart_and_is_private() {
        let b = base();
        let first = pid_salt(true, b.path()).unwrap();
        assert_eq!(
            pid_salt(true, b.path()).unwrap(),
            first,
            "mesmo sal na volta"
        );
        let path = b.path().join("tailnet/gate").join(FILE);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        let dir = std::fs::metadata(path.parent().unwrap()).unwrap();
        assert_eq!(dir.permissions().mode() & 0o7777, 0o700);
        // Outra base, outro sal.
        assert_ne!(pid_salt(true, base().path()).unwrap(), first);
    }

    /// Com a flag desligada, nada é criado: nem a pasta do portão.
    #[test]
    fn disabled_flag_touches_nothing() {
        let b = base();
        assert_eq!(pid_salt(false, b.path()), Err("disabled".into()));
        assert!(!b.path().join("tailnet").exists());
    }

    #[test]
    fn a_link_or_a_loose_file_is_refused_and_never_rewritten() {
        let b = base();
        pid_salt(true, b.path()).unwrap();
        let path = b.path().join("tailnet/gate").join(FILE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(pid_salt(true, b.path()), Err("salt_file".into()));
        std::fs::remove_file(&path).unwrap();
        let other = b.path().join("outro");
        std::fs::write(&other, [0u8; LEN]).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert_eq!(pid_salt(true, b.path()), Err("salt_file".into()));
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, [1u8; 3]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(pid_salt(true, b.path()), Err("salt_corrupt".into()));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            vec![1u8; 3],
            "nada regravado"
        );
    }
}
