//! Tailscale embutido, bloco T2: o ciclo do nó no core. Sobe o `tyba-tailnet`
//! (o cano em Go, `src-tauri/tailnet/`) conferido por hash, fala o protocolo v1
//! com ele e mantém o estado `Off`/`Starting`/`NeedsLogin`/`Running`/`Failed`.
//! Sem tela (T7) e sem portão (T5): toda conexão `incoming` é recusada aqui.
//!
//! Atrás da flag `[experimental] tailnet`, desligada por padrão: sem ela,
//! [`Node::start`] fica em `Off` e não toca em disco nem em processo.
//!
//! Plataformas: Linux e macOS. No Windows o módulo compila e responde
//! `Failed("unsupported")`: o canal é socketpair com `SCM_RIGHTS`, que lá não
//! existe (e o Windows ficou fora do primeiro corte, decisão de 2026-12-10).

pub mod proto;
pub mod state;

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod helper;
#[cfg(unix)]
mod statedir;
#[cfg(all(test, unix))]
mod tests;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub use state::{login_url, NodeState, PeerInfo, SelfInfo};

/// A flag, pelo valor de [`crate::config::schema::KEY_EXPERIMENTAL_TAILNET`].
/// Só `"true"` liga.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("true")
}

/// `tyba-<6 hex>`: não vaza o nome da máquina. Quem chama guarda e reusa (o
/// nó é persistente; trocar o nome a cada subida renomeia o nó).
pub fn random_hostname() -> String {
    format!("tyba-{}", &uuid::Uuid::new_v4().simple().to_string()[..6])
}

#[cfg_attr(not(unix), allow(dead_code))]
pub struct Options {
    /// O valor da flag, já lido por [`enabled`].
    pub enabled: bool,
    /// A pasta de dados privada do app; o nó fica em `<base>/tailnet/node`.
    pub base: PathBuf,
    /// Um rótulo DNS em minúsculas (o auxiliar recusa outro formato).
    pub hostname: String,
}

type OnChange = Arc<dyn Fn(&NodeState) + Send + Sync>;

/// O nó vivo. `stop` (ou `drop`) derruba o auxiliar.
pub struct Node {
    shared: Arc<Shared>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Shared {
    state: Mutex<NodeState>,
    on_change: OnChange,
    stopping: std::sync::atomic::AtomicBool,
    wake: std::sync::Condvar,
    wake_lock: Mutex<()>,
}

impl Shared {
    fn set(&self, next: NodeState) {
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur != next {
            *cur = next.clone();
            drop(cur);
            (self.on_change)(&next);
        }
    }

    #[cfg(unix)]
    fn stopping(&self) -> bool {
        self.stopping.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Dorme até `d` ou até o `stop`.
    #[cfg(unix)]
    fn sleep(&self, d: std::time::Duration) {
        let guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.stopping() {
            let _ = self.wake.wait_timeout(guard, d);
        }
    }
}

impl Node {
    /// Liga o nó numa thread própria. Com a flag desligada não faz nada.
    pub fn start(opts: Options, on_change: impl Fn(&NodeState) + Send + Sync + 'static) -> Node {
        let shared = Arc::new(Shared {
            state: Mutex::new(NodeState::Off),
            on_change: Arc::new(on_change),
            stopping: Default::default(),
            wake: Default::default(),
            wake_lock: Mutex::new(()),
        });
        let node = Node {
            shared: shared.clone(),
            worker: Mutex::new(None),
        };
        if !opts.enabled {
            return node;
        }
        shared.set(NodeState::Starting);
        #[cfg(unix)]
        {
            let handle = std::thread::Builder::new()
                .name("tailnet-node".into())
                .spawn(move || {
                    let binary = helper::bundled_path();
                    run(&shared, binary, helper::expected(), &opts);
                });
            match handle {
                Ok(h) => *node.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(h),
                Err(_) => node.shared.set(NodeState::failed("spawn")),
            }
        }
        #[cfg(not(unix))]
        shared.set(NodeState::failed("unsupported"));
        node
    }

    pub fn state(&self) -> NodeState {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Derruba o auxiliar (EOF no canal, depois `killpg`) e volta a `Off`.
    pub fn stop(&self) {
        self.shared
            .stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let _g = self
                .shared
                .wake_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.shared.wake.notify_all();
        }
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(w) = worker {
            let _ = w.join();
        }
        self.shared.set(NodeState::Off);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// T2: toda conexão que chega é recusada (o descritor fecha aqui, e o
/// auxiliar fecha a conexão do tailnet inteira). Autorizar é do portão (T5).
#[cfg(unix)]
pub fn refuse_incoming(_peer: PeerInfo, fd: std::os::fd::OwnedFd) {
    drop(fd);
}

#[cfg(unix)]
pub use session::Session;

#[cfg(unix)]
mod session {
    use std::os::fd::OwnedFd;
    use std::path::Path;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::Duration;

    use super::client::{CallError, Client, Closed};
    use super::helper::{self, Helper};
    use super::proto::{self, RawStatus, Response};
    use super::statedir::{self, StateDir};
    use super::{refuse_incoming, PeerInfo};

    const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
    /// O auxiliar tem 5 s para o `status` dele; folga para o canal.
    const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
    const UP_TIMEOUT: Duration = Duration::from_secs(30);
    const STOP_GRACE: Duration = Duration::from_secs(2);

    /// Um auxiliar vivo, já com `hello` feito.
    pub struct Session {
        helper: Helper,
        client: Arc<Client>,
        dir: StateDir,
        closed: mpsc::Receiver<Closed>,
    }

    pub(super) fn reply_err(r: &Response) -> String {
        r.error.clone().unwrap_or_else(|| "internal".into())
    }

    impl Session {
        /// Confere o binário, prepara a pasta, sobe e faz o `hello`.
        pub fn open(
            binary: Option<&Path>,
            expected: Option<[u8; 32]>,
            base: &Path,
        ) -> Result<Session, String> {
            let binary = binary.ok_or("missing")?;
            helper::verify(binary, expected)?;
            let dir = statedir::prepare(base)?;
            let (helper, stream) = helper::spawn(binary, dir.path())?;
            Self::attach(helper, stream, dir)
        }

        pub(super) fn attach(
            helper: Helper,
            stream: std::os::unix::net::UnixStream,
            dir: StateDir,
        ) -> Result<Session, String> {
            let killer = helper.killer();
            let (tx, closed) = mpsc::channel();
            let client = Client::start(
                stream,
                |event, fd: OwnedFd| refuse_incoming(PeerInfo::from_raw(&event.peer), fd),
                move |why| {
                    if matches!(why, Closed::Fatal(_)) {
                        killer.kill();
                    }
                    let _ = tx.send(why);
                },
            );
            let client = match client {
                Ok(c) => c,
                Err(_) => {
                    helper.stop(Duration::ZERO);
                    return Err("spawn".into());
                }
            };
            let s = Session {
                helper,
                client,
                dir,
                closed,
            };
            let mut hello = proto::request(0, "hello");
            hello.proto = Some(proto::PROTO_VERSION);
            match s.client.call(hello, HELLO_TIMEOUT) {
                Ok((r, _)) if r.ok && r.proto == Some(proto::PROTO_VERSION) => Ok(s),
                Ok(_) => Err(s.fail("version")),
                Err(_) => Err(s.fail("hello")),
            }
        }

        /// Derruba e devolve o motivo que melhor explica a queda: o código de
        /// saída do auxiliar quando ele saiu sozinho, senão `fallback`.
        pub fn fail(self, fallback: &str) -> String {
            self.client.close();
            let code = self.helper.stop(STOP_GRACE);
            // Depois do `close` o leitor sempre termina; um fatal anterior
            // chega antes do EOF.
            let fatal = match self.closed.recv_timeout(STOP_GRACE) {
                Ok(Closed::Fatal(why)) => Some(why),
                _ => None,
            };
            match (fatal, code) {
                (Some(why), _) => format!("protocol:{why}"),
                (None, Some(c)) if c != 0 => helper::exit_reason(Some(c)).to_string(),
                _ => fallback.to_string(),
            }
        }

        pub fn pid(&self) -> Option<i32> {
            self.helper.pid()
        }

        /// `None` enquanto o canal está vivo.
        pub fn closed(&self) -> Option<Closed> {
            self.closed.try_recv().ok()
        }

        fn call(&self, req: proto::Request, t: Duration) -> Result<Response, String> {
            match self.client.call(req, t) {
                Ok((r, _fd)) => Ok(r),
                Err(CallError::Timeout) => Err("timeout".into()),
                Err(CallError::Closed) => Err("closed".into()),
                Err(CallError::TooLarge) => Err("too_large".into()),
            }
        }

        /// `up` com a pasta conferida de novo antes e depois (corrida
        /// checagem→`up`).
        pub fn up(&self, hostname: &str) -> Result<(), String> {
            self.dir.verify()?;
            let mut req = proto::request(0, "up");
            req.hostname = Some(hostname.to_string());
            let r = self.call(req, UP_TIMEOUT)?;
            self.dir.verify()?;
            if r.ok {
                Ok(())
            } else {
                Err(reply_err(&r))
            }
        }

        pub fn status(&self) -> Result<RawStatus, String> {
            let r = self.call(proto::request(0, "status"), STATUS_TIMEOUT)?;
            match (r.ok, r.status) {
                (true, Some(st)) => Ok(st),
                _ => Err(reply_err_opt(r.error)),
            }
        }

        /// A URL **crua**; quem mostra passa por [`super::login_url`].
        pub fn login_url_raw(&self) -> Result<String, String> {
            let r = self.call(proto::request(0, "login-url"), STATUS_TIMEOUT)?;
            match (r.ok, r.url) {
                (true, Some(u)) => Ok(u),
                _ => Err(reply_err_opt(r.error)),
            }
        }

        pub fn login(&self) -> Result<(), String> {
            let r = self.call(proto::request(0, "login"), STATUS_TIMEOUT)?;
            if r.ok {
                Ok(())
            } else {
                Err(reply_err(&r))
            }
        }

        /// EOF no canal (o auxiliar fecha o nó e sai com 0), depois `killpg`
        /// no grupo. Devolve o código de saída.
        pub fn stop(self) -> Option<i32> {
            self.client.close();
            self.helper.stop(STOP_GRACE)
        }
    }

    fn reply_err_opt(e: Option<String>) -> String {
        e.unwrap_or_else(|| "internal".into())
    }
}

/// O laço do nó: abre, `up`, e lê o estado a cada segundo até o `stop` ou uma
/// queda. Qualquer `Failed` derruba o auxiliar.
#[cfg(unix)]
fn run(shared: &Shared, binary: Option<PathBuf>, expected: Option<[u8; 32]>, opts: &Options) {
    use std::time::Duration;
    const POLL: Duration = Duration::from_secs(1);

    let session = match Session::open(binary.as_deref(), expected, &opts.base) {
        Ok(s) => s,
        Err(reason) => return shared.set(NodeState::failed(&reason)),
    };
    if shared.stopping() {
        session.stop();
        return;
    }
    if let Err(reason) = session.up(&opts.hostname) {
        let reason = session.fail(&format!("up:{reason}"));
        return shared.set(NodeState::failed(&reason));
    }
    let mut tracker = state::Tracker::default();
    loop {
        if shared.stopping() {
            session.stop();
            return;
        }
        if let Some(why) = session.closed() {
            // O `closed` já foi lido: um fatal leva o próprio motivo.
            let reason = match why {
                client::Closed::Fatal(w) => {
                    session.stop();
                    format!("protocol:{w}")
                }
                client::Closed::Eof => session.fail("exited"),
            };
            return shared.set(NodeState::failed(&reason));
        }
        let step = session.status().and_then(|st| {
            let url = if st.state == "NeedsLogin" {
                Some(session.login_url_raw()?)
            } else {
                None
            };
            Ok(tracker.step(&st, url.as_deref()))
        });
        let step = match step {
            Ok(s) => s,
            Err(e) => {
                let reason = session.fail(&format!("status:{e}"));
                return shared.set(NodeState::failed(&reason));
            }
        };
        if let NodeState::Failed { reason } = &step.state {
            let reason = session.fail(reason);
            return shared.set(NodeState::failed(&reason));
        }
        shared.set(step.state);
        if step.request_login {
            if let Err(e) = session.login() {
                let reason = session.fail(&format!("login:{e}"));
                return shared.set(NodeState::failed(&reason));
            }
        }
        shared.sleep(POLL);
    }
}
