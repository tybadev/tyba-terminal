//! O `RemoteLink` (R2, bloco 2): um registro por host SSH que entrega um
//! [`DaemonClient`] pronto para o daemon do TYBA de lá e o mantém de pé
//! enquanto alguém segura o [`Link`].
//!
//! Abrir: host de senha sem master é recusado na hora
//! (`ssh.password_needs_session`, nunca se pede senha) → `locate` `Ready`
//! do binário deste build e da pasta de hooks deste build → `_remote
//! ensure` → forward do socket que o `ensure` disse → `connect_via`. O
//! primeiro `Closed` (EOF antes do `hello`: daemon que saiu ocioso) refaz o
//! `ensure`; o segundo é o servidor que recusa o túnel, e vai pela ponte
//! por stdio (decisão 6), que também refaz o `ensure` uma vez — o mesmo
//! caminho do `hello_list` do R1.
//!
//! Confiança: o binário da ponte é só o `candidate_path` desta versão que o
//! `locate` deu `Ready` (o `BridgeDial.path` não se valida sozinho, gate do
//! #515); o socket é o do `ensure`, conferido no parse e de novo a cada
//! ponte. No forward cada conexão não reconfere o socket: a confiança vem do
//! `ensure` de agora.
//!
//! Queda: a conexão de controle que cai (EOF, erro) põe o host em
//! [`LinkState::Down`] e emite o evento. Nada se refaz sozinho: quem volta
//! é o bloco 5, chamando [`Links::connect`] de novo. A volta compara o
//! daemon do `hello` com o do link anterior DO MESMO HOST
//! ([`DaemonId`], opaco): outro daemon é [`LinkState::Gone`] (as sessões
//! de antes não existem mais) e o link novo segue de pé. O pid remoto nunca
//! sai do cliente.
//!
//! Teto da ponte (decisão 12): cada conexão pela ponte é um `ssh` exec no
//! master, e o `MaxSessions` do sshd é 10 por conexão (com as abas SSH e o
//! SFTP do host). As de dados vivem até o `Exit`/`Detach` (ou até o master
//! sair), então a conta é por host, de todas as gerações do link: controle
//! e dados. A [`BRIDGE_LIMIT`]+1ª conexão é recusada com
//! `remote.bridge_limit`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

use super::bridge::BridgeDial;
use super::hello_list::{self, Ensured, HelloListError, Via};
use super::hooks::{self, HookSet, HooksLocated};
use super::locate::{self, LocateError, Located, Target};
use crate::daemon::client::{Connector, DaemonClient, DaemonId, Dial, Keep, OpenError};
use crate::error::AppError;
use crate::ssh::stream_forward::{self, StreamForward};

/// O evento de cada mudança de estado de um host.
pub const EVENT_LINK: &str = "remote://link";

/// Conexões pela ponte vivas por host: a 8ª é recusada.
pub const BRIDGE_LIMIT: usize = 7;

/// O texto da recusa pelo teto, que volta como erro do [`Dial`] (e do
/// `spawn` do cliente): [`is_bridge_limit`] o reconhece.
const BRIDGE_LIMIT_REASON: &str = "a ponte por stdio deste host já usa 7 conexões (o \
     MaxSessions do sshd é 10 por conexão, com as abas SSH e o SFTP). Feche \
     uma aba do daemon ou peça para ligar AllowStreamLocalForwarding no servidor";

/// O erro (de `connect_via`, `spawn_remote`, `reattach`) é a recusa do teto
/// da ponte?
pub fn is_bridge_limit(error: &str) -> bool {
    error.contains(BRIDGE_LIMIT_REASON)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    /// `locate` → `ensure` → forward/ponte em curso.
    Connecting,
    /// O cliente fala com o daemon.
    Up,
    /// A conexão caiu (ssh, master, daemon parado) ou não abriu. As sessões
    /// podem seguir vivas lá.
    Down,
    /// A volta achou outro daemon: as sessões do link anterior não existem
    /// mais. Logo depois vem `Up`, com o daemon novo.
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEvent {
    pub host_id: String,
    pub state: LinkState,
    /// Só no `Up`.
    pub via: Option<Via>,
}

#[derive(Debug)]
pub enum LinkError {
    /// Host de senha sem master (`ssh.password_needs_session`).
    Session(AppError),
    /// O binário deste build não está `Ready` no host: nada rodou lá.
    NotReady(Located),
    /// A pasta de hooks deste build não está `Ready`: sem ela, a sessão
    /// remota não teria o `pre-push`.
    HooksNotReady(HooksLocated),
    /// `locate`, `ensure`, forward, ponte ou `hello` falharam.
    Path(HelloListError),
    /// A conexão passaria do [`BRIDGE_LIMIT`].
    BridgeLimit,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(e) => write!(f, "{e}"),
            Self::NotReady(located) => write!(f, "o tyba-ptyd não está pronto: {located:?}"),
            Self::HooksNotReady(hooks) => {
                write!(f, "os hooks do TYBA não estão prontos no host: {hooks:?}")
            }
            Self::Path(e) => write!(f, "{e}"),
            Self::BridgeLimit => f.write_str(BRIDGE_LIMIT_REASON),
        }
    }
}

impl std::error::Error for LinkError {}

impl LinkError {
    /// Para o webview: texto do host redigido (o do `Path` já é).
    pub fn to_app_error(&self) -> AppError {
        match self {
            Self::Session(e) => e.clone(),
            Self::Path(e) => e.to_app_error(),
            Self::NotReady(_) => AppError::new("remote.not_ready").with(
                "detail",
                crate::session::redact::redact(&self.to_string()).into_owned(),
            ),
            Self::HooksNotReady(_) => AppError::new("remote.hooks_not_ready").with(
                "detail",
                crate::session::redact::redact(&self.to_string()).into_owned(),
            ),
            Self::BridgeLimit => AppError::new("remote.bridge_limit")
                .with("limit", BRIDGE_LIMIT.to_string())
                .with("detail", BRIDGE_LIMIT_REASON),
        }
    }
}

/// A conferência do host de senha (`require_session_if_password`).
pub type SessionCheck = Arc<dyn Fn(&str) -> Result<(), AppError> + Send + Sync>;

/// Onde e como falar com os hosts. Os testes trocam o `ssh`, a pasta, a
/// versão, o hash esperado e a conferência da senha.
pub struct LinkEnv {
    pub make: Arc<dyn Fn() -> Command + Send + Sync>,
    /// A pasta privada onde o socket encaminhado mora.
    pub forward_dir: PathBuf,
    pub version: String,
    /// Teto do `locate` e do `ensure`.
    pub deadline: Duration,
    pub expected: Arc<dyn Fn(Target) -> Option<[u8; 32]> + Send + Sync>,
    pub hooks: HookSet,
    /// Host de senha sem master: erro, nunca pedido de senha.
    pub session: SessionCheck,
    /// Teto do `spawn` no daemon remoto.
    pub spawn_timeout: Duration,
}

impl LinkEnv {
    /// O `ssh` do app, a pasta do daemon local, o hash compilado.
    pub fn real() -> Result<Self, LinkError> {
        let dir = stream_forward::daemon_dir()
            .map_err(|e| LinkError::Path(HelloListError::Forward(e)))?;
        Ok(Self {
            make: Arc::new(crate::ssh::command::std_command),
            forward_dir: dir,
            version: tyba_ptyd::VERSION.to_string(),
            deadline: locate::DEADLINE,
            expected: Arc::new(super::bundle::expected),
            hooks: HookSet::current(),
            session: Arc::new(crate::ssh::command::require_session_if_password),
            spawn_timeout: Duration::from_secs(20),
        })
    }

    fn talk(&self) -> hello_list::Env<'_> {
        hello_list::Env {
            make: &*self.make,
            forward_dir: &self.forward_dir,
            version: &self.version,
            deadline: self.deadline,
            // Sem uso aqui: o cliente tem os prazos remotos dele.
            talk_deadline: self.deadline,
        }
    }
}

/// O forward de pé enquanto o [`Link`] viver; `-O cancel` no `Drop`.
struct ForwardGuard {
    make: Arc<dyn Fn() -> Command + Send + Sync>,
    dir: PathBuf,
    fwd: Option<StreamForward>,
}

impl ForwardGuard {
    fn open(env: &LinkEnv, alias: &str, remote: &str) -> Result<Self, LinkError> {
        let fwd = stream_forward::forward_in(&*env.make, &env.forward_dir, alias, remote)
            .map_err(|e| LinkError::Path(HelloListError::Forward(e)))?;
        Ok(Self {
            make: Arc::clone(&env.make),
            dir: env.forward_dir.clone(),
            fwd: Some(fwd),
        })
    }

    fn local(&self) -> &Path {
        &self.fwd.as_ref().expect("até o drop").local
    }
}

impl Drop for ForwardGuard {
    fn drop(&mut self) {
        if let Some(fwd) = self.fwd.take() {
            // Falhando, o socket fica e o próximo forward o limpa (#505).
            let _ = stream_forward::cancel_in(&*self.make, &self.dir, fwd);
        }
    }
}

/// Uma vaga na conta da ponte do host; devolvida no `Drop`.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A ponte que conta: cada conexão reserva uma vaga antes de subir o `ssh`
/// e a devolve quando a conexão é largada (o `Keep` dela).
struct CountedBridge {
    inner: BridgeDial,
    count: Arc<AtomicUsize>,
}

impl Dial for CountedBridge {
    fn dial(&self) -> Result<(std::os::unix::net::UnixStream, Keep), String> {
        self.count
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < BRIDGE_LIMIT).then_some(n + 1)
            })
            .map_err(|_| BRIDGE_LIMIT_REASON.to_string())?;
        let slot = Slot(Arc::clone(&self.count));
        let (stream, bridge) = self.inner.dial()?;
        Ok((stream, Arc::new((bridge, slot))))
    }
}

/// Um cliente de pé para o daemon de um host. Quem abre sessão nele segura
/// o `Arc<Link>` enquanto a sessão viver: o último a largar desfaz o
/// forward (os pares do cliente sozinhos não seguram o forward).
pub struct Link {
    host_id: String,
    generation: u64,
    via: Via,
    socket: String,
    also: Option<String>,
    replaced: bool,
    bridges: Arc<AtomicUsize>,
    registry: Weak<Inner>,
    // Nesta ordem: o cliente sai antes do forward que ele usa.
    client: Arc<DaemonClient>,
    _forward: Option<ForwardGuard>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Sem o socket: caminho do host não vai para log.
        f.debug_struct("Link")
            .field("host_id", &self.host_id)
            .field("via", &self.via)
            .field("replaced", &self.replaced)
            .finish()
    }
}

impl Link {
    pub fn client(&self) -> &Arc<DaemonClient> {
        &self.client
    }

    pub fn via(&self) -> Via {
        self.via
    }

    /// O socket e o `also` do `ensure` que abriu este link (nunca para log
    /// nem banco).
    pub fn ensured(&self) -> (&str, Option<&str>) {
        (&self.socket, self.also.as_deref())
    }

    /// O daemon deste link não é o do link anterior do host: as sessões de
    /// antes não existem mais.
    pub fn replaced(&self) -> bool {
        self.replaced
    }

    /// Cabe mais uma sessão? Na ponte, cada sessão é mais uma conexão (a de
    /// dados): perguntar antes do `spawn` evita subir um processo lá que o
    /// `attach` recusaria. A conexão em si é que conta de verdade.
    pub fn room_for_session(&self) -> Result<(), LinkError> {
        if self.via == Via::Bridge && self.bridges.load(Ordering::SeqCst) >= BRIDGE_LIMIT {
            return Err(LinkError::BridgeLimit);
        }
        Ok(())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(inner) = self.registry.upgrade() {
            inner.released(&self.host_id, self.generation);
        }
    }
}

#[derive(Default)]
struct Host {
    state: Option<LinkState>,
    /// O daemon do último link deste host.
    daemon: Option<DaemonId>,
    generation: u64,
    current: Weak<Link>,
    /// Conexões pela ponte vivas, de todas as gerações.
    bridges: Arc<AtomicUsize>,
    /// Um `connect` de cada vez por host.
    gate: Arc<Mutex<()>>,
}

impl Host {
    fn live(&self) -> Option<Arc<Link>> {
        self.current
            .upgrade()
            .filter(|link| self.state == Some(LinkState::Up) && !link.client.is_closed())
    }
}

type Sink = Arc<dyn Fn(LinkEvent) + Send + Sync>;

struct Inner {
    env: LinkEnv,
    sink: Sink,
    hosts: Mutex<HashMap<String, Host>>,
}

/// O que o caminho de abertura entrega.
struct Opened {
    client: Arc<DaemonClient>,
    via: Via,
    ensured: Ensured,
    forward: Option<ForwardGuard>,
}

impl Inner {
    fn set(&self, host_id: &str, state: LinkState, via: Option<Via>) {
        if let Some(host) = self.hosts.lock().get_mut(host_id) {
            host.state = Some(state);
        }
        self.emit(host_id, state, via);
    }

    fn emit(&self, host_id: &str, state: LinkState, via: Option<Via>) {
        (self.sink)(LinkEvent {
            host_id: host_id.to_string(),
            state,
            via,
        });
    }

    /// A conexão de controle do link `generation` caiu.
    fn closed(&self, host_id: &str, generation: u64) {
        let fell = {
            let mut hosts = self.hosts.lock();
            match hosts.get_mut(host_id) {
                Some(host)
                    if host.generation == generation && host.state == Some(LinkState::Up) =>
                {
                    host.state = Some(LinkState::Down);
                    true
                }
                _ => false,
            }
        };
        if fell {
            self.emit(host_id, LinkState::Down, None);
        }
    }

    /// Ninguém mais segura o link `generation`: sem estado até o próximo
    /// `connect` (a conta da ponte e o daemon de antes ficam).
    fn released(&self, host_id: &str, generation: u64) {
        if let Some(host) = self.hosts.lock().get_mut(host_id) {
            if host.generation == generation {
                host.state = None;
            }
        }
    }

    fn ensure(&self, alias: &str, path: &str) -> Result<Ensured, LinkError> {
        hello_list::ensure(&self.env.talk(), alias, path).map_err(LinkError::Path)
    }

    fn open(&self, alias: &str, bridges: &Arc<AtomicUsize>) -> Result<Opened, LinkError> {
        let env = &self.env;
        (env.session)(alias).map_err(LinkError::Session)?;
        let located = locate::locate_with(
            &*env.make,
            alias,
            &env.version,
            &*env.expected,
            env.deadline,
        )
        .map_err(|e| LinkError::Path(HelloListError::Locate(e)))?;
        let path = match located {
            Located::Ready { path, .. } => path,
            other => return Err(LinkError::NotReady(hello_list::for_webview(other))),
        };
        // O binário que a ponte roda é só o desta versão no lugar de sempre
        // (gate do #515: o `BridgeDial.path` não se valida sozinho).
        if locate::candidate_path(&env.version).as_deref() != Some(path.as_str()) {
            return Err(LinkError::Path(HelloListError::Locate(
                LocateError::Malformed {
                    detail: "caminho do binário fora do lugar".into(),
                },
            )));
        }
        match hooks::locate_hooks_with(&*env.make, alias, &env.hooks, env.deadline)
            .map_err(|e| LinkError::Path(HelloListError::Locate(e)))?
        {
            HooksLocated::Ready { .. } => {}
            other => return Err(LinkError::HooksNotReady(other)),
        }

        let mut ensured = self.ensure(alias, &path)?;
        let mut retried = false;
        loop {
            let forward = ForwardGuard::open(env, alias, &ensured.socket)?;
            let connector = Connector::Forwarded(forward.local().to_path_buf());
            match DaemonClient::connect_via(connector, env.spawn_timeout) {
                Ok(client) => {
                    return Ok(Opened {
                        client,
                        via: Via::Forward,
                        ensured,
                        forward: Some(forward),
                    })
                }
                // O daemon pode ter saído ocioso logo depois do `ensure`.
                Err(OpenError::Closed(_)) if !retried => {
                    retried = true;
                    drop(forward);
                    ensured = self.ensure(alias, &path)?;
                }
                // De novo: o servidor recusa o túnel (gate do #505).
                Err(OpenError::Closed(_)) => break,
                Err(OpenError::Failed(e)) => {
                    return Err(LinkError::Path(HelloListError::Daemon(e)))
                }
            }
        }

        let mut retried = false;
        loop {
            let dial = CountedBridge {
                inner: BridgeDial {
                    make: Arc::clone(&env.make),
                    alias: alias.to_string(),
                    path: path.clone(),
                    socket: ensured.socket.clone(),
                },
                count: Arc::clone(bridges),
            };
            match DaemonClient::connect_via(Connector::Bridge(Arc::new(dial)), env.spawn_timeout) {
                Ok(client) => {
                    return Ok(Opened {
                        client,
                        via: Via::Bridge,
                        ensured,
                        forward: None,
                    })
                }
                Err(OpenError::Failed(e)) if is_bridge_limit(&e) => {
                    return Err(LinkError::BridgeLimit)
                }
                // O `ensure` não estica a vida do daemon (gate do #511).
                Err(OpenError::Closed(_)) if !retried => {
                    retried = true;
                    ensured = self.ensure(alias, &path)?;
                }
                Err(OpenError::Closed(why)) => {
                    return Err(LinkError::Path(HelloListError::StreamLocalRefused {
                        bridge: why,
                    }))
                }
                Err(OpenError::Failed(e)) => {
                    return Err(LinkError::Path(HelloListError::Daemon(e)))
                }
            }
        }
    }
}

/// O registro dos links, um por host (`host_id` do banco; `alias` o do
/// `tyba.conf`).
#[derive(Clone)]
pub struct Links {
    inner: Arc<Inner>,
}

impl Links {
    /// `sink` recebe cada [`LinkEvent`] (no app: `emit(EVENT_LINK, …)`).
    pub fn new(env: LinkEnv, sink: impl Fn(LinkEvent) + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(Inner {
                env,
                sink: Arc::new(sink),
                hosts: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// O link de pé do host, ou um novo. Sem laço de reconexão: cada
    /// chamada é uma tentativa (o bloco 5 decide quando chamar).
    pub fn connect(&self, host_id: &str, alias: &str) -> Result<Arc<Link>, LinkError> {
        let (gate, bridges) = {
            let mut hosts = self.inner.hosts.lock();
            let host = hosts.entry(host_id.to_string()).or_default();
            if let Some(link) = host.live() {
                return Ok(link);
            }
            (Arc::clone(&host.gate), Arc::clone(&host.bridges))
        };
        let _one = gate.lock();
        if let Some(link) = self.inner.hosts.lock().get(host_id).and_then(Host::live) {
            return Ok(link);
        }

        self.inner.set(host_id, LinkState::Connecting, None);
        let opened = match self.inner.open(alias, &bridges) {
            Ok(opened) => opened,
            Err(e) => {
                self.inner.set(host_id, LinkState::Down, None);
                return Err(e);
            }
        };

        let (link, replaced) = {
            let mut hosts = self.inner.hosts.lock();
            let host = hosts.entry(host_id.to_string()).or_default();
            let id = opened.client.daemon_id();
            let replaced = host.daemon.is_some_and(|before| before != id);
            host.daemon = Some(id);
            host.generation += 1;
            let link = Arc::new(Link {
                host_id: host_id.to_string(),
                generation: host.generation,
                via: opened.via,
                socket: opened.ensured.socket,
                also: opened.ensured.also,
                replaced,
                bridges,
                registry: Arc::downgrade(&self.inner),
                client: opened.client,
                _forward: opened.forward,
            });
            host.current = Arc::downgrade(&link);
            (link, replaced)
        };
        if replaced {
            self.inner.set(host_id, LinkState::Gone, None);
        }
        self.inner.set(host_id, LinkState::Up, Some(link.via));

        let registry = Arc::downgrade(&self.inner);
        let (host, generation) = (host_id.to_string(), link.generation);
        link.client.on_close(Arc::new(move || {
            if let Some(inner) = registry.upgrade() {
                inner.closed(&host, generation);
            }
        }));
        Ok(link)
    }

    pub fn state(&self, host_id: &str) -> Option<LinkState> {
        self.inner.hosts.lock().get(host_id).and_then(|h| h.state)
    }

    /// Conexões pela ponte vivas no host (controle + dados).
    pub fn bridge_connections(&self, host_id: &str) -> usize {
        self.inner
            .hosts
            .lock()
            .get(host_id)
            .map_or(0, |h| h.bridges.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::client::PtyPair;
    use crate::remote::hello_list::tests::{
        chmod, pump, remote_spawn, short_dir, wait_for, Daemon, FakeHost,
    };
    use portable_pty::PtySize;
    use std::time::Instant;
    use tyba_ptyd::protocol::Sweep;
    use uuid::Uuid;

    /// A pasta de hooks deste build, `Ready`, no `$HOME` do host falso. No
    /// `Drop` a pasta volta a 0700 (senão o `TempDir` não apaga).
    struct Hooks(PathBuf);

    impl Hooks {
        fn place(host: &FakeHost) -> Self {
            let set = HookSet::current();
            let dir = host.home.path().join(set.path());
            std::fs::create_dir(&dir).unwrap();
            for (name, body) in set.files() {
                let file = dir.join(name);
                std::fs::write(&file, body).unwrap();
                chmod(&file, 0o500);
            }
            chmod(&dir, 0o500);
            Self(dir)
        }
    }

    impl Drop for Hooks {
        fn drop(&mut self) {
            chmod(&self.0, 0o700);
        }
    }

    type Events = Arc<Mutex<Vec<LinkEvent>>>;

    fn env_of(host: &FakeHost) -> LinkEnv {
        let ssh = host.ssh.clone();
        let sha = host.binary_sha;
        LinkEnv {
            make: Arc::new(move || Command::new(&ssh)),
            forward_dir: host.forward_dir.path().to_path_buf(),
            version: "9.9.9".into(),
            deadline: Duration::from_secs(20),
            expected: Arc::new(move |_| Some(sha)),
            hooks: HookSet::current(),
            session: Arc::new(|_| Ok(())),
            spawn_timeout: Duration::from_secs(10),
        }
    }

    fn links_with(env: LinkEnv) -> (Links, Events) {
        let events: Events = Arc::default();
        let seen = Arc::clone(&events);
        (Links::new(env, move |e| seen.lock().push(e)), events)
    }

    fn links(host: &FakeHost) -> (Links, Events) {
        links_with(env_of(host))
    }

    fn states(events: &Events) -> Vec<LinkState> {
        events.lock().iter().map(|e| e.state).collect()
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_state(links: &Links, want: LinkState) {
        wait_until(&format!("estado {want:?}"), || {
            links.state("h1") == Some(want)
        });
    }

    fn wait_bridges(links: &Links, want: usize) {
        wait_until(&format!("{want} pontes"), || {
            links.bridge_connections("h1") == want
        });
    }

    /// O master do host falso cai: o relay de cada forward morre, e as
    /// conexões encaminhadas fecham.
    fn kill_master(host: &FakeHost) {
        for entry in std::fs::read_dir(host.state.path()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("relay-") {
                let pid = std::fs::read_to_string(&path).unwrap();
                Command::new("kill")
                    .args(["-9", pid.trim()])
                    .status()
                    .unwrap();
            }
        }
    }

    const DAEMON_ENV: &str = "TYBA_LINK_TEST_DAEMON";

    /// Um daemon de verdade em outro processo (o pid do `hello` é outro):
    /// este binário de teste rodando só [`daemon_em_outro_processo`].
    struct ChildDaemon {
        child: std::process::Child,
        dir: tempfile::TempDir,
    }

    impl ChildDaemon {
        fn start() -> Self {
            let dir = short_dir("tld");
            let socket = dir.path().join("d.sock");
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "remote::link::tests::daemon_em_outro_processo",
                    "--ignored",
                    "--test-threads=1",
                ])
                .env(DAEMON_ENV, &socket)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            wait_until("o daemon de outro processo subir", || {
                std::os::unix::net::UnixStream::connect(&socket).is_ok()
            });
            Self { child, dir }
        }

        fn socket(&self) -> PathBuf {
            self.dir.path().join("d.sock")
        }

        /// O daemon morre (servidor reiniciado): as conexões dele fecham.
        fn kill(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Drop for ChildDaemon {
        fn drop(&mut self) {
            self.kill();
        }
    }

    #[test]
    #[ignore = "o daemon de outro processo dos testes do link; sozinho não faz nada"]
    fn daemon_em_outro_processo() {
        let Some(socket) = std::env::var_os(DAEMON_ENV) else {
            return;
        };
        let published = tyba_ptyd::endpoint::publish(Path::new(&socket)).unwrap();
        let server = tyba_ptyd::server::Server::new(Arc::new(tyba_ptyd::host::Host::new()));
        server.serve(&published.listener);
    }

    /// Uma sessão no daemon remoto pelo link: o par sem pid.
    fn spawn(link: &Link) -> Result<PtyPair, String> {
        let (master, child) = link
            .client()
            .spawn_remote(
                Uuid::new_v4(),
                remote_spawn("printf pronto; sleep 30"),
                PtySize::default(),
                Sweep::Never,
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(child.process_id(), None);
        assert_eq!(master.process_group_leader(), None);
        Ok((master, child))
    }

    #[test]
    fn pelo_forward_liga_reusa_e_desfaz_no_fim() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, events) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        assert_eq!(link.via(), Via::Forward);
        assert!(!link.replaced());
        assert_eq!(link.ensured().0, daemon.socket().display().to_string());
        assert_eq!(links.state("h1"), Some(LinkState::Up));
        assert_eq!(states(&events), [LinkState::Connecting, LinkState::Up]);
        assert_eq!(events.lock()[1].via, Some(Via::Forward));
        assert!(link.room_for_session().is_ok());
        assert_eq!(links.bridge_connections("h1"), 0);

        let pair = spawn(&link).unwrap();
        let output = pump(pair.0.try_clone_reader().unwrap());
        wait_for(&output, &mut Vec::new(), "pronto");

        // Outra aba do mesmo host: o mesmo link, sem `ensure` novo.
        let again = links.connect("h1", "host-de-teste").unwrap();
        assert!(Arc::ptr_eq(&link, &again));
        assert_eq!(host.ensures(), 1);
        assert_eq!(host.forwards(), 1);

        // Nem o pid remoto nem o socket vão para o `Debug`.
        let debug = format!("{link:?} {:?}", link.client());
        assert!(!debug.contains("d.sock"), "{debug}");
        assert!(!debug.contains(&std::process::id().to_string()), "{debug}");

        drop((pair, again, link));
        assert_eq!(links.state("h1"), None);
        let argv = host.lines("argv");
        assert!(
            argv.last().is_some_and(|l| l.starts_with("-O cancel")),
            "o forward sai com o último link: {argv:?}"
        );
        assert_eq!(states(&events), [LinkState::Connecting, LinkState::Up]);
    }

    #[test]
    fn queda_do_master_e_down_e_a_volta_no_mesmo_daemon_e_up() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, events) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        kill_master(&host);
        wait_state(&links, LinkState::Down);
        // Nada se refaz sozinho.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(host.ensures(), 1);
        assert_eq!(
            states(&events),
            [LinkState::Connecting, LinkState::Up, LinkState::Down]
        );

        // A volta (bloco 5): o mesmo daemon, sem `Gone`.
        drop(link);
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(!link.replaced());
        assert_eq!(states(&events)[3..], [LinkState::Connecting, LinkState::Up]);
        link.client().list().unwrap();
    }

    #[test]
    fn daemon_trocado_e_gone_e_o_link_novo_fica_de_pe() {
        let mut first = ChildDaemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&first.socket(), "9.9.9");
        let (links, events) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        first.kill();
        wait_state(&links, LinkState::Down);
        drop(link);

        // O servidor reiniciou: o `ensure` sobe outro daemon.
        let second = ChildDaemon::start();
        host.ensure_says(&second.socket(), "9.9.9");
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(link.replaced());
        assert_eq!(
            states(&events)[3..],
            [LinkState::Connecting, LinkState::Gone, LinkState::Up]
        );
        assert_eq!(links.state("h1"), Some(LinkState::Up));
        assert!(link.client().list().unwrap().is_empty());

        // O próximo link do mesmo daemon não é "trocado".
        drop(link);
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(!link.replaced());
    }

    /// Servidor sem StreamLocal: o forward dá EOF duas vezes, a ponte liga e
    /// conta a conexão de controle. O daemon que morre derruba o link.
    #[test]
    fn sem_streamlocal_vai_pela_ponte_e_cai_com_o_daemon() {
        let mut daemon = ChildDaemon::start();
        let host = FakeHost::new("eof");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, events) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        assert_eq!(link.via(), Via::Bridge);
        assert_eq!(events.lock().last().unwrap().via, Some(Via::Bridge));
        assert_eq!(host.ensures(), 2, "o primeiro EOF refaz o ensure");
        assert_eq!(host.bridges(), 1);
        assert_eq!(links.bridge_connections("h1"), 1);
        assert_eq!(
            host.lines("bridge-argv"),
            [format!(
                "_remote bridge --socket {}",
                daemon.socket().display()
            )]
        );

        daemon.kill();
        wait_state(&links, LinkState::Down);
        drop(link);
        wait_bridges(&links, 0);
    }

    /// Decisão 12: controle + dados pela ponte, a 8ª conexão é recusada com
    /// `remote.bridge_limit`, e a vaga volta quando uma sessão sai.
    #[test]
    fn teto_da_ponte_recusa_a_oitava_conexao() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        let mut pairs: Vec<_> = (0..BRIDGE_LIMIT - 1)
            .map(|_| spawn(&link).unwrap())
            .collect();
        assert_eq!(links.bridge_connections("h1"), BRIDGE_LIMIT);
        let refused = link.room_for_session().unwrap_err();
        assert_eq!(refused.to_app_error().code, "remote.bridge_limit");

        // Quem não pergunta antes recebe a recusa do próprio `attach`, sem
        // ssh a mais, e o processo que nasceu lá é morto.
        let before = host.bridges();
        let Err(err) = spawn(&link) else {
            panic!("a oitava conexão passou")
        };
        assert!(is_bridge_limit(&err), "{err}");
        assert_eq!(host.bridges(), before, "nenhum ssh a mais");
        assert_eq!(links.bridge_connections("h1"), BRIDGE_LIMIT);
        wait_until("o processo recusado morre lá", || {
            link.client()
                .list()
                .unwrap()
                .iter()
                .filter(|p| p.exited.is_none())
                .count()
                == BRIDGE_LIMIT - 1
        });

        // Uma sessão sai: a ponte dos dados dela sai junto, e cabe outra.
        let (_, mut child) = pairs.pop().unwrap();
        child.kill().unwrap();
        wait_bridges(&links, BRIDGE_LIMIT - 1);
        assert!(link.room_for_session().is_ok());
        let pair = spawn(&link).unwrap();
        assert_eq!(links.bridge_connections("h1"), BRIDGE_LIMIT);
        drop(pair);
        for (_, mut child) in pairs {
            child.kill().unwrap();
        }
        drop(daemon);
    }

    #[test]
    fn host_de_senha_sem_master_e_erro_sem_ssh() {
        let host = FakeHost::new("relay");
        let mut env = env_of(&host);
        env.session =
            Arc::new(|alias| Err(AppError::new("ssh.password_needs_session").with("alias", alias)));
        let (links, events) = links_with(env);
        let err = links.connect("h1", "host-de-teste").unwrap_err();
        assert_eq!(err.to_app_error().code, "ssh.password_needs_session");
        assert!(host.lines("argv").is_empty(), "nenhum ssh rodou");
        assert_eq!(states(&events), [LinkState::Connecting, LinkState::Down]);
    }

    #[test]
    fn sem_hooks_deste_build_nao_liga() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);
        let err = links.connect("h1", "host-de-teste").unwrap_err();
        assert!(
            matches!(err, LinkError::HooksNotReady(HooksLocated::Missing)),
            "{err:?}"
        );
        assert_eq!(err.to_app_error().code, "remote.hooks_not_ready");
        assert_eq!(host.ensures(), 0, "só as conferências rodaram");
        assert_eq!(links.state("h1"), Some(LinkState::Down));
    }

    #[test]
    fn binario_que_nao_e_ready_nao_liga() {
        let host = FakeHost::new("relay").without_binary();
        let _hooks = Hooks::place(&host);
        let (links, _) = links(&host);
        let err = links.connect("h1", "host-de-teste").unwrap_err();
        assert!(
            matches!(err, LinkError::NotReady(Located::Missing { .. })),
            "{err:?}"
        );
        assert_eq!(err.to_app_error().code, "remote.not_ready");
        assert_eq!(host.ensures(), 0);
    }

    #[test]
    fn recusa_do_teto_atravessa_a_redacao() {
        let told = crate::session::redact::redact(BRIDGE_LIMIT_REASON);
        assert!(is_bridge_limit(&told));
        assert!(BRIDGE_LIMIT_REASON.contains(&BRIDGE_LIMIT.to_string()));
    }
}
