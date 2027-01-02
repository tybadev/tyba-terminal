//! O laço do daemon: aceita conexões do MESMO usuário (peer cred do kernel,
//! nunca o que o pedido diz), exige o `hello` com a versão do protocolo e
//! atende os pedidos. Cada conexão tem uma fila de saída e uma thread que a
//! escreve no socket: respostas e eventos saem na ordem em que entraram.

use std::io::BufWriter;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::host::{Host, Outbox, RelayAnswer, SpawnError, SpawnSpec};
use super::protocol::{
    read_frame, read_frame_sized, write_frame, Frame, Reply, Request, MAX_AGENT_EVENT_BYTES,
    MAX_RELAY_HEADER_BYTES, PROTOCOL_VERSION,
};
use super::registry_host::{RegistryHost, RegistrySetup};

/// Quadros na fila de uma conexão. Cheia, o PTY que manda saída para ela
/// espera (ver `host::pump`): o teto da memória por aba.
const OUTBOX_FRAMES: usize = 1024;
/// Bytes à espera na fila de uma conexão. Passou, a conexão cai: o teto de
/// quadros sozinho deixaria 1024 anéis de 1 MiB (ou snapshots de 4 MiB)
/// esperando um cliente que não lê.
const OUTBOX_BYTES: usize = 16 * 1024 * 1024;
/// O app abre uma conexão de controle e uma de dados por aba (D2).
pub const MAX_CONNECTIONS: usize = 256;
/// O primeiro quadro (`hello` ou `AgentEvent`) tem de chegar INTEIRO neste
/// prazo, contado uma vez desde a conexão (não por leitura: quem goteja um
/// byte de cada vez não segura a vaga); depois do `hello`, a conexão pode
/// ficar quieta. O `AgentEvent` (v8) fecha com a resposta: uma rajada de
/// hooks ocupa cada vaga das [`MAX_CONNECTIONS`] por milissegundos, e um
/// hook travado, por no máximo isto.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// De quanto em quanto o laço do `accept` olha se é hora de parar (D6): a
/// parada não depende de alguém conectar pelo nome do socket, que pode ter
/// sido apagado de fora.
const ACCEPT_TICK: Duration = Duration::from_millis(200);
/// Sem PTY e sem conexão por este tempo, o daemon sai (D6). Com o app aberto
/// a conexão de controle o segura; o que este prazo cobre é a subida (o app
/// sobe o daemon e conecta em milissegundos, e desiste em 3 s) e o vão de um
/// ⌘Q seguido de reabrir. Mais que isso só deixaria um processo à toa: o
/// próximo app sobe outro na hora.
pub const IDLE_EXIT: Duration = Duration::from_secs(10);

pub struct Server {
    host: Arc<Host>,
    /// O registro de sessões (v9). Não conta para a ociosidade: o arquivo
    /// fica no disco e o próximo daemon o reabre.
    registry: RegistryHost,
    next_conn: AtomicU64,
    connections: Arc<AtomicUsize>,
    shutdown: AtomicBool,
    /// A admissão de uma conexão e a decisão de sair por ociosidade, uma de
    /// cada vez: nenhuma conexão entra entre "ninguém ligado" e a parada, e
    /// por isso nenhum PTY nasce num daemon que já decidiu sair.
    gate: Mutex<()>,
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Server {
    /// Sem registro: os pedidos de registro são recusados.
    pub fn new(host: Arc<Host>) -> Arc<Self> {
        Self::with_registry(host, None)
    }

    pub fn with_registry(host: Arc<Host>, registry: Option<RegistrySetup>) -> Arc<Self> {
        Arc::new(Server {
            host,
            registry: RegistryHost::new(registry),
            next_conn: AtomicU64::new(1),
            connections: Arc::new(AtomicUsize::new(0)),
            shutdown: AtomicBool::new(false),
            gate: Mutex::new(()),
        })
    }

    /// Atende até `stop`. Não remove o nome do socket ao sair (ver `endpoint`).
    pub fn serve(self: &Arc<Self>, listener: &UnixListener) {
        // Sem bloquear no `accept`: o laço vê a parada a cada `ACCEPT_TICK`.
        let _ = listener.set_nonblocking(true);
        while !self.shutdown.load(Ordering::SeqCst) {
            if !readable(listener, ACCEPT_TICK) {
                continue;
            }
            let accepted = listener.accept();
            let gate = self.gate.lock();
            if self.shutdown.load(Ordering::SeqCst) {
                break;
            }
            let stream = match accepted {
                Ok((stream, _)) => stream,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(_) => {
                    drop(gate);
                    // Sem fd livre o `accept` falha na hora: sem a pausa, o
                    // laço giraria a CPU inteira até sobrar um.
                    std::thread::sleep(ACCEPT_BACKOFF);
                    continue;
                }
            };
            // No macOS a conexão aceita herda o `O_NONBLOCK` do listener.
            if stream.set_nonblocking(false).is_err() {
                continue;
            }
            let Some(peer) = trusted(&stream) else {
                continue;
            };
            let guard = ConnGuard(Arc::clone(&self.connections));
            if self.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                continue;
            }
            drop(gate);
            let conn = self.next_conn.fetch_add(1, Ordering::SeqCst);
            let server = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name(format!("daemon-conn-{conn}"))
                .spawn(move || {
                    let _guard = guard;
                    server.handle(conn, peer, stream);
                    server.registry.unwatch(conn);
                    server.host.drop_connection(conn);
                });
        }
    }

    /// Para o laço (para testes e para o encerramento). Acorda o `accept` na
    /// hora com uma conexão própria, que é recusada logo depois.
    pub fn stop(&self, socket: &std::path::Path) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(socket);
    }

    /// Sai sozinho (D6): sem PTY e sem conexão por `grace` seguidos, para o
    /// laço do [`Server::serve`] (que vê a parada sozinho, sem conexão pelo
    /// nome) — quem o chamou solta a trava e o socket ao sair. PTY que saiu
    /// e ainda está na tabela conta como PTY: a sessão do Orbit que saiu com
    /// o app fechado é religada no boot para o nó
    /// fechar pela saída (#485). A aba da grade que saiu não fica: o app a
    /// tira com `Kill` no ⌘Q ou no boot.
    pub fn exit_when_idle(self: &Arc<Self>, grace: Duration) {
        let server = Arc::clone(self);
        let tick = (grace / 10).max(Duration::from_millis(10));
        let _ = std::thread::Builder::new()
            .name("daemon-idle".into())
            .spawn(move || {
                let mut idle_since: Option<Instant> = None;
                while !server.shutdown.load(Ordering::SeqCst) {
                    std::thread::sleep(tick);
                    if !server.idle() {
                        idle_since = None;
                        continue;
                    }
                    if idle_since.get_or_insert_with(Instant::now).elapsed() < grace {
                        continue;
                    }
                    if server.close_if_idle() {
                        return;
                    }
                    idle_since = None;
                }
            });
    }

    fn idle(&self) -> bool {
        self.connections.load(Ordering::SeqCst) == 0 && self.host.is_empty()
    }

    /// Confere de novo sob o portão da admissão e, ocioso, para de aceitar.
    fn close_if_idle(&self) -> bool {
        let _gate = self.gate.lock();
        if !self.idle() {
            return false;
        }
        self.shutdown.store(true, Ordering::SeqCst);
        true
    }

    /// `peer`: o pid de quem conectou, do kernel.
    fn handle(&self, conn: u64, peer: u32, stream: UnixStream) {
        let Ok(write_half) = stream.try_clone() else {
            return;
        };
        let Ok(cut_half) = stream.try_clone() else {
            return;
        };
        // Quem derruba a conexão por excesso de bytes na fila: vale enquanto
        // esta conexão é atendida (o `Weak` não segura o socket aberto).
        let cut_half = Arc::new(cut_half);
        let cut_weak = Arc::downgrade(&cut_half);
        let queued = Arc::new(AtomicUsize::new(0));
        let (tx, queue) = std::sync::mpsc::sync_channel::<Frame<Reply>>(OUTBOX_FRAMES);
        let outbox = Outbox::new(
            tx,
            Arc::clone(&queued),
            OUTBOX_BYTES,
            Arc::new(move || {
                if let Some(stream) = cut_weak.upgrade() {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            }),
        );
        let writer = std::thread::Builder::new()
            .name(format!("daemon-out-{conn}"))
            .spawn(move || {
                let mut out = BufWriter::new(write_half);
                for frame in queue {
                    queued.fetch_sub(super::host::queued_bytes(&frame), Ordering::SeqCst);
                    if write_frame(&mut out, &frame).is_err() {
                        break;
                    }
                }
                let _ = out
                    .into_inner()
                    .map(|s| s.shutdown(std::net::Shutdown::Both));
            });
        if writer.is_err() {
            return;
        }
        let Ok(timer) = stream.try_clone() else {
            return;
        };
        let mut input = std::io::BufReader::new(stream);
        // O primeiro quadro é o `Hello`, o `AgentEvent` ou o `Relay`: todos
        // pequenos, e o teto vale antes de ler — o do maior (`Relay`) na
        // leitura, e o de cada um logo depois (o `AgentEvent` acima do dele
        // fecha sem resposta, como antes do `Relay`).
        let first = read_frame_sized::<Request>(
            &mut Deadline {
                inner: &mut input,
                stream: &timer,
                until: Instant::now() + HELLO_TIMEOUT,
            },
            MAX_RELAY_HEADER_BYTES,
            0,
        );
        drop(timer);
        let first = match first {
            Ok(Some((frame, len)))
                if len > MAX_AGENT_EVENT_BYTES
                    && !matches!(frame.header, Request::Relay { .. }) =>
            {
                return
            }
            Ok(Some((frame, _))) => Ok(Some(frame)),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        match first {
            Ok(Some(Frame {
                header: Request::Relay { v, token, argv },
                ..
            })) if v == PROTOCOL_VERSION => {
                // O pid é o do kernel no `connect`; o PTY sai do token.
                let peer = crate::peercred::peer_cred(input.get_ref()).map(|cred| cred.pid);
                let caller = input.get_ref();
                let alive = || !hung_up(caller);
                let frame = match self.host.relay(peer, &token.0, argv, &alive) {
                    Ok(RelayAnswer {
                        code,
                        stderr,
                        stdout,
                    }) => Frame::with_body(Reply::Relayed { code, stderr }, stdout),
                    Err(message) => Frame::new(Reply::Error { seq: 0, message }),
                };
                let _ = outbox.send(frame);
                return;
            }
            Ok(Some(Frame {
                header: Request::AgentEvent { v, event },
                ..
            })) if v == PROTOCOL_VERSION => {
                // O pid é o do kernel no `connect`, nunca o do pedido.
                let peer = crate::peercred::peer_cred(input.get_ref()).map(|cred| cred.pid);
                let reply = match self.host.agent_event(peer, event) {
                    Ok(()) => Reply::Ok { seq: 0 },
                    Err(message) => Reply::Error { seq: 0, message },
                };
                let _ = outbox.send(Frame::new(reply));
                return;
            }
            Ok(Some(Frame {
                header: Request::Hello { v },
                ..
            })) if v == PROTOCOL_VERSION => {
                self.host.connected(conn, peer);
                let _ = outbox.send(Frame::new(Reply::HelloOk {
                    v: PROTOCOL_VERSION,
                    pid: std::process::id(),
                }));
            }
            Ok(Some(_)) => {
                let _ = outbox.send(Frame::new(Reply::Error {
                    seq: 0,
                    message: format!("protocolo do daemon é a versão {PROTOCOL_VERSION}"),
                }));
                return;
            }
            _ => return,
        }
        let _ = input.get_ref().set_read_timeout(None);
        // Quadro inválido ou fim do fluxo: a conexão acaba. Os PTYs seguem.
        // Pelo `poll` antes do `recv`: o `shutdown` do cliente que coincide
        // com a entrada na leitura não deixa esta thread (e a vaga da
        // conexão) presa no macOS enquanto ele não fechar o fd (ver `woken`).
        while let Ok(Some(frame)) = read_frame::<Request>(&mut crate::woken::WokenRead(&mut input))
        {
            if let Some(reply) = self.answer(conn, peer, &outbox, frame) {
                if outbox.send(reply).is_err() {
                    break;
                }
            }
        }
    }

    fn answer(
        &self,
        conn: u64,
        peer: u32,
        outbox: &Outbox,
        frame: Frame<Request>,
    ) -> Option<Frame<Reply>> {
        // O shell reserva de outro app: a mesma resposta de um id que não há.
        if let Some((seq, id)) = target(&frame.header) {
            if !self.host.reachable(id, peer) {
                let message = super::host::not_found(id);
                return Some(Frame::new(Reply::Error { seq, message }));
            }
        }
        let done = |seq: u64, result: Result<(), String>| {
            Frame::new(match result {
                Ok(()) => Reply::Ok { seq },
                Err(message) => Reply::Error { seq, message },
            })
        };
        Some(match frame.header {
            Request::Hello { .. } => Frame::new(Reply::Error {
                seq: 0,
                message: "hello repetido".into(),
            }),
            Request::AgentEvent { .. } => Frame::new(Reply::Error {
                seq: 0,
                message: "agent_event só como primeiro quadro, numa conexão própria".into(),
            }),
            Request::Relay { .. } => Frame::new(Reply::Error {
                seq: 0,
                message: "relay só como primeiro quadro, numa conexão própria".into(),
            }),
            Request::RelayReply {
                seq,
                rid,
                code,
                stderr,
            } => done(
                seq,
                self.host.relay_reply(
                    conn,
                    &rid,
                    RelayAnswer {
                        code,
                        stderr,
                        stdout: frame.body,
                    },
                ),
            ),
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
                relay,
            } => Frame::new(
                match self.host.spawn(SpawnSpec {
                    id,
                    argv,
                    env,
                    cwd,
                    cols,
                    rows,
                    meta,
                    sweep,
                    label,
                    relay,
                    creator: peer,
                }) {
                    Ok(pid) => Reply::Spawned { seq, pid },
                    Err(SpawnError::Refused(message)) => Reply::Error { seq, message },
                    Err(SpawnError::Aborted(message)) => Reply::SpawnAborted { seq, message },
                },
            ),
            Request::Write { seq, id } => done(seq, self.host.write(id, &frame.body)),
            Request::Resize {
                seq,
                id,
                cols,
                rows,
            } => done(seq, self.host.resize(id, cols, rows)),
            Request::Label { seq, id, label } => done(seq, self.host.set_label(id, label)),
            Request::Kill { seq, id } => done(seq, self.host.kill(id)),
            Request::List { seq } => Frame::new(Reply::Ptys {
                seq,
                ptys: self.host.list(),
            }),
            // A resposta do `attach` entra na fila pelo próprio host, junto
            // com o registro: nada a mandar daqui quando deu certo.
            Request::Attach { seq, id, relay } => {
                let attached = if relay {
                    self.host.attach_relay(id, seq, conn, outbox)
                } else {
                    self.host.attach(id, seq, conn, outbox, false)
                };
                match attached {
                    Ok(()) => return None,
                    Err(message) => Frame::new(Reply::Error { seq, message }),
                }
            }
            Request::Observe { seq, id } => match self.host.attach(id, seq, conn, outbox, true) {
                Ok(()) => return None,
                Err(message) => Frame::new(Reply::Error { seq, message }),
            },
            Request::Detach { seq, id, processed } => {
                self.host.detach(id, conn, processed);
                Frame::new(Reply::Ok { seq })
            }
            Request::RegistryGet { seq } => match self.registry.get() {
                Ok((version, body)) => Frame::with_body(Reply::Registry { seq, version }, body),
                Err(message) => Frame::new(Reply::Error { seq, message }),
            },
            Request::RegistryChange {
                seq,
                change,
                expect,
            } => Frame::new(match self.registry.change(change, expect) {
                Ok((version, outcome)) => Reply::RegistryChanged {
                    seq,
                    version,
                    outcome,
                },
                Err(message) => Reply::Error { seq, message },
            }),
            Request::RegistryReplace {
                seq,
                expect,
                migrate,
            } => Frame::new(match self.registry.replace(&frame.body, expect, migrate) {
                Ok(version) => Reply::RegistryChanged {
                    seq,
                    version,
                    outcome: tyba_registry::Outcome::Done,
                },
                Err(message) => Reply::Error { seq, message },
            }),
            // O `Ok` sai pelo próprio registro, antes da inscrição.
            Request::RegistryWatch { seq } => match self.registry.watch(conn, seq, outbox) {
                Ok(()) => return None,
                Err(message) => Frame::new(Reply::Error { seq, message }),
            },
            Request::Query { seq, id } => Frame::new(match self.host.query(id) {
                Ok((foreground_group, line_echo)) => Reply::State {
                    seq,
                    foreground_group,
                    line_echo,
                },
                Err(message) => Reply::Error { seq, message },
            }),
        })
    }
}

/// Leitura com prazo TOTAL: antes de cada `read`, o tempo de espera do
/// socket vira o que resta até `until` (o `SO_RCVTIMEO` é do socket, e vale
/// na cópia `stream` do fd que o `inner` lê).
struct Deadline<'a, R> {
    inner: &'a mut R,
    stream: &'a UnixStream,
    until: Instant,
}

impl<R: std::io::Read> std::io::Read for Deadline<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.inner.read(buf)
    }
}

/// O listener tem conexão esperando, em até `wait`.
fn readable(listener: &UnixListener, wait: Duration) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut fd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = libc::c_int::try_from(wait.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: um `pollfd` válido, do listener vivo durante a chamada.
    unsafe { libc::poll(&mut fd, 1, ms) > 0 }
}

/// O outro lado fechou (ou o socket deu erro): `poll` sem esperar e, se há
/// o que ler, uma espiada de um byte — 0 é o fim do fluxo. Byte de verdade
/// (quem manda mais que o `Relay`) não conta como queda.
fn hung_up(stream: &UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: um `pollfd` válido, do socket vivo durante a chamada.
    if unsafe { libc::poll(&mut fd, 1, 0) } <= 0 {
        return false;
    }
    if fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return true;
    }
    let mut byte = 0u8;
    // SAFETY: um byte de buffer válido; `MSG_PEEK` não consome.
    let n = unsafe {
        libc::recv(
            fd.fd,
            &mut byte as *mut u8 as *mut libc::c_void,
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    n == 0
}

/// O pid de quem conectou, se é do mesmo usuário.
fn trusted(stream: &UnixStream) -> Option<u32> {
    crate::peercred::peer_cred(stream)
        .filter(|cred| crate::peercred::is_trusted_peer(cred, unsafe { libc::getuid() }))
        .map(|cred| cred.pid)
}

/// O PTY que o pedido toca, e o `seq` dele. O `Spawn` cria, não toca.
fn target(request: &Request) -> Option<(u64, uuid::Uuid)> {
    match request {
        Request::Label { seq, id, .. }
        | Request::Write { seq, id }
        | Request::Resize { seq, id, .. }
        | Request::Kill { seq, id }
        | Request::Attach { seq, id, .. }
        | Request::Observe { seq, id }
        | Request::Detach { seq, id, .. }
        | Request::Query { seq, id } => Some((*seq, *id)),
        _ => None,
    }
}
