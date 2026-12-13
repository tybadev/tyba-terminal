//! Onde o registro guarda o layout: a trait [`Storage`] e o arquivo próprio
//! ([`FileStorage`]).
//!
//! **Por que JSON e não SQLite.** O registro vai para o `tyba-ptyd`, que sai
//! musl estático para o remoto justamente por não ter dependência C
//! (`release.yml`, job `ptyd-musl`). O `rusqlite` bundled compila o SQLite em
//! C e pediria um compilador C para musl em cada alvo. O conteúdo é pequeno
//! (alguns KB de metadado) e já é regravado inteiro a cada mudança no app;
//! um JSON escrito em arquivo temporário + `fsync` + `rename` é atômico, sem
//! dependência nova, e quem lê o arquivo vê o estado anterior ou o novo, nunca
//! metade.
//!
//! **Só metadado.** O que entra é o [`Layout`]: ids, rótulos, pastas, splits.
//! Scrollback e tela nunca passam por aqui. Rótulo e título chegam redigidos
//! (o [`crate::Registry`] redige antes de chamar `save`).
//!
//! **Permissão.** Pasta 0700 do próprio usuário (criada assim; se já existe,
//! tem de ser dele e é fechada para 0700), arquivo 0600. Symlink no lugar da
//! pasta ou do arquivo é recusado.

use std::io::Write;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::layout::Layout;

pub const FILE_NAME: &str = "registry.json";
/// Versão do formato do arquivo. Versão desconhecida é erro: o registro não
/// regrava por cima do que não entende (um TYBA mais novo pode ter escrito).
pub const FORMAT_VERSION: u32 = 1;
/// Teto de leitura: metadado de layout não chega perto disso; um arquivo
/// maior é lixo e não vai para a memória.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("registro: {0}")]
    Io(#[from] std::io::Error),
    #[error("registro ilegível: {0}")]
    Format(#[from] serde_json::Error),
    #[error("registro em versão {0}, esta lê até {FORMAT_VERSION}")]
    UnknownVersion(u32),
    #[error("registro inseguro: {0}")]
    Unsafe(String),
    /// Armazenamento de fora do crate (o SQLite do app na S1b).
    #[error("registro: {0}")]
    Other(String),
}

/// Onde o layout vive entre execuções. `load` devolve `None` quando ainda
/// não há nada salvo.
pub trait Storage: Send + Sync {
    fn load(&self) -> Result<Option<Layout>, StorageError>;
    fn save(&self, layout: &Layout) -> Result<(), StorageError>;
}

/// Em memória: para teste e para quem não quer disco.
#[derive(Default)]
pub struct MemoryStorage {
    saved: Mutex<Option<Layout>>,
}

impl MemoryStorage {
    pub fn saved(&self) -> Option<Layout> {
        self.saved.lock().clone()
    }
}

impl Storage for MemoryStorage {
    fn load(&self) -> Result<Option<Layout>, StorageError> {
        Ok(self.saved.lock().clone())
    }

    fn save(&self, layout: &Layout) -> Result<(), StorageError> {
        *self.saved.lock() = Some(layout.clone());
        Ok(())
    }
}

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    #[serde(flatten)]
    layout: &'a Layout,
}

/// A versão já foi conferida antes (ver `load`).
#[derive(Deserialize)]
struct FileIn {
    #[serde(flatten)]
    layout: Layout,
}

/// O arquivo do registro: `<dir>/registry.json`.
pub struct FileStorage {
    dir: PathBuf,
}

impl FileStorage {
    /// Cria (0700) ou confere a pasta privada `dir`. Pastas acima dela têm
    /// de existir.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let dir = dir.into();
        create_private_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }
}

impl Storage for FileStorage {
    fn load(&self) -> Result<Option<Layout>, StorageError> {
        let path = self.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() {
            return Err(StorageError::Unsafe(format!(
                "{} não é um arquivo",
                path.display()
            )));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(StorageError::Unsafe(format!(
                "{} tem {} bytes",
                path.display(),
                meta.len()
            )));
        }
        let bytes = std::fs::read(&path)?;
        let version = serde_json::from_slice::<serde_json::Value>(&bytes)?
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        if version != FORMAT_VERSION {
            return Err(StorageError::UnknownVersion(version));
        }
        let mut layout = serde_json::from_slice::<FileIn>(&bytes)?.layout;
        layout.repair_refs();
        Ok(Some(layout))
    }

    fn save(&self, layout: &Layout) -> Result<(), StorageError> {
        let bytes = serde_json::to_vec(&FileOut {
            version: FORMAT_VERSION,
            layout,
        })?;
        write_atomic(&self.dir, &self.path(), &bytes)?;
        Ok(())
    }
}

/// Grava em `<dir>/.registry.json.<pid>.<n>` (0600, `create_new`), `fsync`,
/// `rename` por cima do arquivo e `fsync` da pasta.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{FILE_NAME}.{}.{n}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn create_private_dir(dir: &Path) -> Result<(), StorageError> {
    let created = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(dir)
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(dir)
        }
    };
    match created {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(StorageError::Unsafe(format!(
            "{} não é uma pasta",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: `getuid` não falha nem mexe em memória.
        if meta.uid() != unsafe { libc::getuid() } {
            return Err(StorageError::Unsafe(format!(
                "{} pertence a outro usuário",
                dir.display()
            )));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Tag;
    use uuid::Uuid;

    fn sample() -> Layout {
        let mut l = Layout::default();
        let p0 = Uuid::new_v4();
        let s = l
            .create_session("dev", Some("/tmp/x".into()), p0, Tag::default())
            .unwrap();
        let pane = l.locate_pty(p0).unwrap().2;
        l.split_pane(pane, crate::SplitKind::V, Uuid::new_v4())
            .unwrap();
        l.create_tab(Uuid::new_v4(), Some(s)).unwrap();
        l.sessions[0].side_view = Some("git:abc".into());
        l.sessions[0].tabs[0].title = Some("build".into());
        l
    }

    #[test]
    fn missing_file_loads_as_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        assert!(storage.load().unwrap().is_none());
    }

    #[test]
    fn file_round_trips_the_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        let layout = sample();
        storage.save(&layout).unwrap();
        storage.save(&layout).unwrap();
        let back = storage.load().unwrap().unwrap();
        // O histórico de abas é memória de uso: não vai para o disco.
        let mut expected = layout;
        for s in expected.sessions.iter_mut() {
            s.history.clear();
        }
        assert_eq!(back, expected);
        // Nenhum temporário sobra na pasta.
        let names: Vec<_> = std::fs::read_dir(tmp.path().join("reg"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(FILE_NAME)]);
    }

    #[test]
    fn unknown_version_and_garbage_are_errors_not_empty_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        std::fs::write(storage.path(), br#"{"version":99,"sessions":[]}"#).unwrap();
        assert!(matches!(
            storage.load(),
            Err(StorageError::UnknownVersion(99))
        ));
        std::fs::write(storage.path(), b"{nope").unwrap();
        assert!(matches!(storage.load(), Err(StorageError::Format(_))));
    }

    #[test]
    fn load_repairs_dangling_refs_and_out_of_range_ratios() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        let mut layout = sample();
        layout.active_session = Some(Uuid::new_v4());
        layout.sessions[0].active_tab = Some(Uuid::new_v4());
        if let Some(crate::PaneNode::Split { ratio, .. }) = layout.sessions[0].tabs[0].root.as_mut()
        {
            *ratio = 7.0;
        }
        storage.save(&layout).unwrap();
        let back = storage.load().unwrap().unwrap();
        assert_eq!(back.active_session, Some(back.sessions[0].id));
        assert_eq!(
            back.sessions[0].active_tab,
            Some(back.sessions[0].tabs[0].id)
        );
        let Some(crate::PaneNode::Split { ratio, .. }) = &back.sessions[0].tabs[0].root else {
            panic!("split");
        };
        assert_eq!(*ratio, crate::tree::MAX_RATIO);
    }

    #[cfg(unix)]
    #[test]
    fn file_is_0600_in_a_0700_dir_even_if_the_dir_was_open() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let storage = FileStorage::open(&dir).unwrap();
        // Arquivo antigo aberto a todos: a gravação troca por um 0600.
        std::fs::write(storage.path(), b"{}").unwrap();
        std::fs::set_permissions(storage.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        storage.save(&sample()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&storage.path()), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(
            FileStorage::open(&link),
            Err(StorageError::Unsafe(_))
        ));

        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        let target = tmp.path().join("elsewhere.json");
        std::fs::write(&target, br#"{"version":1,"sessions":[]}"#).unwrap();
        std::os::unix::fs::symlink(&target, storage.path()).unwrap();
        assert!(matches!(storage.load(), Err(StorageError::Unsafe(_))));
    }

    #[test]
    fn file_has_only_metadata_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        storage.save(&sample()).unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(storage.path()).unwrap()).unwrap();
        let session = &json["sessions"][0];
        let mut keys: Vec<&str> = session
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "active_tab",
                "color",
                "created_at",
                "group",
                "id",
                "kind",
                "label",
                "label_locked",
                "launch_config_id",
                "repo_root",
                "side_expanded",
                "side_ratio",
                "side_view",
                "tabs"
            ]
        );
    }
}
