//! O registro de sessões dentro do daemon (S2, protocolo v9): a árvore
//! sessão → aba → pane do `tyba-registry`, guardada num arquivo próprio
//! (`SharedRegistry`, JSON atômico, 0600) numa pasta privada conferida (0700,
//! do usuário, sem symlink).
//!
//! - **Só metadado** vai ao disco: o `Layout` (ids, rótulos, pastas,
//!   splits). Scrollback e tela continuam só na memória do host.
//! - **Trava por pedido:** cada pedido toma a trava do arquivo, relê se outro
//!   processo mudou, aplica, grava e solta. Numa atualização com PTYs vivos o
//!   daemon antigo segue de pé no mesmo perfil, e o novo atende o registro
//!   do mesmo jeito; o antigo, se ainda for atendido, vê o estado do novo
//!   (ou recusa a troca como `Stale`). A `instance` é a do arquivo, não a de
//!   cada abertura.
//! - **Leitura que falha não apaga nada:** arquivo ilegível, de versão
//!   desconhecida, fundo demais ou acima do teto dá erro a cada pedido, e o
//!   arquivo fica como está para quem souber lê-lo (acima do teto, a
//!   mensagem diz como recomeçar).
//! - **Teto:** cada texto tem teto próprio (no crate) e o snapshot redigido
//!   serializado é medido depois de cada `Change`/`Replace`, antes de aceitar,
//!   contra [`MAX_REGISTRY_BYTES`] — metade do corpo de um quadro, então o
//!   `Get` sempre cabe.
//! - **Redação na saída:** o snapshot sai com rótulos e títulos redigidos,
//!   como no disco; o resultado das mutações só tem ids; os erros saem sem
//!   caminho e sem trecho do arquivo (`public_message`).
//! - **Avisos (S2b-2):** a conexão que pediu `RegistryWatch` recebe
//!   `RegistryUpdated` (só a versão) a cada mudança aceita por ESTE daemon.
//!   Outro daemon no mesmo perfil (o de outra versão do app, numa
//!   atualização) grava o mesmo arquivo sem avisar aqui: quem precisa
//!   relê com `Get`. Fila cheia derruba a conexão do aviso (quem a abriu
//!   reabre e relê), nunca espera: o aviso não segura a mudança de ninguém.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::TrySendError;
use std::sync::Arc;

use parking_lot::Mutex;
use tyba_registry::{Change, Layout, Outcome, ReplaceGuard, SharedRegistry, Stamp};

use crate::host::Outbox;
use crate::protocol::{Frame, RegistryVersion, Reply, MAX_BODY_BYTES};

/// A redação de segredos que o daemon aplica ao gravar e ao responder, além
/// dos padrões do `tyba-redact`. No `tyba _daemon` é a do app
/// (`session::redact`, com os literais e as impressões); os padrões entram
/// sempre por cima, como piso ([`RegistryHost`]), então um daemon sem a do
/// app nunca grava nem responde sem redação.
pub type SharedRedact = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Onde e como o daemon guarda o registro.
pub struct RegistrySetup {
    /// A pasta do registro: absoluta; criada 0700 se falta (as de cima com o
    /// padrão do sistema, como a pasta de dados do app).
    pub dir: PathBuf,
    pub redact: SharedRedact,
}

/// Teto do snapshot redigido serializado (e do arquivo). Metade do corpo de
/// um quadro: o `Get` serializa o mesmo snapshot e cabe com folga.
pub const MAX_REGISTRY_BYTES: usize = MAX_BODY_BYTES as usize / 2;

pub struct RegistryHost {
    setup: Option<RegistrySetup>,
    open: Mutex<Option<Arc<SharedRegistry>>>,
    /// As conexões inscritas nos avisos, pelo número da conexão.
    watchers: Mutex<HashMap<u64, Outbox>>,
}

fn version(stamp: Stamp) -> RegistryVersion {
    RegistryVersion {
        instance: stamp.instance,
        generation: stamp.generation,
    }
}

impl RegistryHost {
    pub fn new(setup: Option<RegistrySetup>) -> Self {
        Self {
            setup,
            open: Mutex::new(None),
            watchers: Mutex::new(HashMap::new()),
        }
    }

    /// O registro, aberto (a pasta conferida) no primeiro pedido. Abrir não
    /// trava nada: a trava é de cada pedido. Sem `setup` (o `tyba-ptyd`
    /// remoto, por ora), recusa.
    fn registry(&self) -> Result<Arc<SharedRegistry>, String> {
        let setup = self
            .setup
            .as_ref()
            .ok_or("este daemon não guarda o registro de sessões")?;
        let mut open = self.open.lock();
        if let Some(open) = open.as_ref() {
            return Ok(Arc::clone(open));
        }
        if !setup.dir.is_absolute() {
            return Err("a pasta do registro precisa de caminho absoluto".into());
        }
        if let Some(parent) = setup.dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("registro: falha de E/S ({:?})", e.kind()))?;
        }
        let redact = Arc::clone(&setup.redact);
        // A injetada primeiro (os literais casam com o texto cru), os padrões
        // depois, sempre: o piso não depende de quem montou o daemon.
        let floor = move |s: &str| tyba_redact::redact(&redact(s)).into_owned();
        let registry = SharedRegistry::open(&setup.dir, Box::new(floor), MAX_REGISTRY_BYTES)
            .map_err(|e| e.public_message())?;
        let opened = Arc::new(registry);
        *open = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// O snapshot redigido, em JSON (o corpo do `Registry`).
    pub fn get(&self) -> Result<(RegistryVersion, Vec<u8>), String> {
        let registry = self.registry()?;
        let (stamp, layout) = registry
            .snapshot_redacted()
            .map_err(|e| e.public_message())?;
        let body = serde_json::to_vec(&layout).map_err(|_| "registro: falha ao serializar")?;
        if body.len() > MAX_BODY_BYTES as usize {
            return Err(format!(
                "o registro passa de {MAX_BODY_BYTES} bytes e não cabe na resposta"
            ));
        }
        Ok((version(stamp), body))
    }

    /// Uma mutação. Com `expect` (S2b-2b), só se o registro ainda é aquele:
    /// o app manda a mudança em cima da versão que conhece e, se outro
    /// cliente gravou no meio, recebe o `Stale` (e nada muda) para refazê-la
    /// em cima da nova.
    pub fn change(
        &self,
        change: Change,
        expect: Option<RegistryVersion>,
    ) -> Result<(RegistryVersion, Outcome), String> {
        let registry = self.registry()?;
        let guard = expect.map(|v| {
            ReplaceGuard::Version(Stamp {
                instance: v.instance,
                generation: v.generation,
            })
        });
        let (stamp, outcome) = registry
            .update_at(guard, |l| l.apply(change))
            .map_err(|e: tyba_registry::RegistryError| e.public_message())?;
        self.notify(version(stamp));
        Ok((version(stamp), outcome))
    }

    /// Inscreve a conexão `conn` nos avisos. Sem registro (o remoto),
    /// recusa. O `Ok` (`seq`) sai sem esperar (`try_send`): ele é mandado
    /// com a trava dos avisos na mão, e uma fila cheia não pode segurar a
    /// mudança de ninguém.
    pub fn watch(&self, conn: u64, seq: u64, outbox: &Outbox) -> Result<(), String> {
        self.registry()?;
        self.subscribe(conn, outbox, || {
            outbox
                .try_send(Frame::new(Reply::Ok { seq }))
                .map_err(|_| "a conexão fechou ou não dá conta da fila".to_string())
        })
    }

    /// A inscrição e a resposta (`reply`) sob a mesma trava do
    /// [`Self::notify`] (gate da S2b-2a): nenhum aviso sai antes do `Ok`, e
    /// nenhuma mudança cai entre os dois — a que foi aceita antes já está
    /// no `Get` que quem se inscreveu faz depois do `Ok`; a de depois chega
    /// como aviso.
    fn subscribe(
        &self,
        conn: u64,
        outbox: &Outbox,
        reply: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut watchers = self.watchers.lock();
        reply()?;
        watchers.insert(conn, outbox.clone());
        Ok(())
    }

    /// A conexão acabou: sai dos avisos.
    pub fn unwatch(&self, conn: u64) {
        self.watchers.lock().remove(&conn);
    }

    /// Avisa cada inscrito, sem esperar. Fila cheia: a conexão cai (quem a
    /// abriu reabre e relê); fechada: sai da lista.
    fn notify(&self, version: RegistryVersion) {
        self.watchers.lock().retain(|_, outbox| {
            match outbox.try_send(Frame::new(Reply::RegistryUpdated { version })) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    outbox.cut();
                    false
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// Troca o layout inteiro pelo do corpo (JSON). Sempre guardada: com
    /// `expect` (o snapshot em cima do qual o layout foi feito) ou, só no
    /// registro nunca gravado, com `migrate` (a migração do SQLite do app).
    pub fn replace(
        &self,
        body: &[u8],
        expect: Option<RegistryVersion>,
        migrate: bool,
    ) -> Result<RegistryVersion, String> {
        let guard =
            match (expect, migrate) {
                (Some(v), false) => ReplaceGuard::Version(Stamp {
                    instance: v.instance,
                    generation: v.generation,
                }),
                (None, true) => ReplaceGuard::Empty,
                (Some(_), true) => return Err("troca com `expect` e `migrate`: escolha um".into()),
                (None, false) => return Err(
                    "troca sem `expect`: mande o snapshot de base (ou `migrate` no registro vazio)"
                        .into(),
                ),
            };
        let registry = self.registry()?;
        // O corpo mede o que chega; o teto que vale é o do snapshot redigido,
        // conferido pelo registro antes de aceitar.
        if body.len() > MAX_REGISTRY_BYTES {
            return Err(format!(
                "o registro passaria de {MAX_REGISTRY_BYTES} bytes; nada mudou"
            ));
        }
        // O erro do `serde_json` cita o trecho que não leu: sai só a posição.
        let layout: Layout = serde_json::from_slice(body).map_err(|e| {
            format!(
                "layout ilegível (linha {}, coluna {})",
                e.line(),
                e.column()
            )
        })?;
        let stamp = registry
            .replace(layout, guard)
            .map_err(|e| e.public_message())?;
        self.notify(version(stamp));
        Ok(version(stamp))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    use uuid::Uuid;

    use super::*;

    /// Gate da S2b-2a: uma mudança aceita enquanto o `Ok` da inscrição sai
    /// chega como aviso, e depois do `Ok` — antes, o `Ok` saía e só então a
    /// conexão entrava na lista, e o aviso do meio se perdia.
    #[test]
    fn a_change_while_subscribing_is_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(RegistryHost::new(Some(RegistrySetup {
            dir: dir.path().join("registry"),
            redact: Arc::new(|s: &str| s.to_string()),
        })));
        let (tx, rx) = sync_channel(16);
        let outbox = Outbox::new(tx, Arc::new(AtomicUsize::new(0)), 1 << 20, Arc::new(|| {}));

        let mut writer = None;
        host.subscribe(7, &outbox, || {
            outbox.try_send(Frame::new(Reply::Ok { seq: 1 })).unwrap();
            let host = Arc::clone(&host);
            writer = Some(std::thread::spawn(move || {
                host.change(
                    tyba_registry::Change::CreateSession {
                        label: "dev".into(),
                        repo_root: None,
                        pty: Uuid::new_v4(),
                        lock_label: false,
                        color: None,
                        group: None,
                    },
                    None,
                )
                .unwrap()
                .0
            }));
            // Tempo de sobra para a mudança ser aceita e avisada.
            std::thread::sleep(Duration::from_millis(300));
            Ok(())
        })
        .unwrap();
        let accepted = writer.unwrap().join().unwrap();

        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap().header;
        assert_eq!(next(), Reply::Ok { seq: 1 });
        assert_eq!(next(), Reply::RegistryUpdated { version: accepted });
    }

    /// Gate da S4: com a redação injetada sem fazer nada (um `tyba-ptyd`
    /// sozinho), o segredo de padrão no rótulo não chega ao disco nem ao
    /// snapshot. Valor sintético, montado em runtime.
    #[test]
    fn pattern_secrets_are_redacted_even_with_an_identity_redact() {
        let dir = tempfile::tempdir().unwrap();
        let reg_dir = dir.path().join("registry");
        let host = RegistryHost::new(Some(RegistrySetup {
            dir: reg_dir.clone(),
            redact: Arc::new(|s: &str| s.to_string()),
        }));
        let secret = format!("AKIA{}", "FAKE".repeat(4));
        host.change(
            tyba_registry::Change::CreateSession {
                label: format!("deploy {secret}"),
                repo_root: None,
                pty: Uuid::new_v4(),
                lock_label: false,
                color: None,
                group: None,
            },
            None,
        )
        .unwrap();

        let disk =
            std::fs::read_to_string(reg_dir.join(tyba_registry::storage::FILE_NAME)).unwrap();
        assert!(!disk.contains(&secret), "{disk}");
        assert!(disk.contains("deploy [REDACTED]"), "{disk}");

        let (_, body) = host.get().unwrap();
        let layout: Layout = serde_json::from_slice(&body).unwrap();
        assert_eq!(layout.sessions[0].label, "deploy [REDACTED]");
    }
}
