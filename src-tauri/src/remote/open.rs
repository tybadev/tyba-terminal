//! R2 bloco 4: qual sessão do daemon de um host pode abrir aqui. A lista
//! vem do servidor (dado não confiável): o id pedido tem que estar nela,
//! vivo, fora do Orbit de lá, e não pode ser o id de uma sessão deste app.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use tyba_ptyd::protocol::{PtyInfo, Sweep};
use uuid::Uuid;

/// Maior largura/altura aceita de um PTY de lá (gate do 4b): o tamanho vem
/// do servidor e a grade do `vt100` é alocada inteira na hora. Nenhuma
/// janela de verdade chega perto; o resize da aba corrige logo depois.
pub const MAX_DIM: u16 = 1000;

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

/// O que este app sabe da sessão que já tem o id pedido.
#[derive(Debug, Clone, Copy)]
pub struct Known<'a> {
    pub kind: &'a crate::session::SessionKind,
    /// `Exited` ou `Failed`.
    pub finished: bool,
    /// Ainda está num pane do layout.
    pub has_pane: bool,
}

/// O id já é de uma sessão deste app (o `here` do [`pick`])? A única que o
/// "Abrir" pode religar no mesmo id é a desanexada (decisão do dono,
/// 2026-12-05): sessão de host do MESMO host, encerrada e sem pane — a do
/// Desanexar, ou a que o boot trouxe assim. Shell, agente ou SSH
/// encerrados, sessão de outro host e a de host encerrada que ainda tem
/// aba (essa volta pelo "Reconectar") contam como daqui.
pub fn taken(
    host_id: &str,
    opening_taken: bool,
    pty_alive: bool,
    known: Option<Known<'_>>,
) -> bool {
    if opening_taken || pty_alive {
        return true;
    }
    let Some(known) = known else {
        return false;
    };
    let reopenable = matches!(
        known.kind,
        crate::session::SessionKind::Remote { host_id: h } if h == host_id
    ) && known.finished
        && !known.has_pane;
    !reopenable
}

/// A entrada de `id` em `list`, se ela pode abrir aqui. `here`: o id já é
/// de uma sessão deste app.
pub fn pick(list: Vec<PtyInfo>, id: Uuid, here: bool) -> Result<PtyInfo, Refused> {
    if here {
        return Err(Refused::Here);
    }
    let info = list.into_iter().find(|p| p.id == id).ok_or(Refused::Gone)?;
    if info.exited.is_some() {
        return Err(Refused::Exited);
    }
    if info.sweep != Sweep::Never {
        return Err(Refused::Orbit);
    }
    let mut info = info;
    info.cols = info.cols.clamp(1, MAX_DIM);
    info.rows = info.rows.clamp(1, MAX_DIM);
    Ok(info)
}

static OPENING: LazyLock<Mutex<HashSet<Uuid>>> = LazyLock::new(Default::default);

/// O id reservado enquanto a abertura vai ao servidor (gate do 4b): dois
/// "Abrir" do mesmo id ao mesmo tempo dariam duas leitoras no mesmo PTY,
/// com a saída e os blocos em dobro. Solta no `Drop`.
#[derive(Debug)]
pub struct Opening(Uuid);

impl Opening {
    /// `None`: outra abertura deste id está em curso.
    pub fn reserve(id: Uuid) -> Option<Self> {
        let mut opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        opening.insert(id).then(|| Opening(id))
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        OPENING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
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

    /// Gate do R2: o "Abrir" só religa a desanexada do mesmo host, sem
    /// pane; qualquer outro id já conhecido aqui é recusado.
    #[test]
    fn so_a_desanexada_do_mesmo_host_sem_pane_reabre() {
        use crate::session::SessionKind;
        let id = Uuid::new_v4();
        let list = || vec![info(id)];
        let remote = |h: &str| SessionKind::Remote { host_id: h.into() };
        let ssh = SessionKind::Ssh {
            host_id: "a".into(),
        };
        let (a, b) = (remote("a"), remote("b"));
        let known = |kind, finished, has_pane| {
            Some(Known {
                kind,
                finished,
                has_pane,
            })
        };
        let open = |k: Option<Known<'_>>| pick(list(), id, taken("a", false, false, k));

        assert_eq!(
            open(known(&ssh, true, false)),
            Err(Refused::Here),
            "SSH morta"
        );
        assert_eq!(
            open(known(&SessionKind::Shell, true, false)),
            Err(Refused::Here)
        );
        assert_eq!(
            open(known(&b, true, false)),
            Err(Refused::Here),
            "outro host"
        );
        assert_eq!(
            open(known(&a, true, true)),
            Err(Refused::Here),
            "ainda com aba"
        );
        assert_eq!(open(known(&a, false, false)), Err(Refused::Here), "viva");
        assert_eq!(open(known(&a, true, false)), Ok(info(id)), "desanexada");
        assert_eq!(open(None), Ok(info(id)));
        assert!(taken("a", true, false, None), "abertura em curso");
        assert!(
            taken("a", false, true, known(&a, true, false)),
            "PTY vivo aqui"
        );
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

    #[test]
    fn tamanho_de_la_fora_do_teto_vira_o_teto() {
        let id = Uuid::new_v4();
        let huge = PtyInfo {
            cols: u16::MAX,
            rows: 0,
            ..info(id)
        };
        let picked = pick(vec![huge], id, false).unwrap();
        assert_eq!((picked.cols, picked.rows), (MAX_DIM, 1));
    }

    #[test]
    fn o_mesmo_id_so_abre_uma_vez_por_vez() {
        let id = Uuid::new_v4();
        let first = Opening::reserve(id).expect("livre");
        assert!(Opening::reserve(id).is_none(), "segunda abertura em curso");
        drop(first);
        assert!(Opening::reserve(id).is_some(), "solta no fim");
    }
}
