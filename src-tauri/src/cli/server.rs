//! O socket de controle da CLI (`tyba ls`, `tyba capture`), irmão do canal
//! shim↔core (`hook_ipc::channel`): mesma pasta privada por usuário, mesma
//! disciplina — pasta 0700, socket 0600, peer cred do kernel conferido em
//! toda conexão, leitura com teto de bytes e de tempo. Um pedido por conexão,
//! uma linha JSON de ida e uma de volta.
//!
//! Exceção ao "um pedido, uma resposta": `events` deixa a conexão aberta e
//! o core empurra quadros por ela ([`super::events`]), depois da MESMA
//! checagem de peer cred.

use std::io::{BufRead, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use super::{ControlRequest, ControlResponse};
use crate::layout::LayoutState;
use crate::session::Session;

/// O segundo argumento diz se o cliente ainda está do outro lado: o
/// `run --wait` pergunta enquanto espera, e desiste quando ninguém mais lê
/// (sem isso, 16 clientes mortos prenderiam todas as vagas).
pub type ControlHandler =
    Arc<dyn Fn(ControlRequest, &dyn Fn() -> bool) -> ControlResponse + Send + Sync>;

/// De onde o `tyba events` lê: o hub que junta as mudanças e o estado de
/// agora (layout e sessões), lido na hora em que alguém assina.
#[derive(Clone)]
pub struct EventsFeed {
    pub hub: Arc<super::events::Hub>,
    /// `(geração do layout, layout, sessões)`, lidos agora.
    pub state: Arc<dyn Fn() -> (u64, LayoutState, Vec<Session>) + Send + Sync>,
    /// `tyba events -S` (S6b): os eventos de um aparelho pareado. `None`:
    /// recusado.
    pub remote: Option<RemoteEvents>,
}

/// Os eventos de outro aparelho (`server`): manda cada quadro por `emit`
/// (o primeiro é o `snapshot`; `false` = o cliente sumiu) enquanto `alive`.
/// Falha antes do primeiro quadro: a resposta de erro.
pub type RemoteEvents = Arc<
    dyn Fn(
            &str,
            &mut dyn FnMut(super::events::Pending) -> bool,
            &dyn Fn() -> bool,
        ) -> Result<(), ControlResponse>
        + Send
        + Sync,
>;

/// Quanto o core espera um cliente de `events` ler um quadro; parado mais
/// que isso, a conexão cai (a fila dele já é limitada).
const EVENTS_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// De quanto em quanto tempo a conexão de `events` confere se o cliente
/// ainda está lá e se o app está fechando.
const EVENTS_TICK: Duration = Duration::from_millis(500);

const MAX_INFLIGHT: usize = 16;
/// Um pedido é uma linha minúscula (`{"v":1,"op":"capture",…}`).
const MAX_REQUEST_BYTES: u64 = 16 * 1024;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(2);

struct InflightGuard(Arc<AtomicUsize>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct ControlServer {
    socket_path: PathBuf,
    /// `(dev, ino)` do arquivo de socket que ESTE servidor criou: o `stop`
    /// só apaga o path enquanto ele ainda for este arquivo.
    socket_id: Option<(u64, u64)>,
    shutdown: Arc<AtomicBool>,
    /// Ponta que acorda a accept-thread (`accept_loop::wake`).
    wake: Option<UnixStream>,
    accept_handle: Option<JoinHandle<()>>,
}

impl ControlServer {
    /// Liga sob uma pasta PRIVADA (0700, do usuário — criada ou conferida
    /// aqui) e põe 0600 no próprio socket.
    pub fn bind(socket_path: &Path, handler: ControlHandler) -> std::io::Result<ControlServer> {
        Self::bind_with_events(socket_path, handler, None)
    }

    /// O mesmo, com o `tyba events` ligado. Sem `events`, o pedido é recusado.
    pub fn bind_with_events(
        socket_path: &Path,
        handler: ControlHandler,
        events: Option<EventsFeed>,
    ) -> std::io::Result<ControlServer> {
        use std::os::unix::fs::PermissionsExt;

        let parent = socket_path.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "socket de controle sem diretório pai",
            )
        })?;
        crate::session::create_private_dir(parent)?;
        crate::session::verify_private_dir(parent)?;
        if socket_path.exists() {
            let _ = std::fs::remove_file(socket_path);
        }
        let listener = UnixListener::bind(socket_path)?;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let socket_id = crate::accept_loop::socket_id(socket_path);
        let (wake, wake_rx) = UnixStream::pair()?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_shutdown = shutdown.clone();
        let inflight = Arc::new(AtomicUsize::new(0));
        let accept_handle = std::thread::spawn(move || {
            let incoming = crate::accept_loop::Incoming {
                listener,
                wake: wake_rx,
            };
            crate::accept_loop::serve(incoming, &accept_shutdown, |stream| {
                dispatch(stream, &handler, &events, &inflight, &accept_shutdown)
            });
        });
        Ok(ControlServer {
            socket_path: socket_path.to_path_buf(),
            socket_id,
            shutdown,
            wake: Some(wake),
            accept_handle: Some(accept_handle),
        })
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Como o `HookServer::stop`: o aviso não passa pelo path (um
        // `connect` nele falhava com o arquivo apagado, ou acordava o
        // servidor que religou no mesmo path, e o `join` ficava preso), e o
        // arquivo só sai se ainda for o deste servidor.
        if let Some(id) = self.socket_id.take() {
            if crate::accept_loop::socket_id(&self.socket_path) == Some(id) {
                let _ = std::fs::remove_file(&self.socket_path);
            }
        }
        if let Some(wake) = self.wake.take() {
            crate::accept_loop::wake(wake);
        }
        if let Some(handle) = self.accept_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn dispatch(
    stream: UnixStream,
    handler: &ControlHandler,
    events: &Option<EventsFeed>,
    inflight: &Arc<AtomicUsize>,
    shutdown: &Arc<AtomicBool>,
) {
    let guard = InflightGuard(inflight.clone());
    if inflight.fetch_add(1, Ordering::SeqCst) >= MAX_INFLIGHT {
        return;
    }
    let handler = handler.clone();
    let events = events.clone();
    let shutdown = shutdown.clone();
    std::thread::spawn(move || {
        let _guard = guard;
        serve(stream, &handler, events.as_ref(), &shutdown);
    });
}

/// O cliente fechou? `recv` com `MSG_PEEK | MSG_DONTWAIT`: 0 é fim de
/// conexão; nada para ler (`EAGAIN`) é cliente vivo esperando.
fn client_connected(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = 0u8;
    let n = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    match n {
        0 => false,
        n if n > 0 => true,
        _ => matches!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ),
    }
}

fn serve(
    stream: UnixStream,
    handler: &ControlHandler,
    events: Option<&EventsFeed>,
    shutdown: &AtomicBool,
) {
    // Quem conectou tem de ser do MESMO usuário, pelo kernel — nunca pelo
    // que o pedido diz. Sem leitura de peer cred, recusa (fail closed).
    let trusted = crate::hook_ipc::peercred::peer_cred(&stream).is_some_and(|cred| {
        crate::hook_ipc::peercred::is_trusted_peer(&cred, unsafe { libc::getuid() })
    });
    if !trusted {
        return;
    }
    let _ = stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = std::io::BufReader::new(read_half.take(MAX_REQUEST_BYTES));
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => return,
        Ok(_) => {}
    }
    let response = match serde_json::from_str::<ControlRequest>(line.trim_end()) {
        Ok(request) if request.v == super::PROTOCOL_VERSION && request.op == "events" => {
            // Com `-S`, nunca o hub daqui: os eventos do aparelho ou a recusa.
            match (events, request.server.as_deref()) {
                (
                    Some(EventsFeed {
                        remote: Some(remote),
                        ..
                    }),
                    Some(server),
                ) => return stream_remote_events(stream, remote, server, shutdown),
                (_, Some(_)) => ControlResponse::error(
                    super::EXIT_FAILURE,
                    "this TYBA does not send events from other devices",
                ),
                (Some(feed), None) => return stream_events(stream, feed, shutdown),
                (None, None) => {
                    ControlResponse::error(super::EXIT_FAILURE, "this TYBA does not send events")
                }
            }
        }
        Ok(request) if request.v == super::PROTOCOL_VERSION => {
            handler(request, &|| client_connected(&stream))
        }
        Ok(_) => ControlResponse::error(super::EXIT_FAILURE, "protocol version mismatch"),
        Err(_) => ControlResponse::error(super::EXIT_USAGE, "invalid request"),
    };
    let Ok(mut payload) = serde_json::to_vec(&response) else {
        return;
    };
    payload.push(b'\n');
    let mut writer = stream;
    let _ = writer.write_all(&payload);
    let _ = writer.flush();
}

fn write_line(mut stream: &UnixStream, line: &str) -> std::io::Result<()> {
    let mut payload = Vec::with_capacity(line.len() + 1);
    payload.extend_from_slice(line.as_bytes());
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()
}

/// `tyba events -S` (S6b): os quadros que o aparelho dá, numerados aqui
/// como os locais (`seq` sem buraco, o `snapshot` é o 0). Para quando o
/// cliente some, a escrita trava ou o app fecha (avisa com `closed`/
/// `shutdown`).
fn stream_remote_events(
    stream: UnixStream,
    remote: &RemoteEvents,
    server: &str,
    shutdown: &AtomicBool,
) {
    let _ = stream.set_write_timeout(Some(EVENTS_WRITE_TIMEOUT));
    let mut next: Option<u64> = None;
    let mut emit = |frame: super::events::Pending| {
        let seq = next.map_or(0, |s| s + 1);
        next = Some(seq);
        write_line(&stream, &frame.line(seq)).is_ok()
    };
    let alive = || !shutdown.load(Ordering::SeqCst) && client_connected(&stream);
    match remote(server, &mut emit, &alive) {
        Err(response) => {
            if let Ok(line) = serde_json::to_string(&response) {
                let _ = write_line(&stream, &line);
            }
        }
        Ok(()) => {
            if shutdown.load(Ordering::SeqCst) {
                if let Some(seq) = next {
                    let _ = write_line(
                        &stream,
                        &format!(
                            r#"{{"type":"closed","seq":{},"payload":{{"reason":"shutdown"}}}}"#,
                            seq + 1
                        ),
                    );
                }
            }
        }
    }
}

/// `tyba events`: o snapshot e depois cada quadro da fila, numerados aqui
/// (`seq` sem buraco). Sai quando o cliente some, a escrita trava, a fila
/// estoura (avisa com `closed`/`backlog`) ou o app fecha (`closed`/
/// `shutdown`). Sai sempre desassinando.
fn stream_events(stream: UnixStream, feed: &EventsFeed, shutdown: &AtomicBool) {
    let (generation, layout, sessions) = (feed.state)();
    let (sub, revision, snapshot) = match feed.hub.subscribe(generation, &layout, sessions) {
        Ok(subscribed) => subscribed,
        Err(message) => {
            let response = ControlResponse::error(super::EXIT_FAILURE, message);
            if let Ok(line) = serde_json::to_string(&response) {
                let _ = write_line(&stream, &line);
            }
            return;
        }
    };
    struct Unsubscribe<'a>(&'a super::events::Hub, &'a Arc<super::events::Subscriber>);
    impl Drop for Unsubscribe<'_> {
        fn drop(&mut self) {
            self.0.unsubscribe(self.1);
        }
    }
    let _unsubscribe = Unsubscribe(&feed.hub, &sub);
    let _ = stream.set_write_timeout(Some(EVENTS_WRITE_TIMEOUT));
    let Ok(payload) = serde_json::to_string(&snapshot) else {
        return;
    };
    let first = super::events::Pending {
        kind: "snapshot",
        revision,
        payload,
    };
    if write_line(&stream, &first.line(0)).is_err() {
        return;
    }
    let mut seq = 0u64;
    let closed = |seq: u64, reason: &str| {
        format!(r#"{{"type":"closed","seq":{seq},"payload":{{"reason":"{reason}"}}}}"#)
    };
    loop {
        let (frames, overflow) = sub.next_batch(EVENTS_TICK);
        for frame in frames {
            seq += 1;
            if write_line(&stream, &frame.line(seq)).is_err() {
                return;
            }
        }
        if overflow {
            let _ = write_line(&stream, &closed(seq + 1, "backlog"));
            return;
        }
        if shutdown.load(Ordering::SeqCst) {
            let _ = write_line(&stream, &closed(seq + 1, "shutdown"));
            return;
        }
        if !client_connected(&stream) {
            return;
        }
    }
}
