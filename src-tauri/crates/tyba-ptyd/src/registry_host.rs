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

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use tyba_registry::{Change, Layout, Outcome, ReplaceGuard, SharedRegistry, Stamp};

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

/// Teto do snapshot redigido serializado (e do arquivo). Metade do corpo de
/// um quadro: o `Get` serializa o mesmo snapshot e cabe com folga.
pub const MAX_REGISTRY_BYTES: usize = MAX_BODY_BYTES as usize / 2;

pub struct RegistryHost {
    setup: Option<RegistrySetup>,
    open: Mutex<Option<Arc<SharedRegistry>>>,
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
        let registry =
            SharedRegistry::open(&setup.dir, Box::new(move |s| redact(s)), MAX_REGISTRY_BYTES)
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

    pub fn change(&self, change: Change) -> Result<(RegistryVersion, Outcome), String> {
        let registry = self.registry()?;
        let (stamp, outcome) = registry.change(change).map_err(|e| e.public_message())?;
        Ok((version(stamp), outcome))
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
        Ok(version(stamp))
    }
}
