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
//! pasta ou do arquivo é recusado; o arquivo é aberto sem seguir symlink e
//! conferido pelo descritor aberto.
//!
//! **Mais de um processo.** Numa atualização com PTYs vivos o daemon antigo
//! segue de pé e o novo abre o mesmo arquivo. A trava (`registry.lock`) só
//! dura um pedido ([`FileStorage::lock`]): quem a toma relê o arquivo, aplica,
//! grava e solta. O arquivo leva a própria identidade ([`Stamp`]: `instance`,
//! que nasce na primeira gravação, e `generation`, que sobe a cada uma): é
//! por ela que cada processo sabe se o que tem na memória ainda é o atual.
//!
//! **Arquivo acima do teto.** Erro claro a cada pedido, e o arquivo fica como
//! está. Recuperação: mover o `registry.json` para fora da pasta do registro
//! (ex.: `registry.json.bak`); o registro recomeça vazio e a migração do app
//! o enche de novo.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::layout::Layout;
use crate::tree::MAX_PANE_DEPTH;

pub const FILE_NAME: &str = "registry.json";
/// Versão do formato do arquivo. Versão desconhecida é erro: o registro não
/// regrava por cima do que não entende (um TYBA mais novo pode ter escrito).
pub const FORMAT_VERSION: u32 = 1;
/// Teto de leitura padrão: metadado de layout não chega perto disso; um
/// arquivo maior é lixo e não vai para a memória. Quem grava pode pedir um
/// teto menor ([`FileStorage::with_max_bytes`]), que vale nos dois sentidos.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Quanto um pedido espera a trava de outro processo antes de desistir
/// (`Busy`). Um pedido segura a trava por milissegundos.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(5);

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("registro: {0}")]
    Io(#[from] std::io::Error),
    #[error("registro ilegível: {0}")]
    Format(#[from] serde_json::Error),
    #[error("registro em versão {0}, esta lê até {FORMAT_VERSION}")]
    UnknownVersion(u64),
    #[error("árvore de panes com {0} níveis, o teto é {MAX_PANE_DEPTH}")]
    TooDeep(usize),
    #[error("registro inseguro: {0}")]
    Unsafe(String),
    /// Armazenamento de fora do crate (o SQLite do app na S1b).
    #[error("registro: {0}")]
    Other(String),
    /// Outro processo segurou a trava por mais que a espera de um pedido.
    #[error("registro ocupado por outro processo")]
    Busy,
    /// O arquivo no disco passa do teto: fica como está.
    #[error(
        "o registro no disco passa de {max} bytes; para recomeçar, mova o \
         registry.json para fora da pasta do registro"
    )]
    TooBig { max: u64 },
}

impl StorageError {
    /// Ver [`crate::RegistryError::public_message`].
    pub fn public_message(&self) -> String {
        match self {
            StorageError::Io(e) => format!("registro: falha de E/S ({:?})", e.kind()),
            StorageError::Format(e) => format!(
                "registro ilegível (linha {}, coluna {})",
                e.line(),
                e.column()
            ),
            StorageError::Unsafe(_) => {
                "registro inseguro: a pasta ou o arquivo não é privado do usuário".into()
            }
            StorageError::Other(_) => "registro: falha do armazenamento".into(),
            StorageError::UnknownVersion(_)
            | StorageError::TooDeep(_)
            | StorageError::Busy
            | StorageError::TooBig { .. } => self.to_string(),
        }
    }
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

/// A identidade do arquivo: `instance` nasce na primeira gravação e fica;
/// `generation` sobe a cada gravação. Dois processos com o mesmo `Stamp`
/// viram o mesmo arquivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub instance: uuid::Uuid,
    pub generation: u64,
}

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    #[serde(flatten)]
    stamp: Stamp,
    #[serde(flatten)]
    layout: &'a Layout,
}

/// A versão já foi conferida antes (ver `load`). Arquivo sem `instance`
/// (gravado antes dela existir) lê com a nula: a próxima gravação dá uma.
#[derive(Deserialize)]
struct FileIn {
    #[serde(default)]
    instance: uuid::Uuid,
    #[serde(default)]
    generation: u64,
    #[serde(flatten)]
    layout: Layout,
}

/// O arquivo do registro: `<dir>/registry.json`.
pub struct FileStorage {
    dir: PathBuf,
    max_bytes: u64,
}

/// O nome da trava, ao lado do arquivo.
pub const LOCK_NAME: &str = "registry.lock";

/// A trava de `<dir>/registry.lock`, segura enquanto este valor vive.
pub struct FileLock(#[allow(dead_code)] std::fs::File);

impl FileStorage {
    /// Cria (0700) ou confere a pasta privada `dir` e, com a trava, apaga
    /// temporários órfãos de gravação interrompida (com a trava, nenhum
    /// outro processo está gravando). Pastas acima dela têm de existir. A
    /// trava não fica: cada pedido a toma de novo ([`Self::lock`]).
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, StorageError> {
        let dir = dir.into();
        create_private_dir(&dir)?;
        let storage = Self {
            dir,
            max_bytes: MAX_FILE_BYTES,
        };
        let _lock = storage.lock()?;
        remove_orphan_temps(&storage.dir)?;
        Ok(storage)
    }

    /// Teto do arquivo, ao ler e ao gravar (acima: [`StorageError::TooBig`]
    /// ao ler; ao gravar, quem chama confere antes com [`Self::encode`]).
    pub fn with_max_bytes(mut self, max: u64) -> Self {
        self.max_bytes = max.min(MAX_FILE_BYTES);
        self
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    /// Toma a trava de escritor, esperando até [`LOCK_WAIT`] por outro
    /// processo que esteja no meio de um pedido.
    pub fn lock(&self) -> Result<FileLock, StorageError> {
        self.lock_within(LOCK_WAIT)
    }

    fn lock_within(&self, wait: std::time::Duration) -> Result<FileLock, StorageError> {
        let file = open_lock_file(&self.dir)?;
        let until = std::time::Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(FileLock(file)),
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(LOCK_POLL)
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(StorageError::Busy),
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }

    /// O arquivo com a identidade dele; `None` se nunca foi gravado. Pede a
    /// trava (de quem chama) para que leitura e gravação não se cruzem.
    pub fn read(&self, _lock: &FileLock) -> Result<Option<(Stamp, Layout)>, StorageError> {
        let path = self.path();
        let Some(bytes) = read_private_file(&path, self.max_bytes)? else {
            return Ok(None);
        };
        let version = serde_json::from_slice::<serde_json::Value>(&bytes)?
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if version != u64::from(FORMAT_VERSION) {
            return Err(StorageError::UnknownVersion(version));
        }
        let file = serde_json::from_slice::<FileIn>(&bytes)?;
        let mut layout = file.layout;
        check_depth(&layout)?;
        layout.repair_refs();
        let stamp = Stamp {
            instance: file.instance,
            generation: file.generation,
        };
        Ok(Some((stamp, layout)))
    }

    /// Os bytes que [`Self::write`] gravaria: quem chama mede antes de
    /// aceitar a mudança.
    pub fn encode(stamp: Stamp, layout: &Layout) -> Result<Vec<u8>, StorageError> {
        check_depth(layout)?;
        Ok(serde_json::to_vec(&FileOut {
            version: FORMAT_VERSION,
            stamp,
            layout,
        })?)
    }

    /// Grava `bytes` (de [`Self::encode`]) por cima, atômico.
    pub fn write(&self, _lock: &FileLock, bytes: &[u8]) -> Result<(), StorageError> {
        if bytes.len() as u64 > self.max_bytes {
            return Err(StorageError::TooBig {
                max: self.max_bytes,
            });
        }
        write_atomic(&self.dir, &self.path(), bytes)?;
        Ok(())
    }
}

/// Pelo [`crate::Registry`] (um processo só, como o app no Windows): cada
/// gravação toma a trava e sobe a geração do arquivo, para que um
/// [`crate::SharedRegistry`] na mesma pasta veja a mudança.
impl Storage for FileStorage {
    fn load(&self) -> Result<Option<Layout>, StorageError> {
        let lock = self.lock()?;
        Ok(self.read(&lock)?.map(|(_, layout)| layout))
    }

    fn save(&self, layout: &Layout) -> Result<(), StorageError> {
        let lock = self.lock()?;
        let stamp = match self.read(&lock) {
            Ok(Some((stamp, _))) if !stamp.instance.is_nil() => Stamp {
                generation: stamp.generation + 1,
                ..stamp
            },
            Ok(Some((stamp, _))) => Stamp {
                instance: uuid::Uuid::new_v4(),
                generation: stamp.generation + 1,
            },
            // Nada gravado, ou ilegível: o `Registry` já decidiu regravar.
            _ => Stamp {
                instance: uuid::Uuid::new_v4(),
                generation: 1,
            },
        };
        self.write(&lock, &Self::encode(stamp, layout)?)
    }
}

/// Árvore acima do teto é erro claro, nunca layout vazio nem arquivo que
/// não reabre.
fn check_depth(layout: &Layout) -> Result<(), StorageError> {
    match layout.max_pane_depth() {
        depth if depth > MAX_PANE_DEPTH => Err(StorageError::TooDeep(depth)),
        _ => Ok(()),
    }
}

/// Lê o arquivo sem seguir symlink (`O_NOFOLLOW`; `O_NONBLOCK` para um FIFO
/// no lugar não travar a abertura) e confere pelo descritor aberto: arquivo
/// regular, do próprio usuário, até `max` bytes. `None` se não existe.
fn read_private_file(path: &Path, max: u64) -> Result<Option<Vec<u8>>, StorageError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(StorageError::Unsafe(format!(
                "{} é um symlink",
                path.display()
            )))
        }
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(StorageError::Unsafe(format!(
            "{} não é um arquivo",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `getuid` não falha nem mexe em memória.
        if meta.uid() != unsafe { libc::getuid() } {
            return Err(StorageError::Unsafe(format!(
                "{} pertence a outro usuário",
                path.display()
            )));
        }
    }
    if meta.len() > max {
        return Err(StorageError::TooBig { max });
    }
    // O tamanho pode crescer entre o `fstat` e a leitura: o teto vale de novo.
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(StorageError::TooBig { max });
    }
    Ok(Some(bytes))
}

/// Abre `<dir>/registry.lock` (0600, sem seguir symlink).
fn open_lock_file(dir: &Path) -> Result<std::fs::File, StorageError> {
    let path = dir.join(LOCK_NAME);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(StorageError::Unsafe(format!(
                "{} é um symlink",
                path.display()
            )))
        }
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(StorageError::Unsafe(format!(
            "{} não é um arquivo",
            path.display()
        )));
    }
    Ok(file)
}

/// Prefixo e sufixo do temporário: `.registry.json.<uuid>.tmp`.
const TEMP_SUFFIX: &str = ".tmp";

fn temp_prefix() -> String {
    format!(".{FILE_NAME}.")
}

/// O nome é um temporário nosso: prefixo, uuid e sufixo, nada mais.
fn is_temp_name(name: &str) -> bool {
    name.strip_prefix(&temp_prefix())
        .and_then(|rest| rest.strip_suffix(TEMP_SUFFIX))
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
}

/// Apaga temporários órfãos (gravação interrompida por queda): só arquivo
/// regular e só no padrão do [`write_atomic`]; symlink, pasta e outro nome
/// ficam.
fn remove_orphan_temps(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let is_ours = entry.file_name().to_str().is_some_and(is_temp_name);
        // `file_type` da entrada não segue symlink.
        if is_ours && entry.file_type()?.is_file() {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Grava em `<dir>/.registry.json.<uuid>.tmp` (0600, `create_new`), `fsync`,
/// `rename` por cima do arquivo e `fsync` da pasta.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!(
        "{}{}{TEMP_SUFFIX}",
        temp_prefix(),
        uuid::Uuid::new_v4().simple()
    ));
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
            if std::fs::symlink_metadata(dir)?.mode() & 0o077 != 0 {
                return Err(StorageError::Unsafe(format!(
                    "{} segue aberta a outros usuários",
                    dir.display()
                )));
            }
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
        let mut names: Vec<_> = std::fs::read_dir(tmp.path().join("reg"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                std::ffi::OsString::from(FILE_NAME),
                std::ffi::OsString::from(LOCK_NAME)
            ]
        );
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
    fn version_beyond_u32_is_unknown_not_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        // 2^32 + 1: truncado para u32 daria 1.
        std::fs::write(
            storage.path(),
            br#"{"version":4294967297,"sessions":[],"active_session":null}"#,
        )
        .unwrap();
        assert!(matches!(
            storage.load(),
            Err(StorageError::UnknownVersion(4294967297))
        ));
    }

    #[test]
    fn null_ratio_reads_as_half() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        storage.save(&sample()).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(storage.path()).unwrap()).unwrap();
        json["sessions"][0]["tabs"][0]["root"]["ratio"] = serde_json::Value::Null;
        std::fs::write(storage.path(), serde_json::to_vec(&json).unwrap()).unwrap();
        let back = storage.load().unwrap().unwrap();
        let Some(crate::PaneNode::Split { ratio, .. }) = &back.sessions[0].tabs[0].root else {
            panic!("split");
        };
        assert_eq!(*ratio, 0.5);
    }

    #[test]
    fn tree_at_the_depth_cap_reopens_and_deeper_is_a_clear_error() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        let mut layout = Layout::default();
        let bottom = crate::layout::tests::deepest(&mut layout);
        storage.save(&layout).unwrap();
        let back = storage.load().unwrap().unwrap();
        assert_eq!(back.max_pane_depth(), MAX_PANE_DEPTH);

        // Um nível a mais, por fora do `split_pane`: a gravação recusa...
        let mut deep = layout.clone();
        deep.sessions[0].tabs[0]
            .root
            .as_mut()
            .unwrap()
            .split_leaf(bottom, crate::SplitKind::H, Uuid::new_v4())
            .unwrap();
        assert!(matches!(
            storage.save(&deep),
            Err(StorageError::TooDeep(d)) if d == MAX_PANE_DEPTH + 1
        ));
        // ...e um arquivo assim (escrito por fora) não abre vazio: dá erro.
        let bytes = serde_json::to_vec(&FileOut {
            version: FORMAT_VERSION,
            stamp: Stamp {
                instance: Uuid::new_v4(),
                generation: 1,
            },
            layout: &deep,
        })
        .unwrap();
        std::fs::write(storage.path(), bytes).unwrap();
        assert!(matches!(storage.load(), Err(StorageError::TooDeep(_))));
    }

    #[test]
    fn nan_ratio_round_trips_as_half() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        let mut layout = sample();
        if let Some(crate::PaneNode::Split { ratio, .. }) = layout.sessions[0].tabs[0].root.as_mut()
        {
            *ratio = f64::NAN;
        }
        storage.save(&layout).unwrap();
        let back = storage.load().unwrap().unwrap();
        let Some(crate::PaneNode::Split { ratio, .. }) = &back.sessions[0].tabs[0].root else {
            panic!("split");
        };
        assert_eq!(*ratio, 0.5);
    }

    #[cfg(unix)]
    #[test]
    fn read_does_not_follow_symlinks_nor_hang_on_a_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.json");
        std::fs::write(&target, br#"{"version":1,"sessions":[]}"#).unwrap();
        let link = tmp.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(
            read_private_file(&link, MAX_FILE_BYTES),
            Err(StorageError::Unsafe(_))
        ));
        assert!(read_private_file(&target, MAX_FILE_BYTES)
            .unwrap()
            .is_some());

        let fifo = tmp.path().join("fifo.json");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c` é um caminho C válido até o fim da chamada.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            read_private_file(&fifo, MAX_FILE_BYTES),
            Err(StorageError::Unsafe(_))
        ));
    }

    #[test]
    fn open_removes_orphan_temps_of_its_own_pattern_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        FileStorage::open(&dir).unwrap();
        let temp_name = || format!(".{FILE_NAME}.{}.tmp", Uuid::new_v4().simple());
        let orphan = dir.join(temp_name());
        std::fs::write(&orphan, b"{").unwrap();
        let other = dir.join(format!(".{FILE_NAME}.bak"));
        std::fs::write(&other, b"{").unwrap();
        let folder = dir.join(temp_name());
        std::fs::create_dir(&folder).unwrap();
        #[cfg(unix)]
        let link = {
            let target = tmp.path().join("target");
            std::fs::write(&target, b"x").unwrap();
            let link = dir.join(temp_name());
            std::os::unix::fs::symlink(&target, &link).unwrap();
            link
        };
        FileStorage::open(&dir).unwrap();
        assert!(!orphan.exists());
        assert!(other.exists());
        assert!(folder.is_dir());
        #[cfg(unix)]
        assert!(std::fs::symlink_metadata(&link).is_ok());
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

    /// A trava só dura um pedido: enquanto um processo a segura, o outro
    /// espera e, passada a espera, recebe `Busy`; solta, o outro a toma.
    #[test]
    fn the_lock_is_held_per_request_not_per_open() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        let first = FileStorage::open(&dir).unwrap();
        // Abrir não segura a trava: outro abre a mesma pasta.
        let second = FileStorage::open(&dir).unwrap();
        let held = first.lock().unwrap();
        assert!(matches!(
            second.lock_within(std::time::Duration::from_millis(30)),
            Err(StorageError::Busy)
        ));
        drop(held);
        second.lock().unwrap();
    }

    /// Cada gravação pelo `Storage` sobe a geração do arquivo e guarda a
    /// mesma `instance`.
    #[test]
    fn saves_keep_the_instance_and_bump_the_generation() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        storage.save(&sample()).unwrap();
        let lock = storage.lock().unwrap();
        let (a, _) = storage.read(&lock).unwrap().unwrap();
        drop(lock);
        storage.save(&sample()).unwrap();
        let lock = storage.lock().unwrap();
        let (b, _) = storage.read(&lock).unwrap().unwrap();
        assert!(!a.instance.is_nil());
        assert_eq!(b.instance, a.instance);
        assert_eq!(b.generation, a.generation + 1);
    }

    /// Arquivo acima do teto: erro claro com o caminho de recuperação, e o
    /// arquivo fica como está.
    #[test]
    fn a_file_above_the_cap_is_a_clear_error_and_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg"))
            .unwrap()
            .with_max_bytes(64);
        let big = format!(
            r#"{{"version":1,"sessions":[],"pad":"{}"}}"#,
            "x".repeat(100)
        );
        std::fs::write(storage.path(), &big).unwrap();
        let err = storage.load().unwrap_err();
        assert!(matches!(err, StorageError::TooBig { max: 64 }));
        assert!(
            err.public_message().contains("mova o registry.json"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(storage.path()).unwrap(), big);
        let lock = storage.lock().unwrap();
        assert!(matches!(
            storage.write(&lock, big.as_bytes()),
            Err(StorageError::TooBig { .. })
        ));
    }

    /// O erro que sai do processo não leva caminho nem trecho do arquivo.
    #[test]
    fn public_messages_carry_no_path_nor_file_content() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FileStorage::open(tmp.path().join("reg")).unwrap();
        std::fs::write(
            storage.path(),
            br#"{"version":1,"sessions":"sk-FAKE-secret-in-the-file"}"#,
        )
        .unwrap();
        let err = storage.load().unwrap_err();
        assert!(err.to_string().contains("sk-FAKE"), "{err}");
        let public = err.public_message();
        assert!(!public.contains("sk-FAKE"), "{public}");
        assert!(public.contains("linha 1"), "{public}");

        let dir = tmp.path().to_string_lossy().into_owned();
        for err in [
            StorageError::Unsafe(format!("{dir}/reg é um symlink")),
            StorageError::Other(format!("{dir}/tyba.db travado")),
            StorageError::Io(std::io::Error::other(format!("{dir}/x"))),
        ] {
            let public = err.public_message();
            assert!(!public.contains(&dir), "{public}");
        }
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
