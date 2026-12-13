//! O registro de sessões dentro do daemon (S2, protocolo v9): a árvore
//! sessão → aba → pane do `tyba-registry`, guardada num arquivo próprio
//! (`FileStorage`, JSON atômico, 0600) numa pasta privada conferida (0700,
//! do usuário, sem symlink) e com trava de escritor único.
//!
//! - **Só metadado** vai ao disco: o `Layout` (ids, rótulos, pastas,
//!   splits). Scrollback e tela continuam só na memória do host.
//! - **Abre tarde:** o arquivo só é aberto (e travado) no primeiro pedido de
//!   registro. Um daemon de versão anterior que segue vivo só por sessões
//!   antigas nunca recebe pedido de registro (o app novo só lhe manda
//!   `hello`/`list`/`kill`) e por isso nunca segura a trava do novo.
//! - **Leitura que falha não apaga nada:** arquivo ilegível, de versão
//!   desconhecida ou fundo demais dá erro a cada pedido, e o arquivo fica
//!   como está para quem souber lê-lo.
//! - **Redação na saída:** o snapshot sai com rótulos e títulos redigidos,
//!   como no disco; o resultado das mutações só tem ids; os erros saem sem
//!   caminho e sem trecho do arquivo (`public_message`).

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use tyba_registry::{Change, FileStorage, Layout, Outcome, Registry, RegistryError};
use uuid::Uuid;

use crate::protocol::{RegistryVersion, MAX_BODY_BYTES};

/// A redação de segredos que o daemon aplica ao gravar e ao responder. No
/// `tyba _daemon` é a do app (`session::redact`); a S4 a leva para um crate
/// comum.
pub type SharedRedact = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Onde e como o daemon guarda o registro.
pub struct RegistrySetup {
    /// A pasta do registro: absoluta; criada 0700 se falta (as de cima com o
    /// padrão do sistema, como a pasta de dados do app).
    pub dir: PathBuf,
    pub redact: SharedRedact,
}

/// Teto do layout serializado. Metade do corpo de um quadro: o snapshot
/// redigido (a marca pode ser mais longa que o segredo curto) ainda cabe.
pub const MAX_REGISTRY_BYTES: usize = MAX_BODY_BYTES as usize / 2;

struct Open {
    registry: Registry,
    instance: Uuid,
}

pub struct RegistryHost {
    setup: Option<RegistrySetup>,
    open: Mutex<Option<Arc<Open>>>,
}

/// Erro de uma mutação: o do registro, ou o layout que passaria do teto.
enum Refused {
    Registry(RegistryError),
    TooBig,
}

impl From<RegistryError> for Refused {
    fn from(e: RegistryError) -> Self {
        Refused::Registry(e)
    }
}

impl Refused {
    fn message(&self) -> String {
        match self {
            Refused::Registry(e) => e.public_message(),
            Refused::TooBig => {
                format!("o registro passaria de {MAX_REGISTRY_BYTES} bytes; nada mudou")
            }
        }
    }
}

fn fits(layout: &Layout) -> Result<(), Refused> {
    match serde_json::to_vec(layout) {
        Ok(bytes) if bytes.len() <= MAX_REGISTRY_BYTES => Ok(()),
        _ => Err(Refused::TooBig),
    }
}

impl RegistryHost {
    pub fn new(setup: Option<RegistrySetup>) -> Self {
        Self {
            setup,
            open: Mutex::new(None),
        }
    }

    /// O registro aberto, abrindo na primeira vez. Sem `setup` (o
    /// `tyba-ptyd` remoto, por ora), recusa.
    fn registry(&self) -> Result<Arc<Open>, String> {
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
        let storage = FileStorage::open(&setup.dir).map_err(|e| e.public_message())?;
        let redact = Arc::clone(&setup.redact);
        let registry = Registry::open(Box::new(storage), Box::new(move |s| redact(s)))
            .map_err(|e| e.public_message())?;
        let opened = Arc::new(Open {
            registry,
            instance: Uuid::new_v4(),
        });
        *open = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// O snapshot redigido, em JSON (o corpo do `Registry`).
    pub fn get(&self) -> Result<(RegistryVersion, Vec<u8>), String> {
        let open = self.registry()?;
        let (generation, layout) = open.registry.snapshot_redacted();
        let body = serde_json::to_vec(&layout).map_err(|_| "registro: falha ao serializar")?;
        if body.len() > MAX_BODY_BYTES as usize {
            return Err(format!(
                "o registro passa de {MAX_BODY_BYTES} bytes e não cabe na resposta"
            ));
        }
        Ok((
            RegistryVersion {
                instance: open.instance,
                generation,
            },
            body,
        ))
    }

    pub fn change(&self, change: Change) -> Result<(RegistryVersion, Outcome), String> {
        let open = self.registry()?;
        let (generation, outcome) = open
            .registry
            .update_at(None, |l| -> Result<Outcome, Refused> {
                let out = l.apply(change)?;
                fits(l)?;
                Ok(out)
            })
            .map_err(|e| e.message())?;
        Ok((
            RegistryVersion {
                instance: open.instance,
                generation,
            },
            outcome,
        ))
    }

    /// Troca o layout inteiro pelo do corpo (JSON).
    pub fn replace(
        &self,
        body: &[u8],
        expect: Option<RegistryVersion>,
    ) -> Result<RegistryVersion, String> {
        let open = self.registry()?;
        if body.len() > MAX_REGISTRY_BYTES {
            return Err(Refused::TooBig.message());
        }
        // O erro do `serde_json` cita o trecho que não leu: sai só a posição.
        let layout: Layout = serde_json::from_slice(body).map_err(|e| {
            format!(
                "layout ilegível (linha {}, coluna {})",
                e.line(),
                e.column()
            )
        })?;
        let expect = match expect {
            Some(v) if v.instance != open.instance => {
                return Err("o registro foi reaberto desde aquele snapshot; nada mudou".into())
            }
            Some(v) => Some(v.generation),
            None => None,
        };
        let generation = open
            .registry
            .replace(layout, expect)
            .map_err(|e| e.public_message())?;
        Ok(RegistryVersion {
            instance: open.instance,
            generation,
        })
    }
}
