//! O registro vivo: o [`Layout`] atrás de um lock com contador de gerações,
//! gravado pelo [`Storage`] a cada mudança, com rótulos e títulos redigidos
//! antes de sair da memória.

use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;

use crate::layout::Layout;
use crate::storage::{Storage, StorageError};
use crate::RegistryError;

/// A redação de segredos (princípio 10). Na S1 o app passa a dele
/// (`session::redact`); na S4 ela vira crate comum.
pub type Redact = Box<dyn Fn(&str) -> String + Send + Sync>;

pub struct Registry {
    lock: RwLock<Layout>,
    /// Sobe DENTRO do lock de escrita: quem lê `(geração, layout)` sob o lock
    /// de leitura recebe um par coerente — geração maior é layout mais novo
    /// (o que deixa o `tyba events` descartar um layout velho).
    generation: AtomicU64,
    storage: Box<dyn Storage>,
    redact: Redact,
}

impl Registry {
    /// Abre o registro com o que o `storage` tem (vazio se nada salvo). Erro
    /// de leitura sobe: quem chamou decide, o registro não apaga o arquivo.
    pub fn open(storage: Box<dyn Storage>, redact: Redact) -> Result<Self, RegistryError> {
        let layout = storage.load()?.unwrap_or_default();
        Ok(Self::new(layout, storage, redact))
    }

    /// Começa de `layout` sem ler o `storage` (que só recebe as gravações).
    /// É o caminho do app: o boot dele lê o SQLite com as migrações e a poda
    /// de PTY morto que são dele, e instala o resultado com [`Self::update`].
    pub fn new(layout: Layout, storage: Box<dyn Storage>, redact: Redact) -> Self {
        Self {
            lock: RwLock::new(layout),
            generation: AtomicU64::new(0),
            storage,
            redact,
        }
    }

    pub fn snapshot(&self) -> (u64, Layout) {
        let layout = self.lock.read();
        (self.generation.load(Ordering::SeqCst), layout.clone())
    }

    pub fn read<R>(&self, f: impl FnOnce(&Layout) -> R) -> R {
        f(&self.lock.read())
    }

    /// Muda o layout e grava. `f` trabalha numa cópia: com erro dela (mesmo
    /// depois de já ter mexido) a memória fica como estava, nada é gravado e
    /// a geração não sobe. A gravação acontece ainda sob o lock: duas
    /// mudanças seguidas chegam ao disco na ordem em que aconteceram.
    ///
    /// O erro é o de quem chama (`E`), para `f` poder recusar com um motivo
    /// que o registro não conhece; o da gravação chega por `From`. Erro de
    /// gravação deixa a mudança na memória, como no app de hoje.
    pub fn update<R, E: From<RegistryError>>(
        &self,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut layout = self.lock.write();
        let out = Self::apply(&mut layout, f)?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.save_locked(&layout)
            .map_err(|e| E::from(RegistryError::from(e)))?;
        Ok(out)
    }

    /// Muda sem gravar: o arrasto do divisor, que grava só ao soltar.
    pub fn update_unsaved<R, E>(
        &self,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut layout = self.lock.write();
        let out = Self::apply(&mut layout, f)?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(out)
    }

    /// Roda `f` numa cópia e só troca o layout se ela deu certo.
    fn apply<R, E>(
        layout: &mut Layout,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut next = layout.clone();
        let out = f(&mut next)?;
        *layout = next;
        Ok(out)
    }

    /// Grava o layout como está (depois de um [`Self::update_unsaved`]).
    pub fn save(&self) -> Result<(), RegistryError> {
        let layout = self.lock.write();
        Ok(self.save_locked(&layout)?)
    }

    fn save_locked(&self, layout: &Layout) -> Result<(), StorageError> {
        self.storage.save(&self.redacted(layout))
    }

    /// A cópia que vai para o disco: rótulo da sessão e título das abas
    /// passam pela redação (podem vir do terminal, OSC 0/2).
    fn redacted(&self, layout: &Layout) -> Layout {
        let mut out = layout.clone();
        for session in out.sessions.iter_mut() {
            session.label = (self.redact)(&session.label);
            for tab in session.tabs.iter_mut() {
                if let Some(title) = tab.title.as_mut() {
                    *title = (self.redact)(title);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uuid::Uuid;

    use super::*;
    use crate::layout::Tag;
    use crate::storage::{FileStorage, MemoryStorage};

    /// Redator de teste: o padrão `sk-...` vira marca, como no app.
    fn fake_redact() -> Redact {
        Box::new(|s: &str| {
            s.split(' ')
                .map(|w| {
                    if w.starts_with("sk-") {
                        "[redacted]"
                    } else {
                        w
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    struct Shared(Arc<MemoryStorage>);

    impl Storage for Shared {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            self.0.load()
        }
        fn save(&self, layout: &Layout) -> Result<(), StorageError> {
            self.0.save(layout)
        }
    }

    #[test]
    fn labels_and_titles_are_redacted_on_disk_only() {
        let mem = Arc::new(MemoryStorage::default());
        let reg = Registry::open(Box::new(Shared(mem.clone())), fake_redact()).unwrap();
        let s = reg
            .update(|l| l.create_session("dev", None, Uuid::new_v4(), Tag::default()))
            .unwrap();
        reg.update(|l| -> Result<(), RegistryError> {
            l.rename_session(s, "key sk-FAKE0000")?;
            l.sessions[0].tabs[0].title = Some("export sk-FAKE1111".into());
            Ok(())
        })
        .unwrap();
        let saved = mem.saved().unwrap();
        assert_eq!(saved.sessions[0].label, "key [redacted]");
        assert_eq!(
            saved.sessions[0].tabs[0].title.as_deref(),
            Some("export [redacted]")
        );
        // Na memória fica o que o dono digitou (a tela mostra o que ele vê).
        assert_eq!(reg.read(|l| l.sessions[0].label.clone()), "key sk-FAKE0000");
    }

    #[test]
    fn failed_update_neither_saves_nor_bumps_generation() {
        let mem = Arc::new(MemoryStorage::default());
        let reg = Registry::open(Box::new(Shared(mem.clone())), fake_redact()).unwrap();
        let err = reg.update(|l| l.close_tab(Uuid::new_v4()));
        assert!(matches!(err, Err(RegistryError::TabNotFound(_))));
        assert_eq!(reg.snapshot().0, 0);
        assert!(mem.saved().is_none());
    }

    #[test]
    fn update_that_changes_then_fails_leaves_memory_untouched() {
        let mem = Arc::new(MemoryStorage::default());
        let reg = Registry::open(Box::new(Shared(mem.clone())), fake_redact()).unwrap();
        let s = reg
            .update(|l| l.create_session("dev", None, Uuid::new_v4(), Tag::default()))
            .unwrap();
        let before = reg.snapshot();
        let saved = mem.saved();
        let err = reg.update(|l| -> Result<_, RegistryError> {
            l.rename_session(s, "outro")?;
            l.close_tab(Uuid::new_v4())
        });
        assert!(matches!(err, Err(RegistryError::TabNotFound(_))));
        let err = reg.update_unsaved(|l| -> Result<_, RegistryError> {
            l.rename_session(s, "outro")?;
            l.close_tab(Uuid::new_v4())
        });
        assert!(matches!(err, Err(RegistryError::TabNotFound(_))));
        assert_eq!(reg.snapshot(), before);
        assert_eq!(mem.saved(), saved);
    }

    #[test]
    fn generation_grows_with_every_change_and_unsaved_waits_for_save() {
        let mem = Arc::new(MemoryStorage::default());
        let reg = Registry::open(Box::new(Shared(mem.clone())), fake_redact()).unwrap();
        let p = Uuid::new_v4();
        reg.update(|l| l.create_session("dev", None, p, Tag::default()))
            .unwrap();
        let pane = reg.read(|l| l.locate_pty(p).unwrap().2);
        reg.update(|l| l.split_pane(pane, crate::SplitKind::H, Uuid::new_v4()))
            .unwrap();
        let split = reg.read(|l| l.sessions[0].tabs[0].root.as_ref().unwrap().id());
        reg.update_unsaved(|l| l.set_split_ratio(split, 0.3))
            .unwrap();
        let (generation, layout) = reg.snapshot();
        assert_eq!(generation, 3);
        assert_ne!(mem.saved().unwrap(), layout);
        reg.save().unwrap();
        assert_eq!(mem.saved().unwrap(), layout);
    }

    #[test]
    fn reopening_from_file_brings_the_layout_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        let p = Uuid::new_v4();
        let saved = {
            let reg =
                Registry::open(Box::new(FileStorage::open(&dir).unwrap()), fake_redact()).unwrap();
            reg.update(|l| l.create_session("dev", None, p, Tag::default()))
                .unwrap();
            reg.snapshot().1
        };
        let reg =
            Registry::open(Box::new(FileStorage::open(&dir).unwrap()), fake_redact()).unwrap();
        let (generation, layout) = reg.snapshot();
        assert_eq!(generation, 0);
        assert_eq!(layout, saved);
        assert_eq!(layout.session_short_ids().len(), 1);
    }
}
