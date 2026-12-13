//! O filtro do protocolo do `tyba-ptyd` entre o par do tailnet e o daemon
//! local (T5). Puro: decide quadro a quadro, sem E/S.
//!
//! O conjunto é o que o cliente remoto do R2 usa (`DaemonClient` com
//! `Connector` remoto), e nada além:
//! - `List` passa; a resposta só leva a grade (`sweep` `Never`: nada do
//!   Orbit, decisão 4 do R2), sem `pid` nem `meta`, com o nome conferido e
//!   redigido ([`foreign_label`], o mesmo do `list()` remoto).
//! - `Attach`, `Detach`, `Write`, `Resize`, `Query`, `Kill` e `Label` só em
//!   ids que o par pode tocar ([`Known`]): os que um `List` filtrado mostrou
//!   e os que o portão abriu. Um id de fora (uma sessão do Orbit que o par
//!   adivinhou) é recusado aqui e não chega ao daemon. O `Label` vai limpo e
//!   redigido.
//! - `Spawn` **nunca** passa como veio: o par só pede "sessão nova" (id,
//!   tamanho e nome) com `argv`, `env`, `cwd`, `meta` vazios e `sweep`
//!   `Never`; qualquer outra coisa é recusada sem chegar ao daemon. Quem
//!   monta o spawn é o portão ([`NewSession`]).
//! - `Hello` fora do começo e `AgentEvent` fecham a conexão; os pedidos do
//!   registro (v9) são recusados. Corpo só no `Write`.
//! - Nas respostas: `pid` mascarado no `HelloOk` (pelo portão), `None` no
//!   `Spawned` e no `State` (o grupo do primeiro plano é um pid); mensagens
//!   de erro redigidas; `Agent` e as respostas do registro nunca saem.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use tyba_ptyd::protocol::{Frame, Reply, Request, Sweep};
use uuid::Uuid;

use crate::daemon::client::foreign_label;
use crate::session::redact::redact;

/// Teto do [`Known`]: cheio, ele recomeça (o próximo `List` reaprende).
pub const MAX_KNOWN: usize = 4096;

/// Os ids que o par pode tocar. Um fato sobre o id (é da grade, ou foi o
/// portão que abriu), não sobre a conexão: as conexões de dados (uma por
/// PTY) usam o que a de controle aprendeu.
#[derive(Default)]
pub struct Known(Mutex<HashSet<Uuid>>);

impl Known {
    pub fn contains(&self, id: &Uuid) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    fn insert(&self, id: Uuid) {
        let mut set = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if set.len() >= MAX_KNOWN && !set.contains(&id) {
            set.clear();
        }
        set.insert(id);
    }
}

/// Os spawns em curso numa conexão (`seq` → id): o id só vira [`Known`]
/// quando o daemon responde `Spawned` àquele `seq` (um id que já existia,
/// como o de uma sessão do Orbit, volta `SpawnAborted` e não entra).
#[derive(Default)]
pub struct Pending(Mutex<HashMap<u64, Uuid>>);

impl Pending {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Uuid>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take(&self, seq: u64) -> Option<Uuid> {
        self.lock().remove(&seq)
    }
}

/// O pedido de sessão nova que o par pode fazer: só isto vem dele.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub seq: u64,
    pub id: Uuid,
    pub cols: u16,
    pub rows: u16,
    /// Já limpo e redigido.
    pub label: Option<String>,
}

#[derive(Debug)]
pub enum Verdict {
    /// Vai ao daemon como está.
    Forward(Frame<Request>),
    /// Não vai ao daemon: esta resposta volta ao par.
    Refuse(Frame<Reply>),
    /// O portão monta o spawn.
    Open(NewSession),
    /// Fora do protocolo: a conexão fecha.
    Close,
}

fn refuse(seq: u64, message: &str) -> Verdict {
    Verdict::Refuse(Frame::new(Reply::Error {
        seq,
        message: message.into(),
    }))
}

pub const UNKNOWN_ID: &str = "sessão fora do alcance do tailnet";
pub const SPAWN_FROM_PEER: &str = "o par não monta o spawn";
pub const OUTSIDE: &str = "pedido fora do protocolo do tailnet";

/// Decide um pedido do par.
pub fn request(frame: Frame<Request>, known: &Known, pending: &Pending) -> Verdict {
    let Frame { header, body } = frame;
    if !body.is_empty() && !matches!(header, Request::Write { .. }) {
        return match seq_of(&header) {
            Some(seq) => refuse(seq, OUTSIDE),
            None => Verdict::Close,
        };
    }
    let known_or = |seq: u64, id: &Uuid, req: Request, body: Vec<u8>| {
        if known.contains(id) {
            Verdict::Forward(Frame::with_body(req, body))
        } else {
            refuse(seq, UNKNOWN_ID)
        }
    };
    match header {
        Request::Hello { .. } | Request::AgentEvent { .. } => Verdict::Close,
        Request::RegistryGet { seq }
        | Request::RegistryChange { seq, .. }
        | Request::RegistryReplace { seq, .. } => refuse(seq, OUTSIDE),
        Request::List { seq } => Verdict::Forward(Frame::new(Request::List { seq })),
        Request::Spawn {
            seq,
            id,
            argv,
            env,
            cwd,
            cols,
            rows,
            meta,
            sweep,
            label,
        } => {
            if !argv.is_empty()
                || !env.is_empty()
                || cwd.is_some()
                || meta.is_some()
                || sweep != Sweep::Never
            {
                return refuse(seq, SPAWN_FROM_PEER);
            }
            let mut p = pending.lock();
            if p.contains_key(&seq) {
                return refuse(seq, OUTSIDE);
            }
            p.insert(seq, id);
            Verdict::Open(NewSession {
                seq,
                id,
                cols,
                rows,
                label: foreign_label(label),
            })
        }
        Request::Label { seq, id, label } => {
            let label = foreign_label(label);
            known_or(seq, &id, Request::Label { seq, id, label }, body)
        }
        r @ (Request::Write { seq, id }
        | Request::Resize { seq, id, .. }
        | Request::Kill { seq, id }
        | Request::Attach { seq, id }
        | Request::Detach { seq, id, .. }
        | Request::Query { seq, id }) => known_or(seq, &id, r, body),
    }
}

fn seq_of(r: &Request) -> Option<u64> {
    match r {
        Request::Hello { .. } | Request::AgentEvent { .. } => None,
        Request::Spawn { seq, .. }
        | Request::Label { seq, .. }
        | Request::Write { seq, .. }
        | Request::Resize { seq, .. }
        | Request::Kill { seq, .. }
        | Request::List { seq }
        | Request::Attach { seq, .. }
        | Request::Detach { seq, .. }
        | Request::Query { seq, .. }
        | Request::RegistryGet { seq }
        | Request::RegistryChange { seq, .. }
        | Request::RegistryReplace { seq, .. } => Some(*seq),
    }
}

/// Filtra uma resposta do daemon. `None`: não sai para o par. `mask`
/// esconde o pid do daemon no `HelloOk` (igual para o mesmo daemon, para o
/// cliente notar a troca, mas sem dizer qual é).
pub fn reply(
    frame: Frame<Reply>,
    known: &Known,
    pending: &Pending,
    mask: impl Fn(u32) -> u32,
) -> Option<Frame<Reply>> {
    let Frame { header, body } = frame;
    let header = match header {
        Reply::HelloOk { v, pid } => Reply::HelloOk { v, pid: mask(pid) },
        Reply::Spawned { seq, .. } => {
            if let Some(id) = pending.take(seq) {
                known.insert(id);
            }
            Reply::Spawned { seq, pid: None }
        }
        Reply::SpawnAborted { seq, message } => {
            pending.take(seq);
            Reply::SpawnAborted {
                seq,
                message: redact(&message).into_owned(),
            }
        }
        Reply::Error { seq, message } => {
            pending.take(seq);
            Reply::Error {
                seq,
                message: redact(&message).into_owned(),
            }
        }
        Reply::Ptys { seq, ptys } => Reply::Ptys {
            seq,
            ptys: ptys
                .into_iter()
                .filter(|p| p.sweep == Sweep::Never)
                .map(|mut p| {
                    p.pid = None;
                    p.meta = None;
                    p.label = foreign_label(p.label.take());
                    known.insert(p.id);
                    p
                })
                .collect(),
        },
        Reply::State { seq, line_echo, .. } => Reply::State {
            seq,
            foreground_group: None,
            line_echo,
        },
        Reply::Agent { .. } | Reply::Registry { .. } | Reply::RegistryChanged { .. } => {
            return None
        }
        r @ (Reply::Ok { .. }
        | Reply::Attached { .. }
        | Reply::Output { .. }
        | Reply::Exit { .. }) => r,
    };
    Some(Frame { header, body })
}
