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

use super::host::{Host, Outbox, SpawnError, SpawnSpec};
use super::protocol::{read_frame, write_frame, Frame, Reply, Request, PROTOCOL_VERSION};

/// Quadros na fila de uma conexão. Cheia, o PTY que manda saída para ela
/// espera (ver `host::pump`): o teto da memória por aba.
const OUTBOX_FRAMES: usize = 1024;
/// O app abre uma conexão de controle e uma de dados por aba (D2).
const MAX_CONNECTIONS: usize = 256;
/// O `hello` tem de chegar logo; depois, a conexão pode ficar quieta.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// De quanto em quanto o laço do `accept` olha se é hora de parar (D6): a
/// parada não depende de alguém conectar pelo nome do socket, que pode ter
/// sido apagado de fora.
const ACCEPT_TICK: Duration = Duration::from_millis(200);
/// Prazo de escrita no socket de uma conexão (D6). O app vivo lê o que
/// chega em milissegundos; parado isso tudo sem andar um byte é cliente que
/// não lê — uma conexão do mesmo usuário que deu `attach` e largou —, e ela
/// cai: senão seguraria a saída do PTY (e a aba do app) para sempre.
const WRITE_STALL: Duration = Duration::from_secs(120);
/// Sem PTY e sem conexão por este tempo, o daemon sai (D6). Com o app aberto
/// a conexão de controle o segura; o que este prazo cobre é a subida (o app
/// sobe o daemon e conecta em milissegundos, e desiste em 3 s) e o vão de um
/// ⌘Q seguido de reabrir. Mais que isso só deixaria um processo à toa: o
/// próximo app sobe outro na hora.
pub const IDLE_EXIT: Duration = Duration::from_secs(10);

pub struct Server {
    host: Arc<Host>,
    next_conn: AtomicU64,
    connections: Arc<AtomicUsize>,
    shutdown: AtomicBool,
    write_stall: Duration,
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
    pub fn new(host: Arc<Host>) -> Arc<Self> {
        Self::with_write_stall(host, WRITE_STALL)
    }

    /// [`Server::new`] com o prazo de escrita na mão (o teste não espera 2 min).
    pub(super) fn with_write_stall(host: Arc<Host>, write_stall: Duration) -> Arc<Self> {
        Arc::new(Server {
            host,
            next_conn: AtomicU64::new(1),
            connections: Arc::new(AtomicUsize::new(0)),
            shutdown: AtomicBool::new(false),
            write_stall,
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
            if stream.set_nonblocking(false).is_err() || !trusted(&stream) {
                continue;
            }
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
                    server.handle(conn, stream);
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
    /// nome) — quem o chamou solta a trava e o socket ao sair. PTY que saiu e ainda está na tabela conta como PTY: a sessão
    /// do Orbit que saiu com o app fechado é religada no boot para o nó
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

    fn handle(&self, conn: u64, stream: UnixStream) {
        let Ok(write_half) = stream.try_clone() else {
            return;
        };
        if write_half
            .set_write_timeout(Some(self.write_stall))
            .is_err()
        {
            return;
        }
        let (outbox, queue) = std::sync::mpsc::sync_channel::<Frame<Reply>>(OUTBOX_FRAMES);
        let writer = std::thread::Builder::new()
            .name(format!("daemon-out-{conn}"))
            .spawn(move || {
                let mut out = BufWriter::new(write_half);
                for frame in queue {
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
        let mut input = std::io::BufReader::new(stream);
        let _ = input.get_ref().set_read_timeout(Some(HELLO_TIMEOUT));
        match read_frame::<Request>(&mut input) {
            Ok(Some(Frame {
                header: Request::Hello { v },
                ..
            })) if v == PROTOCOL_VERSION => {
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
        while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
            if let Some(reply) = self.answer(conn, &outbox, frame) {
                if outbox.send(reply).is_err() {
                    break;
                }
            }
        }
    }

    fn answer(&self, conn: u64, outbox: &Outbox, frame: Frame<Request>) -> Option<Frame<Reply>> {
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
            Request::Kill { seq, id } => done(seq, self.host.kill(id)),
            Request::List { seq } => Frame::new(Reply::Ptys {
                seq,
                ptys: self.host.list(),
            }),
            // A resposta do `attach` entra na fila pelo próprio host, junto
            // com o registro: nada a mandar daqui quando deu certo.
            Request::Attach { seq, id } => match self.host.attach(id, seq, conn, outbox) {
                Ok(()) => return None,
                Err(message) => Frame::new(Reply::Error { seq, message }),
            },
            Request::Detach { seq, id } => {
                self.host.detach(id, conn);
                Frame::new(Reply::Ok { seq })
            }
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

fn trusted(stream: &UnixStream) -> bool {
    crate::hook_ipc::peercred::peer_cred(stream).is_some_and(|cred| {
        crate::hook_ipc::peercred::is_trusted_peer(&cred, unsafe { libc::getuid() })
    })
}
