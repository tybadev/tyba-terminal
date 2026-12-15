//! O registro vivo: o [`Layout`] atrás de um lock com contador de gerações,
//! gravado pelo [`Storage`] a cada mudança, com rótulos e títulos redigidos
//! antes de sair da memória.

use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;

use crate::layout::Layout;
use crate::ops::{Change, Outcome};
use crate::storage::{Storage, StorageError};
use crate::tree::MAX_PANE_DEPTH;
use crate::RegistryError;

/// A redação de segredos (princípio 10), de quem abre o registro: o daemon
/// passa a do app (`session::redact`) com os padrões do `tyba-redact` por
/// cima, sempre (`tyba-ptyd::registry_host`).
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

    /// Muda o layout e grava. `f` trabalha numa cópia, e a cópia vai ao
    /// disco ANTES de entrar na memória: com erro de `f` (mesmo depois de já
    /// ter mexido) ou da gravação, a memória fica como estava e a geração não
    /// sobe. A gravação acontece ainda sob o lock: duas mudanças seguidas
    /// chegam ao disco na ordem em que aconteceram.
    ///
    /// O erro é o de quem chama (`E`), para `f` poder recusar com um motivo
    /// que o registro não conhece; o da gravação chega por `From`.
    pub fn update<R, E: From<RegistryError>>(
        &self,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<R, E> {
        self.update_at(None, f).map(|(_, out)| out)
    }

    /// [`Self::update`] que devolve a geração nova, lida sob o mesmo lock.
    /// Com `expect`, só muda se a geração atual é essa: quem mandou um
    /// layout inteiro a partir de um snapshot velho recebe
    /// [`RegistryError::Stale`] e nada muda.
    pub fn update_at<R, E: From<RegistryError>>(
        &self,
        expect: Option<u64>,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<(u64, R), E> {
        let mut layout = self.lock.write();
        let current = self.generation.load(Ordering::SeqCst);
        if let Some(expected) = expect.filter(|e| *e != current) {
            return Err(E::from(RegistryError::Stale { expected, current }));
        }
        let mut next = layout.clone();
        let out = f(&mut next)?;
        self.save_locked(&next)
            .map_err(|e| E::from(RegistryError::from(e)))?;
        *layout = next;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        Ok((generation, out))
    }

    /// Uma mutação da API ([`Change`]); devolve a geração nova.
    pub fn change(&self, change: Change) -> Result<(u64, Outcome), RegistryError> {
        self.update_at(None, |l| l.apply(change))
    }

    /// Troca o layout inteiro (a migração do SQLite do app, e o que é opaco
    /// para o registro: telas, zoom). A árvore passa pelo teto de
    /// profundidade, pelos tetos dos campos, pela recusa de id repetido e
    /// pelo conserto das referências antes de entrar; o histórico de abas
    /// das sessões que continuam fica.
    pub fn replace(&self, layout: Layout, expect: Option<u64>) -> Result<u64, RegistryError> {
        let depth = layout.max_pane_depth();
        if depth > MAX_PANE_DEPTH {
            return Err(RegistryError::TreeTooDeep(depth));
        }
        layout.validate()?;
        self.update_at(expect, |l| -> Result<(), RegistryError> {
            let mut next = layout;
            next.repair_refs();
            next.carry_history_from(l);
            *l = next;
            Ok(())
        })
        .map(|(generation, ())| generation)
    }

    /// Só para o app, com o armazenamento no mesmo processo (o SQLite de
    /// hoje): a mudança entra na memória e sobe a geração MESMO se a gravação
    /// falhar; o erro da gravação volta a quem chamou, que o registra. Disco
    /// cheio não pode impedir o dono de abrir aba ou fechar pane. O daemon
    /// nunca usa isto: o cliente do outro lado precisa de "nada mudou".
    pub fn update_best_effort<R, E: From<RegistryError>>(
        &self,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut layout = self.lock.write();
        let mut next = layout.clone();
        let out = f(&mut next)?;
        *layout = next;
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
        let mut next = layout.clone();
        let out = f(&mut next)?;
        *layout = next;
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(out)
    }

    /// Grava o layout como está (depois de um [`Self::update_unsaved`]).
    pub fn save(&self) -> Result<(), RegistryError> {
        let layout = self.lock.write();
        Ok(self.save_locked(&layout)?)
    }

    /// O snapshot que sai do processo (CLI, remoto, o app pelo socket):
    /// rótulos e títulos redigidos, como no disco.
    pub fn snapshot_redacted(&self) -> (u64, Layout) {
        let layout = self.lock.read();
        (
            self.generation.load(Ordering::SeqCst),
            self.redacted(&layout),
        )
    }

    fn save_locked(&self, layout: &Layout) -> Result<(), StorageError> {
        self.storage.save(&self.redacted(layout))
    }

    fn redacted(&self, layout: &Layout) -> Layout {
        redact_layout(&self.redact, layout)
    }
}

/// A cópia que sai da memória (disco, fio): rótulo da sessão e título das
/// abas passam pela redação (podem vir do terminal, OSC 0/2).
pub(crate) fn redact_layout(redact: &Redact, layout: &Layout) -> Layout {
    let mut out = layout.clone();
    for session in out.sessions.iter_mut() {
        session.label = redact(&session.label);
        for tab in session.tabs.iter_mut() {
            if let Some(title) = tab.title.as_mut() {
                *title = redact(title);
            }
        }
    }
    out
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

    #[test]
    fn replace_checks_the_generation_and_the_depth() {
        let mem = Arc::new(MemoryStorage::default());
        let reg = Registry::open(Box::new(Shared(mem.clone())), fake_redact()).unwrap();
        let mut next = Layout::default();
        next.create_session("novo", None, Uuid::new_v4(), Tag::default())
            .unwrap();
        // Snapshot velho: nada muda.
        reg.change(crate::Change::CreateSession {
            label: "dev".into(),
            repo_root: None,
            pty: Uuid::new_v4(),
            lock_label: false,
            color: None,
            group: None,
        })
        .unwrap();
        assert!(matches!(
            reg.replace(next.clone(), Some(0)),
            Err(RegistryError::Stale {
                expected: 0,
                current: 1
            })
        ));
        assert_eq!(reg.read(|l| l.sessions[0].label.clone()), "dev");
        // Na geração certa, troca e grava.
        assert_eq!(reg.replace(next.clone(), Some(1)).unwrap(), 2);
        assert_eq!(mem.saved().unwrap().sessions[0].label, "novo");
        // Árvore funda demais nem entra.
        let mut deep = Layout::default();
        let bottom = crate::layout::tests::deepest(&mut deep);
        deep.sessions[0].tabs[0]
            .root
            .as_mut()
            .unwrap()
            .split_leaf(bottom, crate::SplitKind::H, Uuid::new_v4())
            .unwrap();
        assert!(matches!(
            reg.replace(deep, None),
            Err(RegistryError::TreeTooDeep(_))
        ));
        assert_eq!(reg.snapshot().0, 2);
    }

    /// Disco que recusa a gravação (cheio, sem permissão).
    struct Failing;

    impl Storage for Failing {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            Ok(None)
        }
        fn save(&self, _: &Layout) -> Result<(), StorageError> {
            Err(StorageError::Io(std::io::Error::other("disco cheio")))
        }
    }

    /// Erro de gravação = nada mudou: memória, geração e (claro) disco.
    #[test]
    fn a_failed_save_changes_nothing() {
        let reg = Registry::open(Box::new(Failing), fake_redact()).unwrap();
        let err = reg.change(crate::Change::CreateSession {
            label: "dev".into(),
            repo_root: None,
            pty: Uuid::new_v4(),
            lock_label: false,
            color: None,
            group: None,
        });
        assert!(matches!(err, Err(RegistryError::Storage(_))));
        assert_eq!(reg.snapshot(), (0, Layout::default()));
        let mut next = Layout::default();
        next.create_session("x", None, Uuid::new_v4(), Tag::default())
            .unwrap();
        assert!(reg.replace(next, Some(0)).is_err());
        assert_eq!(reg.snapshot(), (0, Layout::default()));
    }

    /// O caminho do app: com a gravação falhando, a mudança fica na memória
    /// (e a geração sobe), e o erro volta.
    #[test]
    fn best_effort_keeps_the_change_when_the_save_fails() {
        let reg = Registry::open(Box::new(Failing), fake_redact()).unwrap();
        let err = reg
            .update_best_effort(|l| l.create_session("dev", None, Uuid::new_v4(), Tag::default()));
        assert!(matches!(err, Err(RegistryError::Storage(_))));
        assert_eq!(reg.snapshot().0, 1);
        assert_eq!(reg.read(|l| l.sessions.len()), 1);
    }

    /// A troca inteira guarda o histórico de abas das sessões que continuam
    /// e recusa id repetido e texto acima do teto.
    #[test]
    fn replace_keeps_history_and_refuses_duplicates_and_long_text() {
        let reg = Registry::open(Box::new(MemoryStorage::default()), fake_redact()).unwrap();
        reg.update(|l| l.create_session("dev", None, Uuid::new_v4(), Tag::default()))
            .unwrap();
        let t1 = reg.update(|l| l.create_tab(Uuid::new_v4(), None)).unwrap();
        reg.update(|l| l.create_tab(Uuid::new_v4(), None)).unwrap();
        let (generation, mut layout) = reg.snapshot();
        layout.sessions[0].history.clear(); // o fio não traz histórico
        layout.sessions[0].side_view = Some("git:abc".into());
        let generation = reg.replace(layout.clone(), Some(generation)).unwrap();
        assert!(reg.update(|l| l.back_tab()).unwrap());
        assert_eq!(reg.read(|l| l.sessions[0].active_tab), Some(t1));

        let mut dup = layout.clone();
        let tab = dup.sessions[0].tabs[0].clone();
        dup.sessions[0].tabs.push(tab);
        assert!(matches!(
            reg.replace(dup, None),
            Err(RegistryError::DuplicateId(_))
        ));
        let mut long = layout;
        long.sessions[0].tabs[0].title = Some("t".repeat(crate::layout::MAX_LABEL_BYTES + 1));
        assert!(matches!(
            reg.replace(long, None),
            Err(RegistryError::FieldTooLong { field: "title", .. })
        ));
        assert_eq!(reg.snapshot().0, generation + 1);
    }

    /// O que sai do processo vai redigido; o `Debug` não mostra texto.
    #[test]
    fn snapshot_out_and_debug_are_redacted() {
        let reg = Registry::open(Box::new(MemoryStorage::default()), fake_redact()).unwrap();
        let (generation, outcome) = reg
            .change(crate::Change::CreateSession {
                label: "key sk-FAKE0000".into(),
                repo_root: Some("/home/fulano/sk-FAKE2222".into()),
                pty: Uuid::new_v4(),
                lock_label: true,
                color: None,
                group: Some("sk-FAKE3333".into()),
            })
            .unwrap();
        assert_eq!(generation, 1);
        assert!(matches!(outcome, crate::Outcome::Session { .. }));
        reg.update(|l| -> Result<(), RegistryError> {
            l.sessions[0].tabs[0].title = Some("export sk-FAKE1111".into());
            Ok(())
        })
        .unwrap();
        let (generation, out) = reg.snapshot_redacted();
        assert_eq!(generation, 2);
        assert_eq!(out.sessions[0].label, "key [redacted]");
        assert_eq!(
            out.sessions[0].tabs[0].title.as_deref(),
            Some("export [redacted]")
        );
        let shown = format!("{:?}", reg.snapshot().1);
        assert!(!shown.contains("sk-FAKE"), "{shown}");
        assert!(!shown.contains("fulano"), "{shown}");
    }
}
