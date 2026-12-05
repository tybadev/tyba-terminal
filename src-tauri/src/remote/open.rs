//! R2 bloco 4: qual sessão do daemon de um host pode abrir aqui. A lista
//! vem do servidor (dado não confiável): o id pedido tem que estar nela,
//! vivo, fora do Orbit de lá, e não pode ser o id de uma sessão deste app.

use tyba_ptyd::protocol::{PtyInfo, Sweep};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// O daemon de lá não tem esse id (saiu e foi recolhido, ou o daemon é
    /// outro).
    Gone,
    /// O processo já saiu.
    Exited,
    /// É de um run do Orbit do TYBA de lá: só aquele app o conduz
    /// (decisão 4).
    Orbit,
    /// Já há uma sessão com esse id neste app (aberta antes, ou um id que o
    /// servidor repetiu de uma sessão daqui): abrir de novo misturaria as
    /// duas.
    Here,
}

impl Refused {
    pub fn code(self) -> &'static str {
        match self {
            Refused::Gone => "remote.session_gone",
            Refused::Exited => "remote.session_exited",
            Refused::Orbit => "remote.session_orbit",
            Refused::Here => "remote.session_here",
        }
    }
}

/// A entrada de `id` em `list`, se ela pode abrir aqui. `here`: o id já é
/// de uma sessão deste app.
pub fn pick(list: Vec<PtyInfo>, id: Uuid, here: bool) -> Result<PtyInfo, Refused> {
    if here {
        return Err(Refused::Here);
    }
    let info = list
        .into_iter()
        .find(|p| p.id == id)
        .ok_or(Refused::Gone)?;
    if info.exited.is_some() {
        return Err(Refused::Exited);
    }
    if info.sweep != Sweep::Never {
        return Err(Refused::Orbit);
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: Uuid) -> PtyInfo {
        PtyInfo {
            id,
            pid: None,
            cols: 80,
            rows: 24,
            exited: None,
            meta: None,
            sweep: Sweep::Never,
            attached: true,
            label: Some("api".into()),
        }
    }

    #[test]
    fn so_abre_a_sessao_viva_da_grade_de_la() {
        let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(pick(vec![info(other), info(id)], id, false), Ok(info(id)));
        assert_eq!(pick(vec![info(other)], id, false), Err(Refused::Gone));
        assert_eq!(pick(vec![info(id)], id, true), Err(Refused::Here));
        let exited = PtyInfo {
            exited: Some(Some(0)),
            ..info(id)
        };
        assert_eq!(pick(vec![exited], id, false), Err(Refused::Exited));
        let orbit = PtyInfo {
            sweep: Sweep::OnKill,
            ..info(id)
        };
        assert_eq!(pick(vec![orbit], id, false), Err(Refused::Orbit));
    }
}
