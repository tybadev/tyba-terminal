//! Tailscale embutido, bloco T5: o portão. Cada conexão que o auxiliar
//! entrega (fd + WhoIs, T2) passa, nesta ordem, por:
//!
//! 1. **Nó servindo:** só com o nó `Running` e a lista de pareamentos ligada
//!    ao `StableNodeID` dele ([`Gate::set_node`], decisão 8).
//! 2. **WhoIs** ([`check_peer`], T4): tag, compartilhado ou outra pessoa →
//!    o fd fecha, nenhum byte lido ou escrito.
//! 3. **Tetos antes do handshake** ([`limit`]): taxa por nó e global (o
//!    coordenador comprometido troca de identidade), vagas de conexão no
//!    total e em handshake. Recusa = o fd fecha.
//! 4. **Noise IK** (T3) com prazo absoluto ([`Limits::handshake_timeout`])
//!    e o `authorize` puro do T4: nada de "último uso", "conectando" nem
//!    aviso antes de `accept` voltar `Ok`.
//! 5. **`admit`** (T4) com o teto por aparelho e um fechador que é um
//!    `try_clone` próprio do socket (a revogação derruba a ponte na hora).
//! 6. **Ponte cifrada** até o `tyba-ptyd` local: o primeiro quadro do par
//!    tem de ser o `Hello`, com prazo; depois, cada pedido passa pelo
//!    [`filter`] (o conjunto do cliente remoto do R2) e cada resposta
//!    também. Os quadros do daemon viajam como um fluxo de bytes dentro das
//!    mensagens do Noise, com teto de cabeçalho e de corpo por quadro.
//!
//! ## Spawn montado deste lado
//! O par só pede "sessão nova" (id, tamanho, nome): o `argv`, o `env` e a
//! pasta saem de [`crate::remote::spawn::guarded_spawn`], o mesmo do R2 —
//! env mínimo da decisão 9 com a conta deste usuário (passwd, nunca o env do
//! app), o `core.hooksPath` com o `pre-push` deste app (conferido e
//! regravado a cada sessão; sem ele, não há sessão) e o shell de login.
//! Sem `TYBA_BIN` nem shim do agente no primeiro corte (pergunta 6 do
//! estudo: o env mínimo, decidido no T5).
//!
//! ## Fim da conexão
//! [`End::Revoked`] só quando o fechador do `admit` foi chamado (revogação,
//! logout, troca de nó). Todo o resto é [`End::Dropped`], inclusive o
//! `Closed` limpo do Noise: EOF entre quadros não é autenticado (um
//! intermediário corta onde quiser), então nunca é fim proposital do par.
//! A queda só fecha a ponte: as sessões seguem no daemon, como no R2.
//!
//! Atrás da flag `[experimental] tailnet`: sem ela, [`Gate::new`] recusa.
//! Ainda sem a janela de pareamento na mesma porta (T7) e sem quem ligue o
//! portão ao nó no app (T6/T7: [`Gate::handler`] e [`Gate::set_node`]).

pub mod filter;
pub mod limit;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tyba_ptyd::protocol::{
    read_frame, read_frame_within, write_frame, Frame, Reply, Request, Sweep,
};

use self::filter::{Known, NewSession, Pending, Verdict};
use self::limit::{Rate, RateLimit, Slot};
use super::identity::DeviceKey;
use super::noise::{self, Binding, Receiver, Sender, Transport, MAX_PLAINTEXT};
use super::pairing::flow::Until;
use super::pairing::{check_peer, Pairings, Refusal, VerifiedPeer};
use super::state::{NodeState, PeerInfo, SelfInfo};
use crate::remote::spawn::{guarded_spawn, RemotePasswd};

/// Os tetos do portão.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Do primeiro byte à confirmação do IK, absoluto.
    pub handshake_timeout: Duration,
    /// Até o `Hello` do par, depois do handshake.
    pub hello_timeout: Duration,
    /// Escrita para o par: um par que para de ler não segura a ponte.
    pub write_timeout: Duration,
    /// Conexões em handshake ao mesmo tempo.
    pub max_handshaking: usize,
    /// Conexões no total (em handshake e vivas).
    pub max_total: usize,
    /// Conexões vivas por aparelho (uma de controle e uma por PTY).
    pub max_per_device: usize,
    pub node_rate: Rate,
    pub global_rate: Rate,
    /// Cabeçalho de um quadro do par (sem env nem argv, um pedido é pequeno).
    pub max_header: u32,
    /// Corpo de um quadro do par (só o `Write` tem corpo: uma colagem).
    pub max_body: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            handshake_timeout: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            max_handshaking: 16,
            max_total: 256,
            max_per_device: 128,
            node_rate: Rate {
                burst: 32.0,
                per_sec: 2.0,
            },
            global_rate: Rate {
                burst: 64.0,
                per_sec: 4.0,
            },
            max_header: 16 << 10,
            max_body: 1 << 20,
        }
    }
}

/// Abre uma conexão nova com o `tyba-ptyd` local.
pub type DaemonDial = Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;
/// A pasta de hooks do guarda-corpo, conferida (e regravada) agora.
pub type HooksDir = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

pub struct Config {
    pub key: Arc<DeviceKey>,
    pub pairings: Pairings,
    pub daemon: DaemonDial,
    /// A conta deste usuário (passwd), para o env mínimo.
    pub account: RemotePasswd,
    pub hooks: HooksDir,
    pub limits: Limits,
}

/// Por que uma conexão foi recusada antes do handshake (o fd fechou).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// O nó não está `Running` (ou a lista não ligou ao nó).
    NotServing,
    Peer(Refusal),
    Rate,
    Busy,
}

/// Como uma conexão aceita acabou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Handshake(noise::Error),
    /// O `admit` recusou (revogado no meio, teto do aparelho).
    Admit(String),
    /// O primeiro quadro não foi um `Hello` no prazo.
    Hello,
    /// O daemon local não atendeu.
    Daemon,
    /// O fechador do `admit` foi chamado: revogação, logout ou troca de nó.
    Revoked,
    /// Rede, par ou daemon. Inclui o `Closed` limpo: nunca fim proposital.
    Dropped,
}

pub const SPAWN_REFUSED: &str = "o guarda-corpo deste aparelho não está pronto; a sessão não abre";

pub struct Gate {
    cfg: Config,
    me: Mutex<Option<SelfInfo>>,
    rate: RateLimit,
    handshaking: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    known: Arc<Known>,
    salt: [u8; 16],
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gate {
    pub fn new(enabled: bool, cfg: Config) -> Result<Arc<Gate>, String> {
        if !enabled {
            return Err("disabled".into());
        }
        let rate = RateLimit::new(cfg.limits.node_rate, cfg.limits.global_rate);
        Ok(Arc::new(Gate {
            cfg,
            me: Mutex::new(None),
            rate,
            handshaking: Default::default(),
            total: Default::default(),
            known: Default::default(),
            salt: uuid::Uuid::new_v4().into_bytes(),
        }))
    }

    /// O estado do nó (o `on_change` do [`super::Node`]). Só serve em
    /// `Running`, e só depois de ligar a lista ao `StableNodeID` dele: um nó
    /// novo exige pareamento novo (decisão 8). Gravação que falha = não serve.
    pub fn set_node(&self, state: &NodeState) {
        let me = match state {
            NodeState::Running { me } => me
                .stable_node_id
                .as_deref()
                .filter(|id| self.cfg.pairings.bind_node(id).is_ok())
                .map(|_| me.clone()),
            _ => None,
        };
        *lock(&self.me) = me;
    }

    /// O que o [`super::Node`] chama a cada conexão que chega.
    pub fn handler(self: &Arc<Self>) -> super::Incoming {
        let gate = self.clone();
        Arc::new(move |peer, fd| {
            let _ = gate.incoming(peer, fd);
        })
    }

    /// Confere e, se passar, atende numa thread própria. Roda na thread que
    /// lê o canal do auxiliar: só o que é barato e sem bloqueio fica aqui.
    pub fn incoming(
        self: &Arc<Self>,
        peer: PeerInfo,
        fd: OwnedFd,
    ) -> Result<JoinHandle<End>, Refused> {
        let lim = &self.cfg.limits;
        let me = lock(&self.me).clone().ok_or(Refused::NotServing)?;
        let peer = check_peer(&me, &peer).map_err(Refused::Peer)?;
        if !self.rate.take(peer.stable_node_id(), Instant::now()) {
            return Err(Refused::Rate);
        }
        let total = Slot::take(&self.total, lim.max_total).ok_or(Refused::Busy)?;
        let handshaking =
            Slot::take(&self.handshaking, lim.max_handshaking).ok_or(Refused::Busy)?;
        let stream = UnixStream::from(fd);
        let gate = self.clone();
        std::thread::Builder::new()
            .name("tailnet-gate".into())
            .spawn(move || {
                let _total = total;
                gate.serve(&me, &peer, stream, handshaking)
            })
            .map_err(|_| Refused::Busy)
    }

    fn serve(
        &self,
        me: &SelfInfo,
        peer: &VerifiedPeer,
        mut stream: UnixStream,
        handshaking: Slot,
    ) -> End {
        let lim = &self.cfg.limits;
        let Some(my_id) = me.stable_node_id.as_deref() else {
            return End::Handshake(noise::Error::BadBinding);
        };
        let b = Binding {
            initiator: peer.stable_node_id(),
            responder: my_id,
        };
        let accepted = {
            let mut io = Until {
                conn: &mut stream,
                deadline: Instant::now() + lim.handshake_timeout,
            };
            noise::accept(&self.cfg.key, &b, &mut io, |k| {
                self.cfg.pairings.authorize(k, peer)
            })
        };
        drop(handshaking);
        let (transport, key) = match accepted {
            Ok(x) => x,
            Err(e) => return End::Handshake(e),
        };
        let Ok(closer) = stream.try_clone() else {
            return End::Dropped;
        };
        let live = match self
            .cfg
            .pairings
            .admit(&key, peer, lim.max_per_device, move || {
                let _ = closer.shutdown(Shutdown::Both);
            }) {
            Ok(l) => l,
            Err(e) => return End::Admit(e),
        };
        let end = self.bridge(stream, transport);
        if live.revoked() {
            End::Revoked
        } else {
            end
        }
    }

    fn bridge(&self, stream: UnixStream, transport: Transport) -> End {
        let lim = &self.cfg.limits;
        let (Ok(rx_io), Ok(tx_io), Ok(peer_closer)) =
            (stream.try_clone(), stream.try_clone(), stream.try_clone())
        else {
            return End::Dropped;
        };
        let _ = stream.set_write_timeout(Some(lim.write_timeout));
        let (rx, tx) = transport.split(rx_io, tx_io);
        let mut from_peer = NoiseRead::new(rx);
        let to_peer = Arc::new(Mutex::new(NoiseWrite(tx)));

        let _ = stream.set_read_timeout(Some(lim.hello_timeout));
        let hello = match read_frame_within::<Request>(&mut from_peer, lim.max_header, lim.max_body)
        {
            Ok(Some(f)) if matches!(f.header, Request::Hello { .. }) && f.body.is_empty() => f,
            _ => {
                let _ = stream.shutdown(Shutdown::Both);
                return End::Hello;
            }
        };
        let _ = stream.set_read_timeout(None);

        let Ok(daemon) = (self.cfg.daemon)() else {
            let _ = stream.shutdown(Shutdown::Both);
            return End::Daemon;
        };
        let (Ok(daemon_in), Ok(mut daemon_out)) = (daemon.try_clone(), daemon.try_clone()) else {
            let _ = stream.shutdown(Shutdown::Both);
            return End::Daemon;
        };
        if write_frame(&mut daemon_out, &hello).is_err() {
            let _ = stream.shutdown(Shutdown::Both);
            return End::Daemon;
        }

        let pending = Arc::new(Pending::default());
        let replies = {
            let (known, pending, to_peer, salt) = (
                self.known.clone(),
                pending.clone(),
                to_peer.clone(),
                self.salt,
            );
            std::thread::Builder::new()
                .name("tailnet-gate-replies".into())
                .spawn(move || {
                    let mut input = BufReader::new(daemon_in);
                    while let Ok(Some(f)) = read_frame::<Reply>(&mut input) {
                        let Some(f) = filter::reply(f, &known, &pending, |p| mask(&salt, p)) else {
                            continue;
                        };
                        if write_frame(&mut *lock(&to_peer), &f).is_err() {
                            break;
                        }
                    }
                    let _ = peer_closer.shutdown(Shutdown::Both);
                })
        };
        let Ok(replies) = replies else {
            let _ = daemon.shutdown(Shutdown::Both);
            let _ = stream.shutdown(Shutdown::Both);
            return End::Dropped;
        };

        while let Ok(Some(frame)) =
            read_frame_within::<Request>(&mut from_peer, lim.max_header, lim.max_body)
        {
            let sent = match filter::request(frame, &self.known, &pending) {
                Verdict::Forward(f) => write_frame(&mut daemon_out, &f),
                Verdict::Refuse(r) => write_frame(&mut *lock(&to_peer), &r),
                Verdict::Open(s) => match self.open(&s) {
                    Some(req) => write_frame(&mut daemon_out, &Frame::new(req)),
                    None => {
                        pending.take(s.seq);
                        let r = Reply::Error {
                            seq: s.seq,
                            message: SPAWN_REFUSED.into(),
                        };
                        write_frame(&mut *lock(&to_peer), &Frame::new(r))
                    }
                },
                Verdict::Close => break,
            };
            if sent.is_err() {
                break;
            }
        }
        let _ = daemon.shutdown(Shutdown::Both);
        let _ = stream.shutdown(Shutdown::Both);
        let _ = replies.join();
        End::Dropped
    }

    /// O spawn da sessão nova, todo deste lado. `None`: sem guarda-corpo (ou
    /// conta fora do formato), não há sessão; o motivo não vai ao par (tem
    /// caminho local).
    fn open(&self, s: &NewSession) -> Option<Request> {
        let dir = (self.cfg.hooks)().ok()?;
        let spawn = guarded_spawn(&self.cfg.account, s.id, false, Vec::new(), |base| {
            let mut env: HashMap<String, String> = base.into_iter().collect();
            crate::agent::git_hooks::with_hooks(&mut env, &dir);
            let mut env: Vec<_> = env.into_iter().collect();
            env.sort();
            Some(env)
        })
        .ok()?;
        Some(Request::Spawn {
            seq: s.seq,
            id: s.id,
            argv: spawn.argv,
            env: spawn.env,
            cwd: spawn.cwd,
            cols: s.cols,
            rows: s.rows,
            meta: None,
            sweep: Sweep::Never,
            label: s.label.clone(),
        })
    }
}

/// O pid do daemon como o par o vê: igual para o mesmo pid neste portão,
/// sem dizer qual é.
fn mask(salt: &[u8; 16], pid: u32) -> u32 {
    let h = Sha256::new()
        .chain_update(salt)
        .chain_update(pid.to_be_bytes())
        .finalize();
    u32::from_be_bytes([h[0], h[1], h[2], h[3]])
}

/// As mensagens do Noise como um fluxo de bytes (os quadros do daemon
/// passam de 64 KiB). `Closed` vira EOF: no meio de um quadro do daemon, o
/// `read_frame` o recusa.
pub struct NoiseRead<R> {
    rx: Receiver<R>,
    buf: Vec<u8>,
    pos: usize,
}

impl<R: Read> NoiseRead<R> {
    pub fn new(rx: Receiver<R>) -> NoiseRead<R> {
        NoiseRead {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl<R: Read> Read for NoiseRead<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(m) => {
                    self.buf = m;
                    self.pos = 0;
                }
                Err(noise::Error::Closed) => return Ok(0),
                Err(noise::Error::Io(kind)) => return Err(kind.into()),
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e)),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// O outro lado do [`NoiseRead`]: cada escrita vira uma ou mais mensagens.
pub struct NoiseWrite<W>(pub Sender<W>);

impl<W: Write> Write for NoiseWrite<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for chunk in buf.chunks(MAX_PLAINTEXT) {
            self.0.send(chunk).map_err(|e| match e {
                noise::Error::Io(kind) => io::Error::from(kind),
                e => io::Error::new(io::ErrorKind::BrokenPipe, e),
            })?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
