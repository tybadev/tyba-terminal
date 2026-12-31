//! O filtro do protocolo do `tyba-ptyd` entre o par do tailnet e o daemon
//! local (T5). Puro: decide quadro a quadro, sem E/S.
//!
//! O conjunto é o que o cliente remoto do R2 usa (`DaemonClient` com
//! `Connector` remoto), e nada além:
//! - `List` passa; a resposta só leva a grade (`sweep` `Never`: nada do
//!   Orbit, decisão 4 do R2), sem `pid` nem `meta`, com o nome conferido e
//!   redigido ([`foreign_label`], o mesmo do `list()` remoto).
//! - `Attach`, `Observe`, `Detach`, `Write`, `Resize`, `Query`, `Kill` e `Label` só em
//!   ids que o par pode tocar ([`Known`]): os que um `List` filtrado mostrou
//!   e os que o portão abriu. Um id de fora (uma sessão do Orbit que o par
//!   adivinhou) é recusado aqui e não chega ao daemon. O `Label` vai limpo e
//!   redigido.
//! - `Spawn` **nunca** passa como veio: o par só pede "sessão nova" (id,
//!   tamanho e nome) com `argv`, `env`, `cwd`, `meta` vazios e `sweep`
//!   `Never`; qualquer outra coisa é recusada sem chegar ao daemon. Quem
//!   monta o spawn é o portão ([`NewSession`]).
//! - Um id só entra no [`Known`] por um `Spawned` que responde ao `Spawn`
//!   daquele id: cada pedido encaminhado fica em voo ([`Pending`]) pelo
//!   `seq`, com o tipo, até a resposta do mesmo tipo (ou o `Error`) daquele
//!   `seq`; um pedido com `seq` ainda em voo é recusado sem ir ao daemon.
//!   Com um só pedido por `seq` no daemon, o `Spawned` de um `seq` é o do
//!   `Spawn` pendente nele (o `Spawned` não traz o id; o `seq` único em voo
//!   é o que amarra a resposta ao id).
//! - CLI remota (v9 + relay): o `tyba` de uma sessão daqui pergunta ao
//!   TYBA do aparelho que a mostra. O `Attach` leva o `relay` que o par
//!   pediu (só em id do [`Known`], e o portão o tira de quem não abriu a
//!   sessão); o `RelayAsk` do daemon só sai para id
//!   do [`Known`], com `rid` e `argv` dentro dos tetos, e o portão ainda
//!   prende o `rid` ao aparelho e à ponte que o receberam
//!   ([`super::limit::RelayRids`]); o `RelayReply` do par vira
//!   [`Verdict::Answer`] (o portão confere o `rid` antes de mandar ao
//!   daemon). O `Relay` do par fecha a conexão (quem pergunta é o `tyba`
//!   DAQUI, nunca o par), o `relay` do `Spawn` do par é ignorado (quem
//!   monta o spawn é o portão) e o `Relayed` nunca sai.
//! - `Hello` fora do começo e `AgentEvent` fecham a conexão. Do registro
//!   (v9), só a leitura (S6): o `RegistryGet` não vai ao daemon por esta
//!   conexão; o portão responde com a visão do par ([`super::registry`]).
//!   Mudança (`RegistryChange`, `RegistryReplace`) e aviso
//!   (`RegistryWatch`) são recusados aqui. Corpo só no `Write`.
//! - Nas respostas: `pid` mascarado no `HelloOk` (pelo portão), `None` no
//!   `Spawned` e no `State` (o grupo do primeiro plano é um pid); mensagens
//!   de erro redigidas; `Agent` e as respostas do registro nunca saem; corpo
//!   só no `Attached` e no `Output`.
//! - Allowlist também nos campos: cada pedido que entra e cada resposta que
//!   sai é remontada campo a campo, com desestruturação sem `..`. Um campo
//!   novo no protocolo quebra a compilação aqui e obriga a decidir se ele
//!   passa.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use tyba_ptyd::protocol::{Frame, PtyInfo, Reply, Request, Sweep};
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

/// Teto de pedidos em voo numa conexão; acima, o pedido é recusado.
pub const MAX_PENDING: usize = 4096;

/// O tipo de um pedido em voo: só a resposta deste tipo (ou o `Error`) o
/// resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InFlight {
    /// O id que o `Spawned` promove ao [`Known`].
    Spawn(Uuid),
    List,
    Attach(Uuid),
    Query,
    /// `Label`, `Write`, `Resize`, `Kill`, `Detach`: respondem `Ok`.
    Ack,
}

/// Os pedidos em voo numa conexão (`seq` → tipo).
#[derive(Default)]
pub struct Pending(Mutex<HashMap<u64, InFlight>>);

impl Pending {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, InFlight>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Põe em voo. `false`: o `seq` já está em voo (ou o teto encheu).
    fn begin(&self, seq: u64, kind: InFlight) -> bool {
        let mut p = self.lock();
        if p.contains_key(&seq) || p.len() >= MAX_PENDING {
            return false;
        }
        p.insert(seq, kind);
        true
    }

    /// Resolve o `seq` só se o pedido em voo nele for do tipo que `fits`.
    fn resolve(&self, seq: u64, fits: impl Fn(&InFlight) -> bool) -> Option<InFlight> {
        let mut p = self.lock();
        if p.get(&seq).is_some_and(fits) {
            p.remove(&seq)
        } else {
            None
        }
    }

    /// O `seq` está em voo.
    fn busy(&self, seq: u64) -> bool {
        self.lock().contains_key(&seq)
    }

    /// Tira o `RelayReply` em voo no `seq` (o portão não o mandou ao daemon).
    pub fn cancel_ack(&self, seq: u64) {
        self.resolve(seq, |k| *k == InFlight::Ack);
    }

    /// Tira o `Spawn` em voo no `seq` (o portão não o mandou ao daemon).
    pub fn cancel_spawn(&self, seq: u64) -> Option<Uuid> {
        match self.resolve(seq, |k| matches!(k, InFlight::Spawn(_))) {
            Some(InFlight::Spawn(id)) => Some(id),
            _ => None,
        }
    }

    /// Os ids dos `Spawn` ainda em voo (no fim da conexão).
    pub fn spawns(&self) -> Vec<Uuid> {
        self.lock()
            .values()
            .filter_map(|k| match k {
                InFlight::Spawn(id) => Some(*id),
                _ => None,
            })
            .collect()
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
    /// O portão responde a leitura do registro ([`super::registry`]), por
    /// uma conexão própria com o daemon.
    Registry(u64),
    /// A resposta do par a um `RelayAsk` (CLI remota), já em voo no `seq`
    /// e dentro dos tetos: só vai ao daemon se o `rid` foi repassado a este
    /// aparelho, por esta ponte ([`super::limit::RelayRids::redeem`]).
    Answer {
        seq: u64,
        rid: String,
        frame: Frame<Request>,
    },
    /// Fora do protocolo: a conexão fecha.
    Close,
}

fn refuse(seq: u64, message: &str) -> Verdict {
    Verdict::Refuse(Frame::new(Reply::Error {
        seq,
        message: message.into(),
    }))
}

/// O mesmo texto que o cliente reconhece
/// ([`crate::daemon::client::GATE_UNKNOWN_ID`]): a recusa é do portão, não
/// do daemon.
pub const UNKNOWN_ID: &str = crate::daemon::client::GATE_UNKNOWN_ID;
pub const SPAWN_FROM_PEER: &str = "o par não monta o spawn";
pub const OUTSIDE: &str = "pedido fora do protocolo do tailnet";
pub const IN_FLIGHT: &str = "seq ainda em voo";
/// `Spawn` ou `Resize` acima do teto de tamanho ([`crate::pty::MAX_PEER_COLS`]).
pub const TOO_BIG: &str = "tamanho de terminal acima do teto";
/// O par só lê o registro deste aparelho.
pub const READ_ONLY: &str = "o registro pelo tailnet é só leitura";
/// `RelayReply` com um `rid` que o portão não repassou a este aparelho (ou
/// já respondido, ou vencido).
pub const RELAY_UNKNOWN: &str = "rid desconhecido ou já respondido";

/// O `rid` como o daemon o gera (`tyba_ptyd::relay::new_rid`): 128 bits em
/// hex minúsculo. Qualquer outra coisa não passa, em nenhum sentido.
fn valid_rid(rid: &str) -> bool {
    rid.len() == 32 && rid.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Decide um pedido do par. O que vai ao daemon (e o `Open`) fica em voo
/// em `pending` antes de sair daqui.
pub fn request(frame: Frame<Request>, known: &Known, pending: &Pending) -> Verdict {
    let Frame { header, body } = frame;
    // Corpo só no `Write` (a colagem) e no `RelayReply` (o stdout).
    let takes_body = matches!(header, Request::Write { .. } | Request::RelayReply { .. });
    if !body.is_empty() && !takes_body {
        return match seq_of(&header) {
            Some(seq) => refuse(seq, OUTSIDE),
            None => Verdict::Close,
        };
    }
    // Pedido de um id: só se o par pode tocá-lo, e só com o `seq` livre.
    let touch = |seq: u64, id: Uuid, kind: InFlight, req: Request, body: Vec<u8>| {
        if !known.contains(&id) {
            refuse(seq, UNKNOWN_ID)
        } else if !pending.begin(seq, kind) {
            refuse(seq, IN_FLIGHT)
        } else {
            Verdict::Forward(Frame::with_body(req, body))
        }
    };
    match header {
        Request::Hello { v: _ }
        | Request::AgentEvent { v: _, event: _ }
        | Request::Relay {
            v: _,
            token: _,
            argv: _,
        } => Verdict::Close,
        Request::RelayReply {
            seq,
            rid,
            code,
            stderr,
        } => {
            if !valid_rid(&rid) || tyba_ptyd::protocol::check_relay_output(&body, &stderr).is_err()
            {
                return refuse(seq, OUTSIDE);
            }
            if !pending.begin(seq, InFlight::Ack) {
                return refuse(seq, IN_FLIGHT);
            }
            let reply = Request::RelayReply {
                seq,
                rid: rid.clone(),
                code,
                stderr,
            };
            Verdict::Answer {
                seq,
                rid,
                frame: Frame::with_body(reply, body),
            }
        }
        Request::RegistryGet { seq } => {
            if pending.busy(seq) {
                refuse(seq, IN_FLIGHT)
            } else {
                Verdict::Registry(seq)
            }
        }
        Request::RegistryChange {
            seq,
            change: _,
            expect: _,
        }
        | Request::RegistryReplace {
            seq,
            expect: _,
            migrate: _,
        } => refuse(seq, READ_ONLY),
        Request::RegistryWatch { seq } => refuse(seq, OUTSIDE),
        Request::List { seq } => {
            if pending.begin(seq, InFlight::List) {
                Verdict::Forward(Frame::new(Request::List { seq }))
            } else {
                refuse(seq, IN_FLIGHT)
            }
        }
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
            // CLI remota: quem decide o `relay` do spawn é o portão, que o
            // monta ([`NewSession`] não leva o campo).
            relay: _,
        } => {
            if !argv.is_empty()
                || !env.is_empty()
                || cwd.is_some()
                || meta.is_some()
                || sweep != Sweep::Never
            {
                return refuse(seq, SPAWN_FROM_PEER);
            }
            // O mesmo teto do `Resize` (T8): o PTY nasce no tamanho pedido.
            if cols > crate::pty::MAX_PEER_COLS || rows > crate::pty::MAX_PEER_ROWS {
                return refuse(seq, TOO_BIG);
            }
            if !pending.begin(seq, InFlight::Spawn(id)) {
                return refuse(seq, IN_FLIGHT);
            }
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
            touch(
                seq,
                id,
                InFlight::Ack,
                Request::Label { seq, id, label },
                body,
            )
        }
        Request::Write { seq, id } => {
            touch(seq, id, InFlight::Ack, Request::Write { seq, id }, body)
        }
        // Tamanho no teto (gate da S6b): um aparelho não põe o PTY de quem
        // serve em 65535×65535 (a tela daqui e o `capture -S` de um terceiro
        // alocariam isso).
        Request::Resize {
            seq, cols, rows, ..
        } if cols > crate::pty::MAX_PEER_COLS || rows > crate::pty::MAX_PEER_ROWS => {
            refuse(seq, TOO_BIG)
        }
        Request::Resize {
            seq,
            id,
            cols,
            rows,
        } => touch(
            seq,
            id,
            InFlight::Ack,
            Request::Resize {
                seq,
                id,
                cols,
                rows,
            },
            body,
        ),
        Request::Kill { seq, id } => touch(seq, id, InFlight::Ack, Request::Kill { seq, id }, body),
        Request::Detach { seq, id, processed } => touch(
            seq,
            id,
            InFlight::Ack,
            Request::Detach { seq, id, processed },
            body,
        ),
        // O `relay` é o que o par pediu; o portão ainda o tira de quem não
        // abriu a sessão ([`super::Gate::relay_attach`]): o `Known` é do
        // portão inteiro, não do aparelho.
        Request::Attach { seq, id, relay } => touch(
            seq,
            id,
            InFlight::Attach(id),
            Request::Attach { seq, id, relay },
            body,
        ),
        Request::Observe { seq, id } => touch(
            seq,
            id,
            InFlight::Attach(id),
            Request::Observe { seq, id },
            body,
        ),
        Request::Query { seq, id } => {
            touch(seq, id, InFlight::Query, Request::Query { seq, id }, body)
        }
    }
}

fn seq_of(r: &Request) -> Option<u64> {
    match r {
        Request::Hello { .. } | Request::AgentEvent { .. } | Request::Relay { .. } => None,
        Request::Spawn { seq, .. }
        | Request::Label { seq, .. }
        | Request::Write { seq, .. }
        | Request::Resize { seq, .. }
        | Request::Kill { seq, .. }
        | Request::List { seq }
        | Request::Attach { seq, .. }
        | Request::Observe { seq, .. }
        | Request::Detach { seq, .. }
        | Request::Query { seq, .. }
        | Request::RegistryGet { seq }
        | Request::RegistryChange { seq, .. }
        | Request::RegistryReplace { seq, .. }
        | Request::RegistryWatch { seq }
        | Request::RelayReply { seq, .. } => Some(*seq),
    }
}

/// Uma linha do `List` como sai para o par: sem `pid`, sem `meta`, nome
/// conferido e redigido.
fn peer_pty(p: PtyInfo) -> PtyInfo {
    let PtyInfo {
        id,
        pid: _,
        cols,
        rows,
        exited,
        meta: _,
        sweep,
        attached,
        label,
    } = p;
    PtyInfo {
        id,
        pid: None,
        cols,
        rows,
        exited,
        meta: None,
        sweep,
        attached,
        label: foreign_label(label),
    }
}

/// Filtra uma resposta do daemon. `None`: não sai para o par. `mask`
/// esconde o pid do daemon no `HelloOk` (igual para o mesmo daemon, para o
/// cliente notar a troca, mas sem dizer qual é). `spawn` ouve cada `Spawn`
/// em voo que se resolve: `(id, true)` no `Spawned`, `(id, false)` no
/// `SpawnAborted` ou no `Error`.
pub fn reply(
    frame: Frame<Reply>,
    known: &Known,
    pending: &Pending,
    mask: impl Fn(u32) -> u32,
    mut spawn: impl FnMut(Uuid, bool),
) -> Option<Frame<Reply>> {
    let Frame { header, body } = frame;
    let is_spawn = |k: &InFlight| matches!(k, InFlight::Spawn(_));
    // Só o `Attached` e o `Output` levam corpo (a tela, a saída).
    let (header, body) = match header {
        Reply::HelloOk { v, pid } => (Reply::HelloOk { v, pid: mask(pid) }, Vec::new()),
        Reply::Spawned { seq, pid: _ } => {
            if let Some(InFlight::Spawn(id)) = pending.resolve(seq, is_spawn) {
                known.insert(id);
                spawn(id, true);
            }
            (Reply::Spawned { seq, pid: None }, Vec::new())
        }
        Reply::SpawnAborted { seq, message } => {
            if let Some(InFlight::Spawn(id)) = pending.resolve(seq, is_spawn) {
                spawn(id, false);
            }
            let message = redact(&message).into_owned();
            (Reply::SpawnAborted { seq, message }, Vec::new())
        }
        Reply::Error { seq, message } => {
            // O `Error` de um `seq` é do único pedido em voo nele.
            if let Some(InFlight::Spawn(id)) = pending.resolve(seq, |_| true) {
                spawn(id, false);
            }
            let message = redact(&message).into_owned();
            (Reply::Error { seq, message }, Vec::new())
        }
        Reply::Ok { seq } => {
            pending.resolve(seq, |k| *k == InFlight::Ack);
            (Reply::Ok { seq }, Vec::new())
        }
        Reply::Ptys { seq, ptys } => {
            pending.resolve(seq, |k| *k == InFlight::List);
            let ptys = ptys
                .into_iter()
                .filter(|p| p.sweep == Sweep::Never)
                .map(|p| {
                    known.insert(p.id);
                    peer_pty(p)
                })
                .collect();
            (Reply::Ptys { seq, ptys }, Vec::new())
        }
        Reply::State {
            seq,
            foreground_group: _,
            line_echo,
        } => {
            pending.resolve(seq, |k| *k == InFlight::Query);
            let state = Reply::State {
                seq,
                foreground_group: None,
                line_echo,
            };
            (state, Vec::new())
        }
        Reply::Attached {
            seq,
            id,
            exited,
            seen,
            lost,
            start,
        } => {
            pending.resolve(seq, |k| *k == InFlight::Attach(id));
            let attached = Reply::Attached {
                seq,
                id,
                exited,
                seen,
                lost,
                start,
            };
            (attached, body)
        }
        Reply::Output { id } => (Reply::Output { id }, body),
        Reply::Exit { id, code } => (Reply::Exit { id, code }, Vec::new()),
        Reply::Agent {
            id: _,
            event: _,
            replay: _,
        }
        | Reply::Registry { seq: _, version: _ }
        | Reply::RegistryChanged {
            seq: _,
            version: _,
            outcome: _,
        }
        | Reply::RegistryUpdated { version: _ }
        | Reply::Relayed { code: _, stderr: _ } => return None,
        // CLI remota: o `tyba` da sessão `id` pergunta a quem se ligou a
        // ela com `relay`. Só de sessão que o par pode tocar; quem chama
        // ainda prende o `rid` ao aparelho antes de o quadro sair.
        Reply::RelayAsk { id, rid, argv } => {
            if !known.contains(&id)
                || !valid_rid(&rid)
                || tyba_ptyd::protocol::check_relay_argv(&argv).is_err()
            {
                return None;
            }
            (Reply::RelayAsk { id, rid, argv }, Vec::new())
        }
    };
    Some(Frame { header, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tyba_ptyd::protocol::Opaque;

    const S: Uuid = Uuid::from_u128(0x5);
    const NOVO: Uuid = Uuid::from_u128(0x40);
    const ORBIT: Uuid = Uuid::from_u128(0x22);

    fn spawn(seq: u64, id: Uuid) -> Request {
        spawn_sized(seq, id, 80, 24)
    }

    fn spawn_sized(seq: u64, id: Uuid, cols: u16, rows: u16) -> Request {
        Request::Spawn {
            seq,
            id,
            argv: vec![],
            env: vec![],
            cwd: None,
            cols,
            rows,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
        }
    }

    fn known_with(ids: &[Uuid]) -> Known {
        let k = Known::default();
        for id in ids {
            k.insert(*id);
        }
        k
    }

    fn req(r: Request, known: &Known, pending: &Pending) -> Verdict {
        request(Frame::new(r), known, pending)
    }

    /// A resposta como sai para o par, e os `Spawn` que ela resolveu.
    fn rep(r: Reply, known: &Known, pending: &Pending) -> (Option<Reply>, Vec<(Uuid, bool)>) {
        let mut spawns = Vec::new();
        let out = reply(
            Frame::new(r),
            known,
            pending,
            |p| p,
            |id, ok| spawns.push((id, ok)),
        );
        (out.map(|f| f.header), spawns)
    }

    fn in_flight(v: &Verdict, seq: u64) -> bool {
        matches!(v, Verdict::Refuse(Frame { header: Reply::Error { seq: s, message }, .. })
            if *s == seq && message == IN_FLIGHT)
    }

    /// A sequência do gate: `Write{5,S morto}` → `Spawn{5,NOVO}` →
    /// `Error{5}` (do Write) → `Spawn{5,ORBIT}` → o `Spawned{5}` que seria do
    /// NOVO. O `Spawn{5,NOVO}` com o `seq` em voo não sai daqui; o ORBIT
    /// nunca entra no `Known`.
    #[test]
    fn a_seq_in_flight_never_promotes_an_outside_id() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        assert!(matches!(
            req(Request::Write { seq: 5, id: S }, &known, &pending),
            Verdict::Forward(_)
        ));
        let v = req(spawn(5, NOVO), &known, &pending);
        assert!(in_flight(&v, 5), "{v:?}");
        // O `Error{5}` é do Write (o único em voo no 5): nenhum spawn resolve.
        let (_, spawns) = rep(
            Reply::Error {
                seq: 5,
                message: "pty morto".into(),
            },
            &known,
            &pending,
        );
        assert!(spawns.is_empty());
        assert!(matches!(
            req(spawn(5, ORBIT), &known, &pending),
            Verdict::Open(NewSession { id: ORBIT, .. })
        ));
        // O daemon recusa o ORBIT (o id existe): nada entra.
        let (_, spawns) = rep(
            Reply::SpawnAborted {
                seq: 5,
                message: "id em uso".into(),
            },
            &known,
            &pending,
        );
        assert_eq!(spawns, vec![(ORBIT, false)]);
        // Um `Spawned{5}` perdido (o do NOVO, se ele tivesse passado) não
        // acha `Spawn` em voo.
        let (_, spawns) = rep(Reply::Spawned { seq: 5, pid: None }, &known, &pending);
        assert!(spawns.is_empty());
        assert!(!known.contains(&ORBIT) && !known.contains(&NOVO));
    }

    /// Gate da S6b: `Resize` acima do teto é recusado sem ir ao daemon; no
    /// teto, passa.
    #[test]
    fn a_resize_above_the_cap_never_reaches_the_daemon() {
        use crate::pty::{MAX_PEER_COLS, MAX_PEER_ROWS};
        let known = known_with(&[S]);
        let pending = Pending::default();
        for (seq, cols, rows) in [
            (1, u16::MAX, u16::MAX),
            (2, MAX_PEER_COLS + 1, 24),
            (3, 80, MAX_PEER_ROWS + 1),
        ] {
            let v = req(
                Request::Resize {
                    seq,
                    id: S,
                    cols,
                    rows,
                },
                &known,
                &pending,
            );
            let refused = matches!(
                &v,
                Verdict::Refuse(f) if matches!(&f.header, Reply::Error { message, .. } if message == TOO_BIG)
            );
            assert!(refused, "{v:?}");
        }
        let at_cap = Request::Resize {
            seq: 4,
            id: S,
            cols: MAX_PEER_COLS,
            rows: MAX_PEER_ROWS,
        };
        assert!(matches!(req(at_cap, &known, &pending), Verdict::Forward(_)));
    }

    /// T8: o `Spawn` do par leva o mesmo teto do `Resize`. Acima dele, a
    /// recusa sai sem ir ao daemon e sem ocupar o `seq`; no teto, abre.
    #[test]
    fn a_spawn_above_the_cap_never_reaches_the_daemon() {
        use crate::pty::{MAX_PEER_COLS, MAX_PEER_ROWS};
        let known = Known::default();
        let pending = Pending::default();
        for (cols, rows) in [
            (u16::MAX, u16::MAX),
            (MAX_PEER_COLS + 1, 24),
            (80, MAX_PEER_ROWS + 1),
        ] {
            let v = req(spawn_sized(1, NOVO, cols, rows), &known, &pending);
            let refused = matches!(
                &v,
                Verdict::Refuse(f) if matches!(&f.header, Reply::Error { message, .. } if message == TOO_BIG)
            );
            assert!(refused, "{v:?}");
            assert!(pending.spawns().is_empty());
        }
        let at_cap = spawn_sized(1, NOVO, MAX_PEER_COLS, MAX_PEER_ROWS);
        assert!(matches!(
            req(at_cap, &known, &pending),
            Verdict::Open(NewSession { id: NOVO, .. })
        ));
    }

    /// Variações: só a resposta do tipo do pedido resolve o `seq`.
    #[test]
    fn only_the_reply_of_the_same_kind_resolves_a_seq() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        // `Spawned` num `seq` que tem um Write em voo: não promove nada e
        // não tira o Write.
        assert!(matches!(
            req(Request::Write { seq: 6, id: S }, &known, &pending),
            Verdict::Forward(_)
        ));
        let (_, spawns) = rep(Reply::Spawned { seq: 6, pid: None }, &known, &pending);
        assert!(spawns.is_empty());
        assert!(in_flight(&req(spawn(6, ORBIT), &known, &pending), 6));
        let (_, _) = rep(Reply::Ok { seq: 6 }, &known, &pending);
        // Livre, o mesmo `seq` serve a um spawn novo.
        assert!(matches!(
            req(spawn(6, NOVO), &known, &pending),
            Verdict::Open(_)
        ));
        // `Ok`, `Ptys`, `State` e `Attached` não resolvem um Spawn.
        for r in [
            Reply::Ok { seq: 6 },
            Reply::Ptys {
                seq: 6,
                ptys: vec![],
            },
            Reply::State {
                seq: 6,
                foreground_group: None,
                line_echo: None,
            },
            Reply::Attached {
                seq: 6,
                id: NOVO,
                exited: None,
                seen: 0,
                lost: 0,
                start: None,
            },
        ] {
            assert!(rep(r, &known, &pending).1.is_empty());
        }
        assert!(in_flight(
            &req(Request::List { seq: 6 }, &known, &pending),
            6
        ));
        // O `Spawned` dele, sim: o NOVO entra.
        let (out, spawns) = rep(
            Reply::Spawned {
                seq: 6,
                pid: Some(9),
            },
            &known,
            &pending,
        );
        assert_eq!(spawns, vec![(NOVO, true)]);
        assert_eq!(out, Some(Reply::Spawned { seq: 6, pid: None }));
        assert!(known.contains(&NOVO));
        // `Error` de um Spawn em voo o resolve como falha.
        assert!(matches!(
            req(spawn(7, ORBIT), &known, &pending),
            Verdict::Open(_)
        ));
        let (_, spawns) = rep(
            Reply::Error {
                seq: 7,
                message: "x".into(),
            },
            &known,
            &pending,
        );
        assert_eq!(spawns, vec![(ORBIT, false)]);
        assert!(!known.contains(&ORBIT));
        // O `Attached` só resolve o Attach do mesmo id.
        assert!(matches!(
            req(
                Request::Attach {
                    seq: 8,
                    id: S,
                    relay: false
                },
                &known,
                &pending
            ),
            Verdict::Forward(_)
        ));
        let attached = |id| Reply::Attached {
            seq: 8,
            id,
            exited: None,
            seen: 0,
            lost: 0,
            start: None,
        };
        rep(attached(NOVO), &known, &pending);
        assert!(in_flight(
            &req(Request::Query { seq: 8, id: S }, &known, &pending),
            8
        ));
        rep(attached(S), &known, &pending);
        assert!(matches!(
            req(Request::Query { seq: 8, id: S }, &known, &pending),
            Verdict::Forward(_)
        ));
    }

    /// T8: o `Observe` (o `Attach` só de leitura) segue as regras do
    /// `Attach`: só em id conhecido, passa como `Observe`, e o `Attached`
    /// dele resolve o `seq`.
    #[test]
    fn observe_follows_the_attach_rules() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        assert!(matches!(
            req(Request::Observe { seq: 1, id: ORBIT }, &known, &pending),
            Verdict::Refuse(_)
        ));
        assert!(matches!(
            req(Request::Observe { seq: 1, id: S }, &known, &pending),
            Verdict::Forward(Frame {
                header: Request::Observe { seq: 1, id: S },
                ..
            })
        ));
        let attached = Reply::Attached {
            seq: 1,
            id: S,
            exited: None,
            seen: 0,
            lost: 0,
            start: None,
        };
        assert!(rep(attached, &known, &pending).0.is_some());
        assert!(matches!(
            req(Request::Observe { seq: 1, id: S }, &known, &pending),
            Verdict::Forward(_)
        ));
    }

    /// O pedido recusado (id de fora) não fica em voo; o teto de pedidos em
    /// voo recusa sem encaminhar.
    #[test]
    fn refused_requests_are_not_in_flight_and_in_flight_is_capped() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        assert!(matches!(
            req(Request::Kill { seq: 1, id: ORBIT }, &known, &pending),
            Verdict::Refuse(_)
        ));
        assert!(matches!(
            req(spawn(1, NOVO), &known, &pending),
            Verdict::Open(_)
        ));
        for seq in 2..MAX_PENDING as u64 + 1 {
            assert!(matches!(
                req(Request::List { seq }, &known, &pending),
                Verdict::Forward(_)
            ));
        }
        let v = req(Request::List { seq: 1 << 40 }, &known, &pending);
        assert!(in_flight(&v, 1 << 40));
    }

    fn version() -> tyba_ptyd::protocol::RegistryVersion {
        tyba_ptyd::protocol::RegistryVersion {
            instance: Uuid::nil(),
            generation: 1,
        }
    }

    fn refused_with(v: &Verdict, seq: u64, why: &str) -> bool {
        matches!(v, Verdict::Refuse(Frame { header: Reply::Error { seq: s, message }, .. })
            if *s == seq && message == why)
    }

    /// S6: do registro, o par só lê. A mudança (com e sem `expect`), a troca
    /// inteira (com e sem a migração, com e sem corpo) e o aviso são
    /// recusados aqui e nunca viram `Forward`; a leitura vira `Registry` (o
    /// portão responde) e também nunca vai ao daemon por esta conexão.
    #[test]
    fn the_registry_is_read_only_through_the_gate() {
        let known = Known::default();
        let pending = Pending::default();
        for expect in [None, Some(version())] {
            let request = Request::RegistryChange {
                seq: 2,
                change: tyba_registry::Change::BackTab,
                expect,
            };
            assert!(refused_with(&req(request, &known, &pending), 2, READ_ONLY));
        }
        for migrate in [false, true] {
            let replace = Request::RegistryReplace {
                seq: 3,
                expect: None,
                migrate,
            };
            assert!(refused_with(
                &req(replace.clone(), &known, &pending),
                3,
                READ_ONLY
            ));
            // Com o layout no corpo: recusado antes de olhar o pedido.
            let v = request(Frame::with_body(replace, b"{}".to_vec()), &known, &pending);
            assert!(refused_with(&v, 3, OUTSIDE), "{v:?}");
        }
        assert!(refused_with(
            &req(Request::RegistryWatch { seq: 4 }, &known, &pending),
            4,
            OUTSIDE
        ));
        assert!(matches!(
            req(Request::RegistryGet { seq: 5 }, &known, &pending),
            Verdict::Registry(5)
        ));
        // A leitura com corpo não é leitura.
        let v = request(
            Frame::with_body(Request::RegistryGet { seq: 6 }, b"x".to_vec()),
            &known,
            &pending,
        );
        assert!(refused_with(&v, 6, OUTSIDE), "{v:?}");
        // Num `seq` em voo, a leitura espera a vez como os outros pedidos.
        assert!(matches!(
            req(Request::List { seq: 7 }, &known, &pending),
            Verdict::Forward(_)
        ));
        assert!(in_flight(
            &req(Request::RegistryGet { seq: 7 }, &known, &pending),
            7
        ));
    }

    /// As respostas do registro que o daemon mande por esta conexão nunca
    /// saem para o par (a leitura do par sai pelo portão, já filtrada).
    #[test]
    fn registry_replies_from_the_daemon_never_reach_the_peer() {
        let known = Known::default();
        let pending = Pending::default();
        let version = version();
        for r in [
            Reply::Registry { seq: 1, version },
            Reply::RegistryChanged {
                seq: 1,
                version,
                outcome: tyba_registry::Outcome::Done,
            },
            Reply::RegistryUpdated { version },
        ] {
            assert_eq!(rep(r, &known, &pending).0, None);
        }
    }

    /// Campo a campo: o que não está na allowlist não sai (o `pid` e o `meta`
    /// da linha do `List`, o corpo de quem não tem corpo).
    #[test]
    fn replies_are_rebuilt_field_by_field() {
        let known = Known::default();
        let pending = Pending::default();
        let pty = PtyInfo {
            id: S,
            pid: Some(1),
            cols: 80,
            rows: 24,
            exited: Some(Some(0)),
            meta: Some(Opaque("token".into())),
            sweep: Sweep::Never,
            attached: true,
            label: Some("aba".into()),
        };
        let out = reply(
            Frame::with_body(
                Reply::Ptys {
                    seq: 1,
                    ptys: vec![pty],
                },
                b"x".to_vec(),
            ),
            &known,
            &pending,
            |p| p,
            |_, _| {},
        )
        .unwrap();
        assert!(out.body.is_empty());
        let Reply::Ptys { ptys, .. } = out.header else {
            panic!()
        };
        assert_eq!(
            ptys,
            vec![PtyInfo {
                id: S,
                pid: None,
                cols: 80,
                rows: 24,
                exited: Some(Some(0)),
                meta: None,
                sweep: Sweep::Never,
                attached: true,
                label: Some("aba".into()),
            }]
        );
        let body = |r: Reply| {
            reply(
                Frame::with_body(r, b"tela".to_vec()),
                &known,
                &pending,
                |p| p,
                |_, _| {},
            )
            .unwrap()
            .body
        };
        assert!(body(Reply::Ok { seq: 2 }).is_empty());
        assert!(body(Reply::Exit { id: S, code: None }).is_empty());
        assert_eq!(body(Reply::Output { id: S }), b"tela");
    }

    // Sintéticos, no formato do daemon (128 bits em hex).
    const RID: &str = "000000000000000000000000000000a1";

    fn relay_reply(seq: u64, rid: &str) -> Request {
        Request::RelayReply {
            seq,
            rid: rid.into(),
            code: 0,
            stderr: String::new(),
        }
    }

    /// CLI remota: o `Relay` do par fecha a conexão (quem pergunta é o
    /// `tyba` daqui); o `relay` do `Spawn` do par não chega ao spawn (o
    /// portão o monta); o `Attach` leva o `relay` do par, só em id do
    /// `Known`.
    #[test]
    fn the_peer_never_asks_and_only_attaches_with_relay_to_a_known_id() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        let relay = Request::Relay {
            v: tyba_ptyd::protocol::PROTOCOL_VERSION,
            token: tyba_ptyd::protocol::RelayToken("ab".repeat(32)),
            argv: vec!["pane".into(), "ls".into()],
        };
        assert!(matches!(req(relay, &known, &pending), Verdict::Close));
        for relay in [true, false] {
            let v = req(
                Request::Attach {
                    seq: 4,
                    id: S,
                    relay,
                },
                &known,
                &pending,
            );
            let Verdict::Forward(Frame { header, .. }) = v else {
                panic!("{v:?}")
            };
            assert_eq!(
                header,
                Request::Attach {
                    seq: 4,
                    id: S,
                    relay
                }
            );
            rep(
                Reply::Attached {
                    seq: 4,
                    id: S,
                    exited: None,
                    seen: 0,
                    lost: 0,
                    start: None,
                },
                &known,
                &pending,
            );
        }
        // Sessão de fora (do Orbit): não se liga, com ou sem relay.
        let v = req(
            Request::Attach {
                seq: 5,
                id: ORBIT,
                relay: true,
            },
            &known,
            &pending,
        );
        assert!(refused_with(&v, 5, UNKNOWN_ID), "{v:?}");
        let peer_spawn = Request::Spawn {
            seq: 6,
            id: NOVO,
            argv: vec![],
            env: vec![],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: true,
        };
        // O `NewSession` não leva `relay`: quem monta o spawn é o portão.
        assert!(matches!(
            req(peer_spawn, &known, &pending),
            Verdict::Open(NewSession { seq: 6, .. })
        ));
    }

    /// O `RelayReply` do par nunca vira `Forward`: sai como `Answer` (em
    /// voo no `seq`, com o stdout no corpo) para o portão conferir o `rid`.
    /// Fora do formato ou dos tetos, é recusado aqui, sem ficar em voo.
    #[test]
    fn a_relay_reply_is_handed_to_the_gate_and_capped() {
        use tyba_ptyd::protocol::{MAX_RELAY_STDERR_BYTES, MAX_RELAY_STDOUT_BYTES};
        let known = known_with(&[S]);
        let pending = Pending::default();
        let v = request(
            Frame::with_body(relay_reply(3, RID), b"saida".to_vec()),
            &known,
            &pending,
        );
        let Verdict::Answer { seq, rid, frame } = v else {
            panic!("{v:?}")
        };
        assert_eq!((seq, rid.as_str()), (3, RID));
        assert_eq!(frame.header, relay_reply(3, RID));
        assert_eq!(frame.body, b"saida");
        // Em voo: o mesmo `seq` não serve a outro pedido até o `Ok`.
        assert!(in_flight(&req(relay_reply(3, RID), &known, &pending), 3));
        assert!(in_flight(&req(spawn(3, ORBIT), &known, &pending), 3));
        // O portão recusou o `rid`: o `seq` volta.
        pending.cancel_ack(3);
        assert!(!pending.busy(3));
        // `rid` fora do formato do daemon.
        for (seq, rid) in [
            (10, String::new()),
            (11, "a1".into()),
            (12, RID.to_uppercase()),
            (13, format!("{RID}00")),
            (14, "g".repeat(32)),
        ] {
            let v = req(relay_reply(seq, &rid), &known, &pending);
            assert!(refused_with(&v, seq, OUTSIDE), "{rid:?}: {v:?}");
            assert!(!pending.busy(seq));
        }
        // Acima dos tetos do protocolo.
        let big_err = Request::RelayReply {
            seq: 20,
            rid: RID.into(),
            code: 1,
            stderr: "e".repeat(MAX_RELAY_STDERR_BYTES + 1),
        };
        assert!(refused_with(&req(big_err, &known, &pending), 20, OUTSIDE));
        let big_out = Frame::with_body(relay_reply(21, RID), vec![0; MAX_RELAY_STDOUT_BYTES + 1]);
        assert!(refused_with(
            &request(big_out, &known, &pending),
            21,
            OUTSIDE
        ));
        assert!(!pending.busy(20) && !pending.busy(21));
    }

    /// O `RelayAsk` do daemon só sai para id do `Known`, com `rid` e `argv`
    /// dentro do formato, e sem corpo; o `Relayed` nunca sai.
    #[test]
    fn a_relay_ask_only_leaves_for_a_known_id() {
        let known = known_with(&[S]);
        let pending = Pending::default();
        let ask = |id, rid: &str, argv: Vec<String>| Reply::RelayAsk {
            id,
            rid: rid.into(),
            argv,
        };
        let ls = || vec!["pane".to_string(), "ls".to_string()];
        let out = reply(
            Frame::with_body(ask(S, RID, ls()), b"x".to_vec()),
            &known,
            &pending,
            |p| p,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(out.header, ask(S, RID, ls()));
        assert!(out.body.is_empty());
        // Sessão que o par não pode tocar, `rid` fora do formato, `argv`
        // acima dos tetos.
        assert_eq!(rep(ask(ORBIT, RID, ls()), &known, &pending).0, None);
        assert_eq!(rep(ask(S, "r1", ls()), &known, &pending).0, None);
        let many = vec!["a".to_string(); tyba_ptyd::protocol::MAX_RELAY_ARGS + 1];
        assert_eq!(rep(ask(S, RID, many), &known, &pending).0, None);
        assert_eq!(
            rep(ask(S, RID, vec!["a\0b".into()]), &known, &pending).0,
            None
        );
        let relayed = Reply::Relayed {
            code: 0,
            stderr: String::new(),
        };
        assert_eq!(rep(relayed, &known, &pending).0, None);
    }
}
