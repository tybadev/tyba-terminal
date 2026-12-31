//! Registro de sessões do TYBA: a árvore **sessão → aba → pane**, com id
//! curto e rótulo, e a persistência própria dela (só metadado, 0600).
//!
//! Decisão de 2026-12-12 ("as sessões passam a viver no daemon"): o registro
//! é uma biblioteca usada pelo daemon no macOS e no Linux e dentro do app no
//! Windows, sempre pela mesma API. Por isso aqui não entra Tauri, UI nem
//! dependência C — o crate compila para o `tyba-ptyd` musl estático.
//!
//! - [`Layout`]: o modelo e as operações puras (criar, fechar, renomear,
//!   mover, split, swap, resize, ativo).
//! - [`Registry`]: o layout vivo atrás de um lock com geração, gravado a
//!   cada mudança com rótulos e títulos redigidos.
//! - [`SharedRegistry`]: o registro no arquivo próprio, para mais de um
//!   processo (o daemon e o da versão seguinte, numa atualização): a trava
//!   só dura um pedido e cada pedido relê o arquivo se ele mudou.
//! - [`Storage`]: onde ele vive; [`FileStorage`] é o arquivo próprio.

mod history;
pub mod layout;
pub mod ops;
pub mod registry;
pub mod shared;
pub mod short_id;
pub mod storage;
pub mod tree;

use uuid::Uuid;

pub use layout::{Hole, Layout, Session, SessionKind, Side, Spot, Tab, Tag};
pub use ops::{Change, Outcome};
pub use registry::{Redact, Registry};
pub use shared::{ReplaceGuard, SharedRegistry};
pub use short_id::short_ids;
pub use storage::{FileStorage, MemoryStorage, Stamp, Storage, StorageError};
pub use tree::{PaneNode, SplitKind};

/// A sessão da lateral (no código do app, *workspace*).
pub type SessionId = Uuid;
pub type TabId = Uuid;
pub type PaneId = Uuid;
/// O processo no PTY que um pane mostra (no código do app, *sessão*).
pub type PtyId = Uuid;

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("sessão não encontrada: {0}")]
    SessionNotFound(SessionId),
    #[error("nenhuma sessão ativa")]
    NoActiveSession,
    #[error("aba não encontrada: {0}")]
    TabNotFound(TabId),
    #[error("pane não encontrado: {0}")]
    PaneNotFound(PaneId),
    #[error("pane não é um split: {0}")]
    NotASplit(PaneId),
    #[error("o pane não pode trocar com ele mesmo: {0}")]
    SamePane(PaneId),
    #[error("processo já aberto em um pane: {0}")]
    PtyAlreadyBound(PtyId),
    #[error("processo sem pane: {0}")]
    PtyNotVisible(PtyId),
    #[error("a árvore de panes já tem {max} níveis: {0}", max = tree::MAX_PANE_DEPTH)]
    TooDeep(PaneId),
    #[error("é o último pane da sessão; mover fecharia a sessão: {0}")]
    LastPaneOfSession(PaneId),
    #[error("proporção inválida: {0}")]
    InvalidRatio(f64),
    #[error("a sessão é de outro grupo: {0}")]
    OtherGroup(SessionId),
    #[error("o registro mudou (geração {current}, esperada {expected})")]
    Stale { expected: u64, current: u64 },
    #[error("árvore de panes com {0} níveis, o teto é {max}", max = tree::MAX_PANE_DEPTH)]
    TreeTooDeep(usize),
    #[error("o campo {field} passa de {max} bytes")]
    FieldTooLong { field: &'static str, max: usize },
    #[error("id repetido no layout: {0}")]
    DuplicateId(Uuid),
    #[error("o registro passaria de {max} bytes; nada mudou")]
    TooBig { max: usize },
    #[error("o registro foi recriado desde aquele snapshot; nada mudou")]
    Recreated,
    #[error("a migração só vale com o registro vazio; este já foi escrito")]
    AlreadyWritten,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl RegistryError {
    /// A mensagem que pode sair do processo (para a CLI, o app pelo socket,
    /// o remoto): sem caminho (que traz a home) e sem trecho do arquivo (o
    /// erro do `serde_json` cita o valor que não leu). As demais só têm ids
    /// e números.
    pub fn public_message(&self) -> String {
        match self {
            RegistryError::Storage(e) => e.public_message(),
            other => other.to_string(),
        }
    }

    /// A mensagem pública (`public_message`) é de um conflito de versão —
    /// outro cliente gravou no meio (`Stale`), o registro recomeçou
    /// (`Recreated`) ou a migração chegou tarde (`AlreadyWritten`) — e não de
    /// uma recusa do conteúdo? Quem recebe a recusa pelo socket só tem o
    /// texto: relê e reaplica no conflito; na recusa de conteúdo, não adianta
    /// (S2b-2b).
    pub fn is_conflict(message: &str) -> bool {
        const CONFLICTS: [&str; 3] = [
            "o registro mudou (geração",
            "o registro foi recriado",
            "a migração só vale com o registro vazio",
        ];
        CONFLICTS.iter().any(|c| message.starts_with(c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O texto de cada conflito é reconhecido; o de recusa de conteúdo não.
    #[test]
    fn conflicts_are_told_apart_from_refusals() {
        for conflict in [
            RegistryError::Stale {
                expected: 1,
                current: 2,
            },
            RegistryError::Recreated,
            RegistryError::AlreadyWritten,
        ] {
            assert!(RegistryError::is_conflict(&conflict.public_message()));
        }
        for refusal in [
            RegistryError::TooBig { max: 1 },
            RegistryError::FieldTooLong {
                field: "label",
                max: 1,
            },
            RegistryError::TabNotFound(Uuid::nil()),
        ] {
            assert!(!RegistryError::is_conflict(&refusal.public_message()));
        }
    }
}
