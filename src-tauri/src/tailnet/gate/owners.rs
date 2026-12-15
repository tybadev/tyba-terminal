//! O aparelho de cada sessão que o portão abriu, guardado (gate do T6a).
//!
//! As sessões vivem no `tyba-ptyd`, que sobrevive ao app; o mapa `id →
//! aparelho` vivia só na memória do portão. Depois de o app que serve
//! reiniciar, revogar o aparelho (ou o logout) não mataria as sessões que
//! ele abriu antes, o teto por aparelho não as contaria e o "aparelho X
//! nesta sessão" da T7 ([`super::Gate::sessions`]) sumiria. Com o mapa
//! guardado, o [`super::Gate::new`] o carrega e o confere contra o `List` do
//! daemon (o que não existe mais sai).
//!
//! `<base>/tailnet/gate/sessions.json`, `0600`, na pasta `0700` do sal
//! ([`super::salt`]), conferida como a do nó (`statedir`: `O_NOFOLLOW`
//! componente a componente, dono e modo). Só ids e chaves **públicas**.
//! Escrita atômica (temporário `O_EXCL`, `fsync`, `renameat` e `fsync` da
//! pasta), com teto de tamanho e de entradas na leitura e na escrita. Um
//! arquivo que não passa na leitura (link, modo/dono errado, corrompido,
//! versão desconhecida) é erro, e o portão não sobe: sem saber de quem são
//! as sessões de antes, a revogação não as mataria. Nada é sobrescrito.

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{self as rfs, AtFlags, Mode, OFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::super::identity::PublicKey;
use super::super::pairing::hex_key;

const DIR: [&str; 2] = ["tailnet", "gate"];
pub const FILE: &str = "sessions.json";
/// Teto do arquivo, na leitura e na escrita.
pub const MAX_FILE: u64 = 256 << 10;
/// Teto de entradas, na leitura e na escrita (muito acima de qualquer teto
/// de sessões do portão).
pub const MAX_ENTRIES: usize = 1024;
const FORMAT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: Uuid,
    #[serde(with = "hex_key")]
    device: PublicKey,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileFormat {
    version: u32,
    sessions: Vec<Entry>,
}

fn me() -> u32 {
    // SAFETY: geteuid não tem pré-condição nem falha.
    unsafe { libc::geteuid() }
}

/// A pasta conferida, aberta.
pub struct Owners {
    dir: OwnedFd,
}

impl Owners {
    /// Cria a pasta (se faltar) e a confere. Quem chama já conferiu a flag.
    pub fn open(base: &Path) -> Result<Owners, String> {
        let dir = super::super::statedir::private_dir(base, &DIR)?;
        Ok(Owners { dir })
    }

    /// O mapa guardado. Sem arquivo → vazio.
    pub fn load(&self) -> Result<Vec<(Uuid, PublicKey)>, String> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match rfs::openat(&self.dir, FILE, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(Vec::new()),
            // ELOOP: o arquivo é um link.
            Err(_) => return Err("gate_sessions_file".into()),
        };
        let st = rfs::fstat(&fd).map_err(|_| "gate_sessions_file".to_string())?;
        #[allow(clippy::unnecessary_cast)]
        let regular = (st.st_mode as u32) & (libc::S_IFMT as u32) == libc::S_IFREG as u32;
        if !regular || st.st_uid != me() || (st.st_mode as u32) & 0o7777 != 0o600 {
            return Err("gate_sessions_file".into());
        }
        if st.st_size as u64 > MAX_FILE {
            return Err("gate_sessions_corrupt".into());
        }
        let mut bytes = Vec::new();
        std::fs::File::from(fd)
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "gate_sessions_file".to_string())?;
        let parsed: FileFormat =
            serde_json::from_slice(&bytes).map_err(|_| "gate_sessions_corrupt".to_string())?;
        if parsed.version != FORMAT_VERSION {
            return Err("gate_sessions_version".into());
        }
        if parsed.sessions.len() > MAX_ENTRIES {
            return Err("gate_sessions_corrupt".into());
        }
        let mut seen = std::collections::HashSet::new();
        if !parsed.sessions.iter().all(|e| seen.insert(e.id)) {
            return Err("gate_sessions_corrupt".into());
        }
        Ok(parsed
            .sessions
            .into_iter()
            .map(|e| (e.id, e.device))
            .collect())
    }

    /// Grava o mapa inteiro, atômico. Recusa, antes de escrever, o que a
    /// leitura recusaria (`gate_sessions_full`).
    pub fn save(&self, entries: &[(Uuid, PublicKey)]) -> Result<(), String> {
        if entries.len() > MAX_ENTRIES {
            return Err("gate_sessions_full".into());
        }
        let mut sessions: Vec<Entry> = entries
            .iter()
            .map(|(id, device)| Entry {
                id: *id,
                device: *device,
            })
            .collect();
        sessions.sort_by_key(|e| e.id);
        let body = serde_json::to_vec_pretty(&FileFormat {
            version: FORMAT_VERSION,
            sessions,
        })
        .map_err(|_| "gate_sessions_file".to_string())?;
        if body.len() as u64 > MAX_FILE {
            return Err("gate_sessions_full".into());
        }
        let tmp = format!(
            ".{FILE}.{}.{}.tmp",
            std::process::id(),
            Uuid::new_v4().simple()
        );
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rfs::openat(&self.dir, tmp.as_str(), flags, Mode::from_raw_mode(0o600))
            .map_err(|_| "gate_sessions_file".to_string())?;
        let result = (|| {
            // O umask pode tirar bits; o modo final é exatamente 0600.
            rfs::fchmod(&fd, Mode::from_raw_mode(0o600)).map_err(|_| ())?;
            let mut f = std::fs::File::from(fd);
            f.write_all(&body).map_err(|_| ())?;
            f.sync_all().map_err(|_| ())?;
            rfs::renameat(&self.dir, tmp.as_str(), &self.dir, FILE).map_err(|_| ())
        })();
        if result.is_err() {
            let _ = rfs::unlinkat(&self.dir, tmp.as_str(), AtFlags::empty());
            return Err("gate_sessions_file".into());
        }
        let _ = rfs::fsync(&self.dir);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn base() -> tempfile::TempDir {
        let d = tempfile::Builder::new().prefix("to").tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn path(b: &Path) -> std::path::PathBuf {
        b.join("tailnet/gate").join(FILE)
    }

    #[test]
    fn the_map_survives_and_is_private() {
        let b = base();
        let o = Owners::open(b.path()).unwrap();
        assert_eq!(o.load().unwrap(), vec![]);
        let map = vec![
            (Uuid::from_u128(1), PublicKey([1; 32])),
            (Uuid::from_u128(2), PublicKey([2; 32])),
        ];
        o.save(&map).unwrap();
        let again = Owners::open(b.path()).unwrap();
        assert_eq!(again.load().unwrap(), map);
        let mode = std::fs::metadata(path(b.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
        // Nenhum temporário largado.
        let tmps = std::fs::read_dir(b.path().join("tailnet/gate"))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(tmps, 0);
    }

    #[test]
    fn a_link_a_loose_or_corrupt_file_is_refused_and_never_rewritten() {
        let b = base();
        let o = Owners::open(b.path()).unwrap();
        o.save(&[(Uuid::from_u128(1), PublicKey([1; 32]))]).unwrap();
        let p = path(b.path());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(o.load(), Err("gate_sessions_file".into()));
        std::fs::remove_file(&p).unwrap();
        let other = b.path().join("outro.json");
        std::fs::write(&other, br#"{"version":1,"sessions":[]}"#).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&other, &p).unwrap();
        assert_eq!(o.load(), Err("gate_sessions_file".into()));
        std::fs::remove_file(&p).unwrap();
        for (bad, code) in [
            (&b"{"[..], "gate_sessions_corrupt"),
            (br#"{"version":2,"sessions":[]}"#, "gate_sessions_version"),
            (
                br#"{"version":1,"sessions":[],"extra":1}"#,
                "gate_sessions_corrupt",
            ),
        ] {
            std::fs::write(&p, bad).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(o.load(), Err(code.into()));
            assert_eq!(std::fs::read(&p).unwrap(), bad, "nada regravado");
        }
    }

    #[test]
    fn caps_hold_on_write_and_read() {
        let b = base();
        let o = Owners::open(b.path()).unwrap();
        let many: Vec<_> = (0..=MAX_ENTRIES as u128)
            .map(|i| (Uuid::from_u128(i), PublicKey([1; 32])))
            .collect();
        assert_eq!(o.save(&many), Err("gate_sessions_full".into()));
        assert!(!path(b.path()).exists(), "recusado antes de escrever");
        let big = vec![b' '; MAX_FILE as usize + 1];
        std::fs::write(path(b.path()), &big).unwrap();
        std::fs::set_permissions(path(b.path()), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(o.load(), Err("gate_sessions_corrupt".into()));
    }
}
