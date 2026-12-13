//! O registro no arquivo próprio, para mais de um processo: o daemon e o da
//! versão seguinte, que numa atualização com PTYs vivos ficam de pé juntos
//! no mesmo perfil (ADR de 2026-12-12, decisão 2: o registro sobrevive à
//! troca de daemon).
//!
//! Cada pedido toma a trava do arquivo ([`FileStorage::lock`]), relê o
//! arquivo se a identidade dele ([`Stamp`]) mudou, aplica numa cópia, mede,
//! grava e só então troca a memória; a trava cai no fim do pedido. Nenhum
//! processo segura o registro enquanto vive.
//!
//! - **Nada muda pela metade:** erro da mudança, do teto ou da gravação
//!   deixa memória, geração e disco como estavam.
//! - **Teto do snapshot:** o que vai ao disco é o snapshot redigido; ele é
//!   medido antes de aceitar a mudança. O `Get` serializa o mesmo snapshot,
//!   então quem escolhe o teto com margem para o quadro garante que o `Get`
//!   sempre cabe.
//! - **Histórico de abas:** memória de uso, não vai ao disco. Fica nas
//!   sessões que continuam, numa troca inteira ou quando outro processo
//!   mudou o arquivo.

use parking_lot::Mutex;
use uuid::Uuid;

use crate::layout::Layout;
use crate::ops::{Change, Outcome};
use crate::registry::{redact_layout, Redact};
use crate::storage::{FileLock, FileStorage, Stamp};
use crate::tree::MAX_PANE_DEPTH;
use crate::RegistryError;

/// Em cima de quê uma troca inteira pode entrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceGuard {
    /// Só se o arquivo ainda é este (`instance` e `generation`).
    Version(Stamp),
    /// A migração: só se o registro nunca foi gravado.
    Empty,
}

struct State {
    stamp: Stamp,
    /// O arquivo existe (já foi gravado por alguém).
    written: bool,
    /// O layout como o dono o vê (sem redação, com histórico).
    layout: Layout,
}

impl State {
    /// Nunca gravado: uma `instance` só desta memória, que vira a do arquivo
    /// na primeira gravação.
    fn fresh() -> Self {
        State {
            stamp: Stamp {
                instance: Uuid::new_v4(),
                generation: 0,
            },
            written: false,
            layout: Layout::default(),
        }
    }
}

pub struct SharedRegistry {
    storage: FileStorage,
    redact: Redact,
    max_bytes: usize,
    state: Mutex<State>,
}

impl SharedRegistry {
    /// Abre a pasta (0700, conferida) sem ler o arquivo: quem lê é cada
    /// pedido. `max_bytes` é o teto do snapshot redigido gravado (e do
    /// arquivo lido).
    pub fn open(
        dir: impl Into<std::path::PathBuf>,
        redact: Redact,
        max_bytes: usize,
    ) -> Result<Self, RegistryError> {
        let storage = FileStorage::open(dir)?.with_max_bytes(max_bytes as u64);
        Ok(Self {
            storage,
            redact,
            max_bytes,
            state: Mutex::new(State::fresh()),
        })
    }

    /// Com a trava: traz a memória para o que está no arquivo, se outro
    /// processo o mudou (ou o tirou do lugar, para recomeçar).
    fn sync(&self, state: &mut State, lock: &FileLock) -> Result<(), RegistryError> {
        match self.storage.read(lock)? {
            None if state.written => *state = State::fresh(),
            None => {}
            Some((stamp, _)) if state.written && stamp == state.stamp => {}
            Some((stamp, mut layout)) => {
                layout.carry_history_from(&state.layout);
                *state = State {
                    stamp,
                    written: true,
                    layout,
                };
            }
        }
        Ok(())
    }

    /// O snapshot redigido e a identidade dele.
    pub fn snapshot_redacted(&self) -> Result<(Stamp, Layout), RegistryError> {
        let mut state = self.state.lock();
        let lock = self.storage.lock()?;
        self.sync(&mut state, &lock)?;
        drop(lock);
        Ok((state.stamp, redact_layout(&self.redact, &state.layout)))
    }

    /// Muda o layout e grava, tudo sob a trava do arquivo. `f` trabalha numa
    /// cópia; a cópia passa pelos tetos dos campos, pela recusa de id
    /// repetido e pelo teto do snapshot redigido, vai ao disco e só então
    /// entra na memória.
    pub fn update_at<R, E: From<RegistryError>>(
        &self,
        guard: Option<ReplaceGuard>,
        f: impl FnOnce(&mut Layout) -> Result<R, E>,
    ) -> Result<(Stamp, R), E> {
        let mut state = self.state.lock();
        let lock = self.storage.lock().map_err(RegistryError::from)?;
        self.sync(&mut state, &lock)?;
        match guard {
            Some(ReplaceGuard::Version(v)) if v.instance != state.stamp.instance => {
                return Err(E::from(RegistryError::Recreated))
            }
            Some(ReplaceGuard::Version(v)) if v.generation != state.stamp.generation => {
                return Err(E::from(RegistryError::Stale {
                    expected: v.generation,
                    current: state.stamp.generation,
                }))
            }
            Some(ReplaceGuard::Empty) if state.written => {
                return Err(E::from(RegistryError::AlreadyWritten))
            }
            _ => {}
        }
        let mut next = state.layout.clone();
        let out = f(&mut next)?;
        next.validate()?;
        let stamp = Stamp {
            instance: match state.stamp.instance {
                id if id.is_nil() => Uuid::new_v4(),
                id => id,
            },
            generation: state.stamp.generation + 1,
        };
        let bytes = FileStorage::encode(stamp, &redact_layout(&self.redact, &next))
            .map_err(RegistryError::from)?;
        if bytes.len() > self.max_bytes {
            return Err(E::from(RegistryError::TooBig {
                max: self.max_bytes,
            }));
        }
        self.storage
            .write(&lock, &bytes)
            .map_err(RegistryError::from)?;
        *state = State {
            stamp,
            written: true,
            layout: next,
        };
        Ok((stamp, out))
    }

    pub fn change(&self, change: Change) -> Result<(Stamp, Outcome), RegistryError> {
        self.update_at(None, |l| l.apply(change))
    }

    /// Troca o layout inteiro. Sempre com `guard`: em cima de um snapshot
    /// conhecido, ou a migração no registro vazio.
    pub fn replace(&self, layout: Layout, guard: ReplaceGuard) -> Result<Stamp, RegistryError> {
        let depth = layout.max_pane_depth();
        if depth > MAX_PANE_DEPTH {
            return Err(RegistryError::TreeTooDeep(depth));
        }
        self.update_at(Some(guard), |l| -> Result<(), RegistryError> {
            let mut next = layout;
            next.repair_refs();
            next.carry_history_from(l);
            *l = next;
            Ok(())
        })
        .map(|(stamp, ())| stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Tag;
    use crate::StorageError;

    fn plain() -> Redact {
        Box::new(|s: &str| s.to_string())
    }

    fn create(label: &str, pty: Uuid) -> Change {
        Change::CreateSession {
            label: label.into(),
            repo_root: None,
            pty,
            lock_label: false,
            color: None,
            group: None,
        }
    }

    /// Dois processos na mesma pasta (o daemon antigo e o novo): cada um vê
    /// o que o outro gravou, e uma troca em cima de um snapshot que o outro
    /// já mudou é recusada.
    #[test]
    fn two_writers_on_the_same_dir_see_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        let a = SharedRegistry::open(&dir, plain(), 1 << 20).unwrap();
        let b = SharedRegistry::open(&dir, plain(), 1 << 20).unwrap();
        let (sa, _) = a.change(create("a", Uuid::new_v4())).unwrap();
        let (got, layout) = b.snapshot_redacted().unwrap();
        assert_eq!(got, sa);
        assert_eq!(layout.sessions[0].label, "a");
        let (sb, _) = b.change(create("b", Uuid::new_v4())).unwrap();
        assert_eq!(sb.instance, sa.instance);
        assert_eq!(sb.generation, 2);
        let (got, layout) = a.snapshot_redacted().unwrap();
        assert_eq!(got, sb);
        assert_eq!(layout.sessions.len(), 2);
        assert!(matches!(
            a.replace(Layout::default(), ReplaceGuard::Version(sa)),
            Err(RegistryError::Stale {
                expected: 1,
                current: 2
            })
        ));
        assert_eq!(a.snapshot_redacted().unwrap().1.sessions.len(), 2);
    }

    /// A migração só entra no registro nunca gravado.
    #[test]
    fn migration_only_on_an_empty_registry() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = SharedRegistry::open(tmp.path().join("reg"), plain(), 1 << 20).unwrap();
        let mut next = Layout::default();
        next.create_session("velho", None, Uuid::new_v4(), Tag::default())
            .unwrap();
        let stamp = reg.replace(next.clone(), ReplaceGuard::Empty).unwrap();
        assert_eq!(stamp.generation, 1);
        assert!(matches!(
            reg.replace(next, ReplaceGuard::Empty),
            Err(RegistryError::AlreadyWritten)
        ));
        assert_eq!(reg.snapshot_redacted().unwrap().0, stamp);
    }

    /// Mudança que passaria do teto (medido no snapshot redigido) não entra:
    /// nem na memória, nem no disco, nem na geração.
    #[test]
    fn a_change_above_the_cap_leaves_everything_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        // A redação alonga: `x@` vira `[REDACTED]@`.
        let grow: Redact = Box::new(|s: &str| s.replace(":x@", ":[REDACTED]@"));
        let reg = SharedRegistry::open(tmp.path().join("reg"), grow, 4096).unwrap();
        let label = "a://:x@".repeat(73);
        assert!(label.len() <= crate::layout::MAX_LABEL_BYTES);
        let mut last = None;
        let err = loop {
            match reg.change(create(&label, Uuid::new_v4())) {
                Ok((stamp, _)) => last = Some(stamp),
                Err(e) => break e,
            }
        };
        assert!(matches!(err, RegistryError::TooBig { max: 4096 }), "{err}");
        let (stamp, layout) = reg.snapshot_redacted().unwrap();
        assert_eq!(Some(stamp), last);
        assert!(serde_json::to_vec(&layout).unwrap().len() <= 4096);
        let on_disk = std::fs::read(tmp.path().join("reg").join("registry.json")).unwrap();
        assert!(on_disk.len() <= 4096);
    }

    /// A troca inteira guarda o histórico das sessões que continuam (só das
    /// abas que continuam).
    #[test]
    fn replace_keeps_the_history_of_the_sessions_that_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = SharedRegistry::open(tmp.path().join("reg"), plain(), 1 << 20).unwrap();
        reg.change(create("dev", Uuid::new_v4())).unwrap();
        let (_, Outcome::Tab { id: t1 }) = reg
            .change(Change::CreateTab {
                pty: Uuid::new_v4(),
                session: None,
            })
            .unwrap()
        else {
            panic!("aba");
        };
        let (stamp, _) = reg
            .change(Change::CreateTab {
                pty: Uuid::new_v4(),
                session: None,
            })
            .unwrap();
        let (_, mut layout) = reg.snapshot_redacted().unwrap();
        layout.sessions[0].side_view = Some("git:abc".into());
        let stamp = reg.replace(layout, ReplaceGuard::Version(stamp)).unwrap();
        let (_, back) = reg.change(Change::BackTab).unwrap();
        assert_eq!(back, Outcome::Tab { id: t1 });
        assert!(stamp.generation > 0);
    }

    /// Arquivo acima do teto: erro claro a cada pedido, o arquivo fica, e
    /// tirá-lo do lugar recomeça o registro vazio.
    #[test]
    fn a_file_above_the_cap_is_refused_until_moved_away() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reg");
        let reg = SharedRegistry::open(&dir, plain(), 256).unwrap();
        let file = dir.join("registry.json");
        let big = format!(
            r#"{{"version":1,"sessions":[],"pad":"{}"}}"#,
            "x".repeat(300)
        );
        std::fs::write(&file, &big).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                reg.snapshot_redacted(),
                Err(RegistryError::Storage(StorageError::TooBig { max: 256 }))
            ));
            assert!(reg.change(create("dev", Uuid::new_v4())).is_err());
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), big);
        std::fs::rename(&file, dir.join("registry.json.bak")).unwrap();
        let (stamp, layout) = reg.snapshot_redacted().unwrap();
        assert_eq!(stamp.generation, 0);
        assert!(layout.sessions.is_empty());
    }
}
