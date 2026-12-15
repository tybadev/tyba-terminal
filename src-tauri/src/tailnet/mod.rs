//! Tailscale embutido, bloco T2: o ciclo do nó no core. Sobe o `tyba-tailnet`
//! (o cano em Go, `src-tauri/tailnet/`) conferido por hash, fala o protocolo v1
//! com ele e mantém o estado `Off`/`Starting`/`NeedsLogin`/`NeedsApproval`/`Running`/`Failed`.
//! Sem tela (T7). Com o portão ([`gate`], T5) em [`Options::incoming`], o nó
//! escuta [`GATE_PORT`] ao chegar a `Running` e cada conexão `incoming` vai a
//! ele; sem portão, nada escuta (e o que chegasse seria recusado aqui). O
//! lado que disca (T6, [`connect`]) usa [`Node::dial`].
//!
//! Atrás da flag `[experimental] tailnet`, desligada por padrão: sem ela,
//! [`Node::start`] fica em `Off` e não toca em disco nem em processo.
//!
//! Plataformas: Linux e macOS. No Windows o módulo compila e responde
//! `Failed("unsupported")`: o canal é socketpair com `SCM_RIGHTS`, que lá não
//! existe (e o Windows ficou fora do primeiro corte, decisão de 2026-12-10).

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod cli;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod commands;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod connect;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod gate;
pub mod identity;
pub mod noise;
#[cfg(unix)]
pub mod pairing;
pub mod proto;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod service;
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

pub use state::{login_url, NodeState, PeerInfo, SelfInfo, Serving};

/// A porta do portão no nó do tailnet. Só existe dentro do tailnet: o nó
/// roda no netstack do `tsnet`, e nada escuta no host.
pub const GATE_PORT: u16 = 47_470;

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
    /// Quem atende cada conexão que chega (o portão, [`gate::Gate::handler`]).
    /// `None`: toda conexão é recusada ([`refuse_incoming`]).
    #[cfg(unix)]
    pub incoming: Option<Incoming>,
}

/// Recebe o WhoIs e o fd de cada conexão que chega. Roda na thread que lê o
/// canal do auxiliar: não pode bloquear.
#[cfg(unix)]
pub type Incoming = Arc<dyn Fn(PeerInfo, std::os::fd::OwnedFd) + Send + Sync>;

type OnChange = Arc<dyn Fn(&NodeState) + Send + Sync>;

/// O nó vivo. `stop` (ou `drop`) derruba o auxiliar.
pub struct Node {
    shared: Arc<Shared>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Shared {
    state: Mutex<NodeState>,
    serving: Mutex<Serving>,
    on_change: OnChange,
    stopping: std::sync::atomic::AtomicBool,
    /// "Sair do tailnet" em curso: o auxiliar sai sozinho depois do
    /// `logout`, e essa saída não é queda (nada de `Failed`). Só onde o
    /// auxiliar existe.
    #[cfg(unix)]
    logging_out: std::sync::atomic::AtomicBool,
    wake: std::sync::Condvar,
    wake_lock: Mutex<()>,
    /// O canal do auxiliar atual, para o `stop` fechar e acordar quem espera
    /// resposta (`up`, `hello`, `status`) sem esperar o prazo.
    #[cfg(unix)]
    channel: Mutex<Option<Arc<client::Client>>>,
}

impl Shared {
    fn set(&self, next: NodeState) {
        // Fora de `Running` o portão não atende: quem lê o `serving` no
        // `on_change` (ou depois) não vê o `Listening` de antes da queda.
        if !matches!(next, NodeState::Running { .. }) {
            *self.serving.lock().unwrap_or_else(|e| e.into_inner()) = Serving::No;
        }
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

    /// Parando ou saindo do tailnet: erro do canal não vira `Failed`.
    #[cfg(unix)]
    fn quiet(&self) -> bool {
        self.stopping() || self.logging_out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Dorme até `d` ou até o `stop`.
    #[cfg(unix)]
    fn sleep(&self, d: std::time::Duration) {
        let guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.stopping() {
            let _ = self.wake.wait_timeout(guard, d);
        }
    }

    /// Guarda o canal novo; se o `stop` já veio, fecha na hora. O `stop` marca
    /// `stopping` antes de olhar o canal, e aqui o canal é guardado antes de
    /// olhar `stopping`: um dos dois sempre fecha.
    #[cfg(unix)]
    fn register(&self, c: &Arc<client::Client>) {
        let mut slot = self.channel.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(c.clone());
        if self.stopping() {
            c.close();
        }
    }
}

/// Abre a sessão; recebe quem registra o canal (para o `stop` fechar).
#[cfg(unix)]
type Opener =
    Box<dyn FnOnce(&dyn Fn(&Arc<client::Client>)) -> Result<Session, String> + Send + 'static>;

/// Intervalo entre as leituras de estado.
#[cfg(unix)]
const POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Teto do `dial` deste lado. **Maior** que o pior caso do auxiliar
/// (`tailnet/server.go`: o `Status` de antes da vaga, `statusTimeout` 5 s,
/// mais `dialTimeout` 15 s e o WhoIs, `whoisTimeout` 5 s: 25 s), com 5 s de
/// folga para o canal (T8): quem faz o trabalho desiste primeiro. Assim o
/// motivo chega (`status_failed`/`dial_failed`/`whois_failed`, não um
/// `timeout` mudo), o auxiliar solta a vaga dele, e nenhum fd chega depois de
/// ninguém esperar. Este prazo só vale para um auxiliar travado. Um teste lê
/// o Go e confere a folga.
#[cfg(unix)]
const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// O auxiliar dá 15 s ao `Logout` no coordenador; folga para o canal.
#[cfg(unix)]
const LOGOUT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

impl Node {
    /// Liga o nó numa thread própria. Com a flag desligada não faz nada.
    pub fn start(opts: Options, on_change: impl Fn(&NodeState) + Send + Sync + 'static) -> Node {
        #[cfg(unix)]
        {
            let base = opts.base.clone();
            let incoming = opts.incoming.clone();
            let open: Opener = Box::new(move |register| {
                Session::open(
                    helper::bundled_path().as_deref(),
                    helper::expected(),
                    &base,
                    register,
                    incoming,
                )
            });
            Self::launch(opts, Arc::new(on_change), open, POLL)
        }
        #[cfg(not(unix))]
        {
            let node = Self::new(Arc::new(on_change));
            if opts.enabled {
                node.shared.set(NodeState::Starting);
                node.shared.set(NodeState::failed("unsupported"));
            }
            node
        }
    }

    fn new(on_change: OnChange) -> Node {
        let shared = Arc::new(Shared {
            state: Mutex::new(NodeState::Off),
            serving: Mutex::new(Serving::No),
            on_change,
            stopping: Default::default(),
            #[cfg(unix)]
            logging_out: Default::default(),
            wake: Default::default(),
            wake_lock: Mutex::new(()),
            #[cfg(unix)]
            channel: Mutex::new(None),
        });
        Node {
            shared,
            worker: Mutex::new(None),
        }
    }

    #[cfg(unix)]
    fn launch(opts: Options, on_change: OnChange, open: Opener, poll: std::time::Duration) -> Node {
        let node = Self::new(on_change);
        if !opts.enabled {
            return node;
        }
        node.shared.set(NodeState::Starting);
        let shared = node.shared.clone();
        let handle = std::thread::Builder::new()
            .name("tailnet-node".into())
            .spawn(move || run(&shared, open, &opts.hostname, poll));
        match handle {
            Ok(h) => *node.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(h),
            Err(_) => node.shared.set(NodeState::failed("spawn")),
        }
        node
    }

    /// O ciclo com outra sessão no lugar do auxiliar do bundle (testes).
    #[cfg(all(test, unix))]
    fn start_with(
        opts: Options,
        on_change: impl Fn(&NodeState) + Send + Sync + 'static,
        open: Opener,
        poll: std::time::Duration,
    ) -> Node {
        Self::launch(opts, Arc::new(on_change), open, poll)
    }

    pub fn state(&self) -> NodeState {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Se o portão escuta. Lido antes de o `on_change` anunciar `Running`.
    pub fn serving(&self) -> Serving {
        self.shared
            .serving
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Este nó, só em `Running` (o `check_peer` e o prólogo do Noise usam).
    pub fn me(&self) -> Option<SelfInfo> {
        match self.state() {
            NodeState::Running { me } => Some(me),
            _ => None,
        }
    }

    /// Disca `host:port` pelo tailnet (T6). Devolve o WhoIs do par (texto já
    /// limpo; quem decide é o [`pairing::check_peer`]) e o descritor da
    /// conexão. Fora de `Running`, `not_running` sem tocar no auxiliar.
    #[cfg(unix)]
    pub fn dial(&self, host: &str, port: u16) -> Result<(PeerInfo, std::os::fd::OwnedFd), String> {
        if self.me().is_none() {
            return Err("not_running".into());
        }
        let channel = self
            .shared
            .channel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("not_running")?;
        let mut req = proto::request(0, "dial");
        req.host = Some(host.to_string());
        req.port = Some(port);
        match channel.call(req, DIAL_TIMEOUT) {
            Ok((r, fd)) if r.ok => match (r.peer, fd) {
                (Some(peer), Some(fd)) => Ok((PeerInfo::from_raw(&peer), fd)),
                _ => Err("internal".into()),
            },
            Ok((r, _)) => Err(session::reply_err(&r)),
            Err(client::CallError::Timeout) => Err("timeout".into()),
            Err(client::CallError::TooLarge) => Err("too_large".into()),
            Err(client::CallError::Closed) => Err("closed".into()),
        }
    }

    /// "Sair do tailnet" (T7): pede o `Logout` ao coordenador e para o nó. O
    /// auxiliar sai sozinho depois do `logout` (essa saída não é queda). O
    /// erro do pedido volta, mas o nó para de qualquer jeito; apagar a
    /// pasta do nó é de quem chama ([`statedir::wipe`]), depois do `stop`.
    #[cfg(unix)]
    pub fn logout(&self) -> Result<(), String> {
        self.shared
            .logging_out
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let channel = self
            .shared
            .channel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let r = match channel {
            None => Err("not_running".to_string()),
            Some(c) => match c.call(proto::request(0, "logout"), LOGOUT_TIMEOUT) {
                Ok((r, _)) if r.ok => Ok(()),
                Ok((r, _)) => Err(session::reply_err(&r)),
                Err(client::CallError::Timeout) => Err("timeout".into()),
                Err(client::CallError::TooLarge) => Err("too_large".into()),
                Err(client::CallError::Closed) => Err("closed".into()),
            },
        };
        self.stop();
        r
    }

    /// Derruba o auxiliar e volta a `Off`. Fecha o canal na hora: um pedido
    /// em andamento (`up` de 30 s, `hello`, `status`) volta já, sem esperar o
    /// prazo; depois EOF, espera curta e `killpg`.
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
        #[cfg(unix)]
        if let Some(c) = self
            .shared
            .channel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            c.close();
        }
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(w) = worker {
            // Panic no worker (um `on_change` que estourou): o `Session` já
            // caiu no unwind e o `Drop` dele parou o auxiliar.
            let _ = w.join();
        }
        *self
            .shared
            .serving
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Serving::No;
        self.shared.set(NodeState::Off);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sem portão: toda conexão que chega é recusada (o descritor fecha aqui, e
/// o auxiliar fecha a conexão do tailnet inteira). Autorizar é do portão (T5).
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
    use super::{refuse_incoming, Incoming, PeerInfo};

    const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
    /// O auxiliar tem 5 s para o `status` dele; folga para o canal.
    const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
    const UP_TIMEOUT: Duration = Duration::from_secs(30);
    const STOP_GRACE: Duration = Duration::from_secs(2);

    /// Um auxiliar vivo, já com `hello` feito. O `Drop` para o auxiliar
    /// (inclusive no unwind de um panic): nunca sobra processo órfão.
    pub struct Session {
        helper: Helper,
        client: Arc<Client>,
        dir: StateDir,
        closed: mpsc::Receiver<Closed>,
        hello: bool,
        /// Há portão: o nó escuta [`super::GATE_PORT`] em `Running`.
        serving: bool,
    }

    pub(super) fn reply_err(r: &Response) -> String {
        r.error.clone().unwrap_or_else(|| "internal".into())
    }

    /// O motivo de um fatal do canal: `recv` (o `recvmsg` falhou) fica como
    /// está; o resto é quebra de protocolo.
    pub(super) fn fatal_reason(why: &str) -> String {
        if why == "recv" {
            "recv".into()
        } else {
            format!("protocol:{why}")
        }
    }

    /// O motivo do `Failed` depois de derrubar: o fatal do canal, senão o
    /// código de saída do auxiliar (quando saiu sozinho com erro), senão
    /// `fallback`.
    pub(super) fn reason(
        fatal: Option<&str>,
        code: Option<i32>,
        after_hello: bool,
        fallback: &str,
    ) -> String {
        match (fatal, code) {
            (Some(why), _) => fatal_reason(why),
            (None, Some(c)) if c != 0 => helper::exit_reason(Some(c), after_hello),
            _ => fallback.to_string(),
        }
    }

    impl Session {
        /// Confere o binário, prepara a pasta (com a trava), sobe e faz o
        /// `hello`.
        pub fn open(
            binary: Option<&Path>,
            expected: Option<[u8; 32]>,
            base: &Path,
            register: &dyn Fn(&Arc<Client>),
            incoming: Option<Incoming>,
        ) -> Result<Session, String> {
            let binary = binary.ok_or("missing")?;
            let verified = helper::verify(binary, expected)?;
            let dir = statedir::prepare(base)?;
            let (helper, stream) = helper::spawn(&verified, dir.path())?;
            Self::attach(helper, stream, dir, register, incoming)
        }

        pub(super) fn attach(
            helper: Helper,
            stream: std::os::unix::net::UnixStream,
            dir: StateDir,
            register: &dyn Fn(&Arc<Client>),
            incoming: Option<Incoming>,
        ) -> Result<Session, String> {
            let killer = helper.killer();
            let serving = incoming.is_some();
            let (tx, closed) = mpsc::channel();
            let client = Client::start(
                stream,
                move |event, fd: OwnedFd| {
                    let peer = PeerInfo::from_raw(&event.peer);
                    match &incoming {
                        Some(gate) => gate(peer, fd),
                        None => refuse_incoming(peer, fd),
                    }
                },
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
            register(&client);
            let mut s = Session {
                helper,
                client,
                dir,
                closed,
                hello: false,
                serving,
            };
            let mut hello = proto::request(0, "hello");
            hello.proto = Some(proto::PROTO_VERSION);
            match s.client.call(hello, HELLO_TIMEOUT) {
                Ok((r, _)) if r.ok && r.proto == Some(proto::PROTO_VERSION) => {
                    s.hello = true;
                    Ok(s)
                }
                // Versão errada: o auxiliar sai com 1 (`protocol`), mas o que
                // explica a queda é a versão.
                Ok(_) => {
                    s.halt();
                    Err("version".into())
                }
                Err(_) => Err(s.fail("hello")),
            }
        }

        /// Derruba e devolve o motivo que melhor explica a queda ([`reason`]).
        pub fn fail(self, fallback: &str) -> String {
            let code = self.halt();
            // Depois do `close` o leitor sempre termina; um fatal anterior
            // chega antes do EOF.
            let fatal = match self.closed.recv_timeout(STOP_GRACE) {
                Ok(Closed::Fatal(why)) => Some(why),
                _ => None,
            };
            reason(fatal, code, self.hello, fallback)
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

        /// Há portão para atender o que chegar.
        pub fn serving(&self) -> bool {
            self.serving
        }

        /// Escuta `port` (uma vez por auxiliar; o `tsnet` mantém a escuta
        /// quando o nó sai e volta de `Running`).
        pub fn listen(&self, port: u16) -> Result<(), String> {
            let mut req = proto::request(0, "listen");
            req.port = Some(port);
            let r = self.call(req, STATUS_TIMEOUT)?;
            if r.ok {
                Ok(())
            } else {
                Err(reply_err(&r))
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

        /// EOF no canal (o auxiliar fecha o nó e sai com 0), espera curta,
        /// `killpg` no grupo e colhe com prazo. Devolve o código de saída.
        pub fn stop(self) -> Option<i32> {
            self.halt()
        }

        /// Idempotente: a segunda vez não acha processo e devolve `None`.
        fn halt(&self) -> Option<i32> {
            self.client.close();
            self.helper.stop(STOP_GRACE)
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.halt();
        }
    }

    fn reply_err_opt(e: Option<String>) -> String {
        e.unwrap_or_else(|| "internal".into())
    }
}

/// Quantas vezes um `status_failed` isolado é tentado de novo (com recuo
/// dobrando a partir de [`STATUS_BACKOFF`]) antes de virar `Failed`.
#[cfg(unix)]
const STATUS_RETRIES: u32 = 3;
#[cfg(unix)]
const STATUS_BACKOFF: std::time::Duration = std::time::Duration::from_millis(200);

/// O laço do nó: abre, `up`, e lê o estado a cada `poll` até o `stop` ou uma
/// queda. Qualquer `Failed` derruba o auxiliar; durante o `stop`, erro não
/// vira `Failed` (o `stop` põe `Off`).
#[cfg(unix)]
fn run(shared: &Shared, open: Opener, hostname: &str, poll: std::time::Duration) {
    let failed = |session: Session, fallback: &str| {
        let reason = session.fail(fallback);
        if !shared.quiet() {
            shared.set(NodeState::failed(&reason));
        }
    };
    let session = match open(&|c| shared.register(c)) {
        Ok(s) => s,
        Err(reason) => {
            if !shared.quiet() {
                shared.set(NodeState::failed(&reason));
            }
            return;
        }
    };
    if shared.stopping() {
        session.stop();
        return;
    }
    if let Err(reason) = session.up(hostname) {
        return failed(session, &format!("up:{reason}"));
    }
    let mut tracker = state::Tracker::default();
    let mut status_fails = 0u32;
    let mut listening = false;
    // O resultado do `listen` desta subida, que volta a valer a cada
    // `Running` (o `set` põe `No` fora dele).
    let mut served = Serving::No;
    loop {
        if shared.stopping() {
            session.stop();
            return;
        }
        if let Some(why) = session.closed() {
            // O `closed` já foi lido: um fatal leva o próprio motivo.
            return match why {
                client::Closed::Fatal(w) => {
                    session.stop();
                    if !shared.quiet() {
                        shared.set(NodeState::failed(&session::fatal_reason(w)));
                    }
                }
                client::Closed::Eof => failed(session, "exited"),
            };
        }
        // "Sair do tailnet" em curso: o `Logout` espera o coordenador (até
        // `LOGOUT_TIMEOUT`) e o auxiliar pode demorar a responder o
        // `status` nesse meio. Sondar ali faria um `status_failed` (ou o
        // prazo dele) derrubar o auxiliar no meio do `Logout` (gate do
        // T7a). Só espera: o fim é o auxiliar sair (EOF, acima) ou o `stop`.
        if shared.logging_out.load(std::sync::atomic::Ordering::SeqCst) {
            shared.sleep(poll);
            continue;
        }
        let step = session.status().and_then(|st| {
            let url = if st.state == "NeedsLogin" {
                Some(session.login_url_raw()?)
            } else {
                None
            };
            Ok(tracker.step(&st, url.as_deref()))
        });
        // Um `status` que já estava em voo quando o `Logout` começou: a
        // resposta (ou o erro, ou o prazo) não derruba nada.
        if shared.logging_out.load(std::sync::atomic::Ordering::SeqCst) {
            continue;
        }
        let step = match step {
            Ok(s) => {
                status_fails = 0;
                s
            }
            // O `tsnet` às vezes não responde a tempo: passageiro.
            Err(e) if e == "status_failed" && status_fails < STATUS_RETRIES => {
                shared.sleep(STATUS_BACKOFF * 2u32.pow(status_fails));
                status_fails += 1;
                continue;
            }
            Err(e) => return failed(session, &format!("status:{e}")),
        };
        if let NodeState::Failed { reason } = &step.state {
            return failed(session, reason);
        }
        // Escuta antes de anunciar `Running`: quem vê `Running` (o portão,
        // pelo `on_change`) já recebe conexões. Falha no `listen` não derruba
        // o nó (decisão do T6b): ele segue `Running`, só discando, e o
        // `serving` diz por quê. Não tenta de novo nesta subida do auxiliar.
        if !listening && session.serving() && matches!(step.state, NodeState::Running { .. }) {
            listening = true;
            served = match session.listen(GATE_PORT) {
                Ok(()) => Serving::Listening,
                Err(e) => Serving::Failed {
                    reason: format!("listen:{e}"),
                },
            };
        }
        if matches!(step.state, NodeState::Running { .. }) {
            *shared.serving.lock().unwrap_or_else(|e| e.into_inner()) = served.clone();
        }
        shared.set(step.state);
        if step.request_login {
            match session.login() {
                Ok(()) => {}
                // O nó saiu de `NeedsLogin` entre a leitura e o pedido: a
                // próxima leitura diz onde ele está.
                Err(e) if e == "not_needs_login" => {}
                Err(e) => return failed(session, &format!("login:{e}")),
            }
        }
        shared.sleep(poll);
    }
}
