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
//! `ensure` de agora. Um host esquecido ([`Links::forget`]: destino mudado,
//! host apagado, "Remover do servidor") larga o registro e o forward do
//! #505, e os links velhos dele não abrem conexão nova: o próximo
//! [`Links::connect`] confere tudo de novo.
//!
//! Queda: a conexão de controle que cai (EOF, erro) põe o host em
//! [`LinkState::Down`] e emite o evento. Nada se refaz sozinho: quem volta
//! é o bloco 5, chamando [`Links::connect`] de novo. A volta compara o
//! daemon do `hello` com o do link anterior DO MESMO HOST ([`DaemonId`],
//! opaco), pelo socket do `ensure` e pelo `also` (Linux sem linger: o de
//! mesa passou a servir e o de antes segue vivo ao lado). Nenhum dos dois
//! é o de antes: [`LinkState::Gone`] (as sessões de antes não existem mais)
//! e o link novo segue de pé. O pid remoto nunca sai do cliente.
//!
//! Tailnet (T6): o mesmo registro serve um aparelho pareado pelo tailnet
//! ([`Links::connect_tailnet`]). Sem `locate`, `ensure`, forward nem ponte:
//! o conector é o [`Connector::Tailnet`] de quem chama
//! (`tailnet::connect::TailnetDial`), o link não tem `via` nem os campos do
//! SSH (binário, socket, conta), e o spawn vai por
//! `DaemonClient::spawn_tailnet` (quem monta é o portão de lá). Queda, volta,
//! `Gone` (outro daemon) e os `spawn` sem dono seguem o caminho do SSH.
//!
//! Teto da ponte (decisão 12): cada conexão pela ponte é um `ssh` exec no
//! master, e o `MaxSessions` do sshd é 10 por conexão (com as abas SSH e o
//! SFTP do host). A conta é por host, de todas as gerações do link, e só de
//! ponte viva (o `ssh` que saiu devolve a vaga, mesmo com o par velho
//! segurado): controle e dados. 7 abas + a de controle = [`BRIDGE_LIMIT`];
//! a conexão seguinte (a 8ª aba) é recusada com `remote.bridge_limit`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

use super::bridge::{Bridge, BridgeDial};
use super::hello_list::{self, Ensured, HelloListError, RemoteAccount, Via};
use super::hooks::{self, HookSet, HooksLocated};
use super::locate::{self, LocateError, Located, Target};
use crate::daemon::client::{Connector, DaemonClient, DaemonId, Dial, Keep, OpenError};
use crate::error::AppError;
use crate::ssh::stream_forward::{self, StreamForward};

/// O evento de cada mudança de estado de um host.
pub const EVENT_LINK: &str = "remote://link";

/// Conexões pela ponte vivas por host: 7 abas + a de controle. A seguinte é
/// recusada.
pub const BRIDGE_LIMIT: usize = 8;

/// O texto da recusa pelo teto, que volta como erro do [`Dial`] (e do
/// `spawn` do cliente): [`is_bridge_limit`] o reconhece.
const BRIDGE_LIMIT_REASON: &str = "a ponte por stdio deste host já usa 8 conexões (7 abas \
     e a de controle; o MaxSessions do sshd é 10 por conexão, com as abas SSH \
     e o SFTP). Feche uma aba do daemon ou peça para ligar \
     AllowStreamLocalForwarding no servidor";

/// O espaço de nomes dos aparelhos do tailnet no registro: o `host_id` do
/// SSH vem do banco e nunca tem este prefixo, e o do tailnet sempre tem. Um
/// não cai no link do outro ([`Links::connect`] e [`Links::connect_tailnet`]
/// recusam o id do outro tipo, e o reuso confere o tipo do cliente).
pub const TAILNET_PREFIX: &str = "tailnet:";

/// Se `host_id` é de um aparelho do tailnet ([`TAILNET_PREFIX`]).
pub fn is_tailnet_id(host_id: &str) -> bool {
    host_id.starts_with(TAILNET_PREFIX)
}

/// A recusa de um `host_id` do tipo errado (o do SSH no tailnet, ou o
/// contrário).
const WRONG_KIND: &str = "host_id de outro tipo de link";

/// A recusa de um link de host esquecido.
const FORGOTTEN_REASON: &str = "o host mudou de destino ou o daemon foi removido: \
     este link não abre conexão nova";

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
    /// Ninguém segura mais o link (ou o host foi esquecido): forward
    /// desfeito e conexão de controle fechada.
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEvent {
    pub host_id: String,
    pub state: LinkState,
    /// Por onde o link do SSH subiu: só no `Up` de um host SSH. `None` em
    /// todo o resto, inclusive no `Up` de um aparelho do tailnet (que não
    /// tem forward nem ponte).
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
    /// A pasta do agente deste build (`agent-<id>`, shims `claude`/`codex`)
    /// não está `Ready`, com o `pre-push` pronto (decisão 11 da fase 2).
    AgentNotReady(HooksLocated),
    /// `locate`, `ensure`, forward, ponte ou `hello` falharam.
    Path(HelloListError),
    /// A conexão passaria do [`BRIDGE_LIMIT`].
    BridgeLimit,
    /// O host foi esquecido ([`Links::forget`]) no meio.
    Forgotten,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(e) => write!(f, "{e}"),
            Self::NotReady(located) => write!(f, "o tyba-ptyd não está pronto: {located:?}"),
            Self::HooksNotReady(hooks) => {
                write!(f, "os hooks do TYBA não estão prontos no host: {hooks:?}")
            }
            Self::AgentNotReady(agent) => write!(
                f,
                "a pasta do agente do TYBA (claude/codex) não está pronta no host: {agent:?}"
            ),
            Self::Path(e) => write!(f, "{e}"),
            Self::BridgeLimit => f.write_str(BRIDGE_LIMIT_REASON),
            Self::Forgotten => f.write_str(FORGOTTEN_REASON),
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
            Self::AgentNotReady(_) => AppError::new("remote.agent_not_ready").with(
                "detail",
                crate::session::redact::redact(&self.to_string()).into_owned(),
            ),
            Self::BridgeLimit => AppError::new("remote.bridge_limit")
                .with("limit", BRIDGE_LIMIT.to_string())
                .with("detail", BRIDGE_LIMIT_REASON),
            Self::Forgotten => AppError::new("remote.link_forgotten"),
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
    /// A pasta do agente (`agent-<id>`), exigida como a de hooks.
    pub agent: HookSet,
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
            agent: HookSet::agent(),
            session: Arc::new(crate::ssh::command::require_session_if_password),
            spawn_timeout: Duration::from_secs(20),
        })
    }

    fn talk<'a>(&'a self, host: &'a str) -> hello_list::Env<'a> {
        hello_list::Env {
            make: &*self.make,
            host,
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
    fn open(env: &LinkEnv, host: &str, alias: &str, remote: &str) -> Result<Self, LinkError> {
        let fwd = stream_forward::forward_in(&*env.make, &env.forward_dir, host, alias, remote)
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

/// As pontes de um host, para a conta do teto.
type Bridges = Arc<Mutex<Vec<Weak<Bridge>>>>;

/// Quantas pontes do host seguem vivas: largadas ou com o `ssh` que saiu
/// (master caiu, daemon morreu) saem da conta, mesmo com o par velho
/// segurando a ponta.
fn live_bridges(bridges: &mut Vec<Weak<Bridge>>) -> usize {
    bridges.retain(|bridge| bridge.upgrade().is_some_and(|b| b.alive()));
    bridges.len()
}

/// A ponte que conta: cada conexão confere a vaga e sobe o `ssh` sob a
/// trava da conta, e entra nela até o `ssh` sair.
struct CountedBridge {
    inner: BridgeDial,
    bridges: Bridges,
    forgotten: Arc<AtomicBool>,
}

impl Dial for CountedBridge {
    fn dial(&self) -> Result<(std::os::unix::net::UnixStream, Keep), String> {
        if self.forgotten.load(Ordering::SeqCst) {
            return Err(FORGOTTEN_REASON.into());
        }
        let mut bridges = self.bridges.lock();
        if live_bridges(&mut bridges) >= BRIDGE_LIMIT {
            return Err(BRIDGE_LIMIT_REASON.into());
        }
        let bridge = self.inner.open()?;
        bridges.push(Arc::downgrade(&bridge));
        drop(bridges);
        let stream = bridge.stream().try_clone().map_err(|e| e.to_string())?;
        Ok((stream, bridge))
    }
}

/// Um cliente de pé para o daemon de um host. Quem abre sessão nele segura
/// o `Arc<Link>` enquanto a sessão viver: o último a largar fecha a conexão
/// de controle e desfaz o forward (os pares do cliente sozinhos não seguram
/// nada disso).
pub struct Link {
    host_id: String,
    generation: u64,
    /// `None` no tailnet.
    via: Option<Via>,
    /// O binário conferido pelo `locate` (`Ready`), relativo ao `$HOME`.
    bin: String,
    socket: String,
    also: Option<String>,
    account: Option<RemoteAccount>,
    login_home: Option<String>,
    replaced: bool,
    bridges: Bridges,
    forgotten: Arc<AtomicBool>,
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

    /// Por onde o SSH chega ao daemon; `None` no tailnet.
    pub fn via(&self) -> Option<Via> {
        self.via
    }

    /// O socket do daemon deste link e o outro que o `ensure` disse (nunca
    /// para log nem banco).
    pub fn ensured(&self) -> (&str, Option<&str>) {
        (&self.socket, self.also.as_deref())
    }

    /// A conta de lá, como o `ensure` a leu (`None`: o servidor não a lê).
    pub fn account(&self) -> Option<&RemoteAccount> {
        self.account.as_ref()
    }

    /// O `$HOME` do login do `ssh`, onde os hooks deste build foram
    /// conferidos (`locate_hooks` em `Ready` antes de o link subir): o
    /// `core.hooksPath` da sessão sai daqui.
    pub fn hooks_home(&self) -> Option<&str> {
        self.login_home.as_deref()
    }

    /// O `tyba-ptyd` conferido (`locate` em `Ready` antes de o link subir),
    /// relativo ao [`Self::hooks_home`]: o `TYBA_BIN` da sessão sai daqui.
    pub fn bin(&self) -> &str {
        &self.bin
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
        if self.forgotten.load(Ordering::SeqCst) {
            return Err(LinkError::Forgotten);
        }
        if self.via == Some(Via::Bridge) && live_bridges(&mut self.bridges.lock()) >= BRIDGE_LIMIT {
            return Err(LinkError::BridgeLimit);
        }
        Ok(())
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // Primeiro o estado: o fechamento abaixo chega ao `closed` (pelo
        // `on_close`), que só derruba um link `Up` — sem esta ordem, o link
        // largado viraria `Down` antes de `Released`.
        if let Some(inner) = self.registry.upgrade() {
            inner.released(&self.host_id, self.generation);
        }
        // Sem isto o canal do forward seguraria o daemon de lá (o `-O
        // cancel` não fecha canal aberto).
        let left = self.client.close_control();
        if let (false, Some(inner)) = (left.is_empty(), self.registry.upgrade()) {
            inner.left_behind(
                &self.host_id,
                &self.forgotten,
                self.client.daemon_id(),
                left,
            );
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
    /// As pontes de todas as gerações.
    bridges: Bridges,
    /// Um `connect` de cada vez por host.
    gate: Arc<Mutex<()>>,
    /// Vale para todos os links desta entrada ([`Links::forget`]).
    forgotten: Arc<AtomicBool>,
    /// Os sockets locais dos forwards que os links desta entrada abriram.
    forwards: Vec<PathBuf>,
    /// `spawn` sem dono que um link largado do daemon `daemon` não matou
    /// (a conexão dele já tinha caído): o próximo link do MESMO daemon mata.
    left_behind: Vec<uuid::Uuid>,
}

type Sink = Arc<dyn Fn(LinkEvent) + Send + Sync>;

struct Inner {
    env: LinkEnv,
    sink: Sink,
    hosts: Mutex<HashMap<String, Host>>,
    /// A geração de cada link, única no registro: um link de uma entrada
    /// esquecida nunca se confunde com o da entrada nova do mesmo host.
    generations: AtomicU64,
}

/// O que o caminho de abertura entrega.
struct Opened {
    client: Arc<DaemonClient>,
    via: Option<Via>,
    path: String,
    socket: String,
    also: Option<String>,
    account: Option<RemoteAccount>,
    login_home: Option<String>,
    forward: Option<ForwardGuard>,
}

/// Como uma tentativa num socket acabou mal.
enum Attempt {
    /// Fechou antes do `hello`: refazer o `ensure` ou ir para a ponte.
    Closed(String),
    Link(LinkError),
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

    /// Ninguém mais segura o link `generation` (a conta da ponte e o daemon
    /// de antes ficam).
    fn released(&self, host_id: &str, generation: u64) {
        let released = {
            let mut hosts = self.hosts.lock();
            match hosts.get_mut(host_id) {
                Some(host) if host.generation == generation => {
                    host.state = Some(LinkState::Released);
                    true
                }
                _ => false,
            }
        };
        if released {
            self.emit(host_id, LinkState::Released, None);
        }
    }

    /// O link largado do daemon `daemon` deixou `ids` sem matar. Com um link
    /// de pé no mesmo daemon, ele mata agora; sem, ficam para o próximo
    /// (`connect`). Daemon de outro (host esquecido, daemon trocado): as
    /// sessões dele não existem mais, nada a matar. A entrada tem de ser a
    /// mesma do link largado (`forgotten`), não só o mesmo pid: esquecido o
    /// host, o destino novo pode ter um daemon de pid igual (gate do 5a). O
    /// `Arc` do link de pé sai da trava antes de qualquer coisa (pode ser o
    /// último).
    fn left_behind(
        &self,
        host_id: &str,
        forgotten: &Arc<AtomicBool>,
        daemon: DaemonId,
        ids: Vec<uuid::Uuid>,
    ) {
        let same =
            |host: &Host| Arc::ptr_eq(&host.forgotten, forgotten) && host.daemon == Some(daemon);
        let current = {
            let hosts = self.hosts.lock();
            match hosts.get(host_id).filter(|h| same(h)) {
                Some(host) => host.current.upgrade(),
                None => return,
            }
        };
        // Um link que caiu e ainda é segurado não tem por onde matar. O
        // `Arc` dele cai aqui, fora da trava.
        match current {
            Some(link) if !link.client.is_closed() => kill_left_behind(link, ids),
            other => {
                drop(other);
                if let Some(host) = self.hosts.lock().get_mut(host_id).filter(|h| same(h)) {
                    host.left_behind.extend(ids);
                }
            }
        }
    }

    /// O link de pé do host, se há. O `Arc` recusado cai FORA da trava
    /// `hosts`: pode ser o último, e o `Drop` dele pede a trava e roda o
    /// `-O cancel`.
    fn reuse(&self, host_id: &str) -> Option<Arc<Link>> {
        let candidate = self
            .hosts
            .lock()
            .get(host_id)
            .filter(|host| host.state == Some(LinkState::Up))
            .and_then(|host| host.current.upgrade());
        // Nunca o link de outro tipo: o `host_id` do tailnet tem prefixo
        // próprio, e o tipo do cliente tem de bater com ele.
        candidate.filter(|link| {
            link.client.is_tailnet() == is_tailnet_id(host_id)
                && !link.client.is_closed()
                && !link.forgotten.load(Ordering::SeqCst)
        })
    }

    fn ensure(&self, host: &str, alias: &str, path: &str) -> Result<Ensured, LinkError> {
        hello_list::ensure(&self.env.talk(host), alias, path).map_err(LinkError::Path)
    }

    /// Um cliente para o daemon de `socket`, pelo forward ou pela ponte.
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &self,
        host: &str,
        alias: &str,
        path: &str,
        socket: &str,
        via: Via,
        bridges: &Bridges,
        forgotten: &Arc<AtomicBool>,
    ) -> Result<(Arc<DaemonClient>, Option<ForwardGuard>), Attempt> {
        let env = &self.env;
        let (connector, forward) = match via {
            Via::Forward => {
                let forward =
                    ForwardGuard::open(env, host, alias, socket).map_err(Attempt::Link)?;
                (
                    Connector::Forwarded(forward.local().to_path_buf()),
                    Some(forward),
                )
            }
            Via::Bridge => (
                Connector::Bridge(Arc::new(CountedBridge {
                    inner: BridgeDial {
                        make: Arc::clone(&env.make),
                        alias: alias.to_string(),
                        path: path.to_string(),
                        socket: socket.to_string(),
                    },
                    bridges: Arc::clone(bridges),
                    forgotten: Arc::clone(forgotten),
                })),
                None,
            ),
        };
        match DaemonClient::connect_via(connector, env.spawn_timeout) {
            Ok(client) => {
                client.refuse_new_connections(Arc::clone(forgotten));
                Ok((client, forward))
            }
            Err(OpenError::Closed(why)) => Err(Attempt::Closed(why)),
            Err(OpenError::Failed(e)) if is_bridge_limit(&e) => {
                Err(Attempt::Link(LinkError::BridgeLimit))
            }
            Err(OpenError::Failed(e)) if e.contains(FORGOTTEN_REASON) => {
                Err(Attempt::Link(LinkError::Forgotten))
            }
            Err(OpenError::Failed(e)) => {
                Err(Attempt::Link(LinkError::Path(HelloListError::Daemon(e))))
            }
        }
    }

    fn open(
        &self,
        host: &str,
        alias: &str,
        bridges: &Bridges,
        forgotten: &Arc<AtomicBool>,
    ) -> Result<Opened, LinkError> {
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
        // O `pre-push` e, depois, a pasta do agente (decisão 11 da fase 2),
        // cada um com o seu erro: a tela diz o que falta de verdade.
        type NotReady = fn(HooksLocated) -> LinkError;
        let checks: [(&HookSet, NotReady); 2] = [
            (&env.hooks, LinkError::HooksNotReady),
            (&env.agent, LinkError::AgentNotReady),
        ];
        for (set, not_ready) in checks {
            match hooks::locate_hooks_with(&*env.make, alias, set, env.deadline)
                .map_err(|e| LinkError::Path(HelloListError::Locate(e)))?
            {
                HooksLocated::Ready { .. } => {}
                other => return Err(not_ready(other)),
            }
        }

        let mut ensured = self.ensure(host, alias, &path)?;
        let mut via = Via::Forward;
        let mut retried = false;
        loop {
            match self.attempt(host, alias, &path, &ensured.socket, via, bridges, forgotten) {
                Ok((client, forward)) => {
                    return Ok(Opened {
                        client,
                        via: Some(via),
                        path,
                        account: ensured.account(),
                        login_home: ensured.login_home(),
                        socket: ensured.socket,
                        also: ensured.also,
                        forward,
                    })
                }
                // O daemon pode ter saído ocioso logo depois do `ensure`
                // (e o `ensure` não estica a vida dele, gate do #511).
                Err(Attempt::Closed(_)) if !retried => {
                    retried = true;
                    ensured = self.ensure(host, alias, &path)?;
                }
                // De novo no forward: o servidor recusa o túnel (gate do
                // #505). Vai pela ponte, com o mesmo `ensure`.
                Err(Attempt::Closed(_)) if via == Via::Forward => {
                    via = Via::Bridge;
                    retried = false;
                }
                Err(Attempt::Closed(why)) => {
                    return Err(LinkError::Path(HelloListError::StreamLocalRefused {
                        bridge: why,
                    }))
                }
                Err(Attempt::Link(e)) => return Err(e),
            }
        }
    }

    /// O `ensure` disse outro daemon que o de antes, mas há o `also` (Linux
    /// sem linger: o TYBA de mesa passou a servir e o daemon de antes segue
    /// vivo ao lado). Se o do `also` é o de antes, o link vai para ele.
    fn prefer_before(
        &self,
        host: &str,
        alias: &str,
        opened: Opened,
        before: Option<DaemonId>,
        bridges: &Bridges,
        forgotten: &Arc<AtomicBool>,
    ) -> Opened {
        let (Some(before), Some(also), Some(via)) = (before, opened.also.clone(), opened.via)
        else {
            return opened;
        };
        if opened.client.daemon_id() == before {
            return opened;
        }
        match self.attempt(host, alias, &opened.path, &also, via, bridges, forgotten) {
            Ok((client, forward)) if client.daemon_id() == before => {
                opened.client.close_control();
                Opened {
                    client,
                    forward,
                    also: Some(opened.socket.clone()),
                    socket: also,
                    ..opened
                }
            }
            Ok((client, _)) => {
                client.close_control();
                opened
            }
            Err(_) => opened,
        }
    }
}

/// Mata `ids` pelo cliente de `link` numa thread: é rede, e quem chama
/// pode estar no `Drop` de outro link.
fn kill_left_behind(link: Arc<Link>, ids: Vec<uuid::Uuid>) {
    let _ = std::thread::Builder::new()
        .name("tyba-remote-left-behind".into())
        .spawn(move || link.client.kill_left_behind(ids));
}

/// O registro dos links, um por host (`host_id` do banco; `alias` o do
/// `tyba.conf`). No app vive no estado do Tauri (`app.state::<Links>()`).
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
                generations: AtomicU64::new(1),
            }),
        }
    }

    /// O link de pé do host, se há; nunca abre um.
    pub fn live(&self, host_id: &str) -> Option<Arc<Link>> {
        self.inner.reuse(host_id)
    }

    /// O link de pé do host, ou um novo. Sem laço de reconexão: cada
    /// chamada é uma tentativa (o bloco 5 decide quando chamar).
    pub fn connect(&self, host_id: &str, alias: &str) -> Result<Arc<Link>, LinkError> {
        if is_tailnet_id(host_id) {
            return Err(LinkError::Path(HelloListError::Daemon(WRONG_KIND.into())));
        }
        self.connect_by(host_id, |inner, bridges, forgotten, before| {
            let opened = inner.open(host_id, alias, bridges, forgotten)?;
            Ok(inner.prefer_before(host_id, alias, opened, before, bridges, forgotten))
        })
    }

    /// O link de pé com o aparelho `host_id` do tailnet (T6, sempre com o
    /// prefixo [`TAILNET_PREFIX`]), ou um novo pelo `dial` (o `TailnetDial`
    /// do aparelho pareado). Mesmo registro, mesmos estados e a mesma volta
    /// do SSH; ver o topo do módulo.
    pub fn connect_tailnet(
        &self,
        host_id: &str,
        dial: Arc<dyn Dial>,
    ) -> Result<Arc<Link>, LinkError> {
        if !is_tailnet_id(host_id) {
            return Err(LinkError::Path(HelloListError::Daemon(WRONG_KIND.into())));
        }
        self.connect_by(host_id, |inner, _, forgotten, _| {
            let client = match DaemonClient::connect_via(
                Connector::Tailnet(dial),
                inner.env.spawn_timeout,
            ) {
                Ok(client) => client,
                Err(e) => return Err(LinkError::Path(HelloListError::Daemon(String::from(e)))),
            };
            client.refuse_new_connections(Arc::clone(forgotten));
            Ok(Opened {
                client,
                via: None,
                path: String::new(),
                socket: String::new(),
                also: None,
                account: None,
                login_home: None,
                forward: None,
            })
        })
    }

    fn connect_by(
        &self,
        host_id: &str,
        open: impl FnOnce(
            &Inner,
            &Bridges,
            &Arc<AtomicBool>,
            Option<DaemonId>,
        ) -> Result<Opened, LinkError>,
    ) -> Result<Arc<Link>, LinkError> {
        if let Some(link) = self.inner.reuse(host_id) {
            return Ok(link);
        }
        let gate = Arc::clone(
            &self
                .inner
                .hosts
                .lock()
                .entry(host_id.to_string())
                .or_default()
                .gate,
        );
        let _one = gate.lock();
        if let Some(link) = self.inner.reuse(host_id) {
            return Ok(link);
        }
        let (bridges, forgotten, before) = {
            let mut hosts = self.inner.hosts.lock();
            let host = hosts.entry(host_id.to_string()).or_default();
            // Um link ainda segurado e não reusado caiu (R2 5c, condição do
            // #518): o forward dele morreu com o master, e o registro do
            // #505 o daria de novo (`Connection refused`). O link novo refaz
            // o forward; o cancel do velho não toca no registro novo.
            if host.current.strong_count() > 0 {
                for local in &host.forwards {
                    stream_forward::invalidate(local);
                }
            }
            (
                Arc::clone(&host.bridges),
                Arc::clone(&host.forgotten),
                host.daemon,
            )
        };

        self.inner.set(host_id, LinkState::Connecting, None);
        let opened = match open(&self.inner, &bridges, &forgotten, before) {
            Ok(opened) => opened,
            Err(e) => {
                self.inner.set(host_id, LinkState::Down, None);
                return Err(e);
            }
        };
        let left_over;
        let link = {
            let mut hosts = self.inner.hosts.lock();
            // A entrada tem de ser a mesma que o `connect` leu: esquecida e
            // recriada no meio (o `forget` tira a entrada antes de marcar o
            // `forgotten`), a nova herdaria o daemon do destino antigo.
            let host = match hosts.get_mut(host_id) {
                Some(host) if Arc::ptr_eq(&host.forgotten, &forgotten) => host,
                _ => {
                    drop(hosts);
                    opened.client.close_control();
                    drop(opened);
                    return Err(LinkError::Forgotten);
                }
            };
            let id = opened.client.daemon_id();
            let replaced = host.daemon.is_some_and(|before| before != id);
            host.daemon = Some(id);
            // De outro daemon, as sessões deixadas não existem mais.
            let left = std::mem::take(&mut host.left_behind);
            left_over = (!replaced).then_some(left).filter(|l| !l.is_empty());
            host.generation = self.inner.generations.fetch_add(1, Ordering::SeqCst);
            if let Some(local) = opened.forward.as_ref().map(ForwardGuard::local) {
                if !host.forwards.iter().any(|f| f == local) {
                    host.forwards.push(local.to_path_buf());
                }
            }
            let link = Arc::new(Link {
                host_id: host_id.to_string(),
                generation: host.generation,
                via: opened.via,
                bin: opened.path,
                socket: opened.socket,
                also: opened.also,
                account: opened.account,
                login_home: opened.login_home,
                replaced,
                bridges,
                forgotten,
                registry: Arc::downgrade(&self.inner),
                client: opened.client,
                _forward: opened.forward,
            });
            host.current = Arc::downgrade(&link);
            link
        };
        if link.replaced {
            self.inner.set(host_id, LinkState::Gone, None);
        }
        self.inner.set(host_id, LinkState::Up, link.via);

        if let Some(ids) = left_over {
            kill_left_behind(Arc::clone(&link), ids);
        }

        let registry = Arc::downgrade(&self.inner);
        let (host, generation) = (host_id.to_string(), link.generation);
        link.client.on_close(Arc::new(move || {
            if let Some(inner) = registry.upgrade() {
                inner.closed(&host, generation);
            }
        }));
        Ok(link)
    }

    /// O host mudou de destino, foi apagado, ou o daemon dele foi removido:
    /// a entrada sai do registro, os links dela não abrem conexão nova
    /// (reabertura, `attach`, ponte), e o forward do #505 deles não é
    /// herdado por um link novo. O próximo `connect` confere tudo de novo.
    pub fn forget(&self, host_id: &str) {
        let Some(host) = self.inner.hosts.lock().remove(host_id) else {
            return;
        };
        host.forgotten.store(true, Ordering::SeqCst);
        for local in &host.forwards {
            stream_forward::invalidate(local);
        }
        if host.state.is_some() {
            self.inner.emit(host_id, LinkState::Released, None);
        }
    }

    pub fn state(&self, host_id: &str) -> Option<LinkState> {
        self.inner.hosts.lock().get(host_id).and_then(|h| h.state)
    }

    /// Conexões pela ponte vivas no host (controle + dados).
    pub fn bridge_connections(&self, host_id: &str) -> usize {
        let bridges = match self.inner.hosts.lock().get(host_id) {
            Some(host) => Arc::clone(&host.bridges),
            None => return 0,
        };
        let count = live_bridges(&mut bridges.lock());
        count
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::daemon::client::PtyPair;
    use crate::remote::hello_list::tests::{
        chmod, pump, remote_spawn, short_dir, wait_for, Daemon, FakeHost,
    };
    use portable_pty::PtySize;
    use std::time::Instant;
    use tyba_ptyd::protocol::Sweep;
    use uuid::Uuid;

    /// As pastas de hooks e do agente deste build, `Ready`, no `$HOME` do
    /// host falso. No `Drop` as pastas voltam a 0700 (senão o `TempDir` não
    /// apaga).
    struct Hooks(Vec<PathBuf>);

    impl Hooks {
        fn place(host: &FakeHost) -> Self {
            Self::place_only(host, &[HookSet::current(), HookSet::agent()])
        }

        fn place_only(host: &FakeHost, sets: &[HookSet]) -> Self {
            let dirs = sets
                .iter()
                .map(|set| {
                    let dir = host.home.path().join(set.path());
                    std::fs::create_dir(&dir).unwrap();
                    for (name, body) in set.files() {
                        let file = dir.join(name);
                        std::fs::write(&file, body).unwrap();
                        chmod(&file, 0o500);
                    }
                    chmod(&dir, 0o500);
                    dir
                })
                .collect();
            Self(dirs)
        }
    }

    impl Drop for Hooks {
        fn drop(&mut self) {
            for dir in &self.0 {
                chmod(dir, 0o700);
            }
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
            agent: HookSet::agent(),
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
    fn a_conta_do_ensure_fica_no_link() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says_with_account(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);
        let link = links.connect("h1", "host-de-teste").unwrap();
        let account = link.account().expect("conta de lá");
        assert_eq!(
            (account.user.as_str(), account.home.as_str()),
            ("u", "/home/u")
        );
        assert_eq!(account.shell, "/bin/bash");
        assert!(
            !format!("{link:?}").contains("/home/u"),
            "conta fora do Debug"
        );
    }

    /// Abre uma sessão no daemon pela cadeia do 3b-3, com a conta em `home`
    /// e o `$HOME` do login em `login` (o `None` mantém o do host falso, onde
    /// os hooks estão). Devolve o pool, o id e o aviso de saída.
    type Opened = (
        crate::pty::PtyPool,
        Uuid,
        std::path::PathBuf,
        std::sync::mpsc::Receiver<()>,
        Daemon,
        FakeHost,
        Hooks,
    );

    fn open_on_daemon(home: &std::path::Path, login: Option<&std::path::Path>) -> Opened {
        open_with(home, login, &Agent::default())
    }

    /// O que se faz com o cliente do link antes do spawn.
    type OnLink = Arc<dyn Fn(&Arc<DaemonClient>) + Send + Sync>;

    /// O que muda na sessão do SSH fase 2 (bloco 8): o shell do passwd de
    /// lá, o `tyba-ptyd` de verdade por trás do binário instalado e quem
    /// recebe o `Agent` dos PTYs (o `sink` do `connect_link`).
    #[derive(Default)]
    struct Agent {
        shell: Option<&'static str>,
        real_ptyd: Option<PathBuf>,
        sink: Option<crate::daemon::client::AgentSink>,
        id: Option<Uuid>,
        /// Chamado com o cliente do link antes do spawn (a CLI remota liga
        /// o sink dela aqui, como o `connect_link`).
        on_link: Option<OnLink>,
    }

    fn open_with(home: &std::path::Path, login: Option<&std::path::Path>, agent: &Agent) -> Opened {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let host = match &agent.real_ptyd {
            Some(real) => host.passing_to(real),
            None => host,
        };
        let hooks = Hooks::place(&host);
        // Caminho real: no macOS `/var` é link para `/private/var` e o `$PWD`
        // sai com o real.
        let installed = host.home.path().canonicalize().unwrap();
        let login = login.map_or(installed.clone(), |l| l.to_path_buf());
        host.ensure_says_login(
            &daemon.socket(),
            "9.9.9",
            home,
            &login,
            agent.shell.unwrap_or("/bin/sh"),
        );
        let (links, _) = links(&host);
        let link = links.connect("h1", "host-de-teste").unwrap();
        if let Some(sink) = &agent.sink {
            link.client().set_agent_sink(Arc::clone(sink));
        }
        if let Some(on_link) = &agent.on_link {
            on_link(link.client());
        }
        let id = agent.id.unwrap_or_else(Uuid::new_v4);
        let spawn = crate::remote::spawn::remote_spawn(
            link.account().expect("conta"),
            link.hooks_home().expect("$HOME do login"),
            crate::remote::spawn::RemoteDaemon {
                bin: link.bin(),
                socket: link.ensured().0,
            },
            id,
            false,
        )
        .unwrap();
        let pool = crate::pty::PtyPool::new();
        let app = tauri::test::mock_app();
        let client = Arc::clone(link.client());
        let (exited, exit_seen) = std::sync::mpsc::channel();
        pool.spawn_on_host(
            app.handle().clone(),
            id,
            &client,
            spawn,
            Box::new(link),
            80,
            24,
            &crate::session::SessionKind::Remote {
                host_id: "h1".into(),
            },
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .unwrap();
        (pool, id, login, exit_seen, daemon, host, hooks)
    }

    fn wait_screen(pool: &crate::pty::PtyPool, id: Uuid, want: &str) -> String {
        let started = Instant::now();
        loop {
            let screen = pool.screen_lines(id, 24).unwrap_or_default().join("");
            if screen.contains(want) {
                return screen;
            }
            // Generoso: cada passo destes testes sobe vários processos (git,
            // hooks, python, `tyba-ptyd`), e no runner macOS (3 núcleos, 12
            // threads de teste) 10 s não bastavam. Só custa no teste que já
            // falharia.
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "sem {want:?} na tela: {screen:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// R2 3b-3, a cadeia inteira até o processo de lá: a conta e o `$HOME`
    /// do login vêm do `ensure`, o `remote_spawn` monta o env da decisão 9 e
    /// o PTY nasce no daemon pelo link. Lá chega o env da allowlist, com o
    /// `core.hooksPath` da pasta conferida e nada daqui.
    #[test]
    fn a_sessao_no_daemon_recebe_so_o_env_de_la() {
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let (pool, id, login, _, _daemon, _host, _hooks) = open_on_daemon(&home, None);
        pool.write(
            id,
            b"echo \"[$HOME|$USER|$PWD|$TYBA_SESSION_ID|$GIT_CONFIG_VALUE_0|${TYBA_PANE_TOKEN-sem}]\"\n",
        )
        .unwrap();
        let screen = wait_screen(
            &pool,
            id,
            &format!(
                "[{}|u|{}|{id}|{}/.tyba/remote-server/hooks-",
                home.display(),
                home.display(),
                login.display(),
            ),
        );
        assert!(screen.contains("|sem]"), "token daqui foi junto: {screen}");
        // Fase 2, bloco 5: o binário conferido, a pasta do agente e o socket
        // do daemon do link chegam lá; o `PATH` não ganha a pasta do agente
        // (o perfil de login do sistema pode mexer no resto).
        pool.write(
            id,
            b"echo \"<$TYBA_BIN|$TYBA_WRAPPER_DIR|$TYBA_PTYD_SOCKET>\"; echo \"{$PATH}F\"\"IM\"\n",
        )
        .unwrap();
        let agent = format!("{}/{}", login.display(), HookSet::agent().path());
        wait_screen(
            &pool,
            id,
            &format!(
                "<{}/.tyba/remote-server/tyba-ptyd-9.9.9|{agent}|{}>",
                login.display(),
                _daemon.socket().display(),
            ),
        );
        let screen = wait_screen(&pool, id, "}FIM");
        let path = screen
            .rsplit_once("}FIM")
            .and_then(|(before, _)| before.rsplit_once('{'))
            .map(|(_, path)| path)
            .unwrap_or_default();
        assert!(!path.is_empty() && !path.contains(&agent), "PATH: {path:?}");
        // v7: o nome da aba vai ao daemon de lá pela fila da aba.
        pool.relabel(id, Some("api".into()));
        let lister = DaemonClient::connect(&_daemon.socket()).unwrap();
        let started = Instant::now();
        while lister
            .list()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .and_then(|p| p.label)
            .as_deref()
            != Some("api")
        {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "o nome não chegou lá"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        pool.kill(id).unwrap();
    }

    /// R2 bloco 7 (2ª metade), ponta a ponta no host falso: numa sessão do
    /// daemon de lá, aberta pela cadeia de produção (`ensure` → link →
    /// `remote_spawn` com `with_remote_hooks` → PTY no daemon), `git push
    /// origin HEAD:main` é recusado pelo `pre-push` da pasta conferida, sem
    /// rodar o hook do usuário nem chegar ao remoto; o push para uma branch
    /// passa pelo `pre-push` do usuário (encadeado) e chega.
    #[test]
    fn push_para_main_no_servidor_e_recusado_e_o_hook_do_usuario_encadeia() {
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "init.defaultBranch=work",
                ])
                .args(args)
                .current_dir(dir)
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // O repo do servidor: um `origin` nu e um clone com um commit.
        let origin = home.join("origin.git");
        let work = home.join("work");
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        git(&work, &["init", "-q"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "c"]);
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        // O `pre-push` do usuário: anota o que recebeu.
        let marker = home.join("hook-do-usuario");
        let user_hook = work.join(".git/hooks/pre-push");
        crate::test_exec::write_exec(
            &user_hook,
            0o755,
            format!(
                "#!/bin/sh\n{{ echo \"$1\"; cat; }} > '{}'\n",
                marker.display()
            ),
        );

        let (pool, id, _, _, _daemon, _host, _hooks) = open_on_daemon(&home, None);
        let cd = format!("cd '{}'\n", work.display());
        pool.write(id, cd.as_bytes()).unwrap();
        pool.write(id, b"git push -q origin HEAD:main; echo \"[main:$?]\"\n")
            .unwrap();
        wait_screen(&pool, id, "[main:1]");
        assert!(
            !marker.exists(),
            "o push recusado não chega ao hook do usuário"
        );
        assert!(
            git(&origin, &["for-each-ref", "--format=%(refname)"]).is_empty(),
            "nada chegou ao remoto"
        );

        pool.write(
            id,
            b"git push -q origin HEAD:feature; echo \"[feature:$?]\"\n",
        )
        .unwrap();
        wait_screen(&pool, id, "[feature:0]");
        let seen = std::fs::read_to_string(&marker).expect("o hook do usuário rodou");
        assert!(seen.starts_with("origin\n"), "{seen:?}");
        assert!(seen.contains(" refs/heads/feature "), "{seen:?}");
        assert_eq!(
            git(&origin, &["for-each-ref", "--format=%(refname)"]).trim(),
            "refs/heads/feature"
        );
        pool.kill(id).unwrap();
    }

    /// O `tyba-ptyd` de verdade deste checkout, compilado agora (nada a
    /// fazer quando o `cargo test --workspace` já o compilou; o `cargo test
    /// --lib` do app sozinho não o compila) e copiado para `dir`: a cópia
    /// não muda no meio do teste se outro build relinkar o original.
    pub(crate) fn real_ptyd(dir: &Path) -> PathBuf {
        static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let built = BUILT.get_or_init(|| {
            // `target/debug/deps/<teste>` ou, no layout novo do cargo,
            // `target/debug/build/tyba/<hash>/out/<teste>`: o binário fica
            // em `target/debug`.
            let exe = std::env::current_exe().unwrap();
            let profile = exe
                .ancestors()
                .find(|dir| dir.file_name().is_some_and(|n| n == "debug"))
                .expect("teste fora de target/debug")
                .to_path_buf();
            let cargo = std::env::var_os("CARGO")
                .or_else(|| option_env!("CARGO").map(Into::into))
                .unwrap_or_else(|| "cargo".into());
            let mut build = Command::new(cargo)
                .args(["build", "-q", "-p", "tyba-ptyd", "--bin", "tyba-ptyd"])
                .arg("--manifest-path")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
                .stdin(std::process::Stdio::null())
                .spawn()
                .expect("cargo build do tyba-ptyd");
            let started = Instant::now();
            let status = loop {
                if let Some(status) = build.try_wait().unwrap() {
                    break status;
                }
                if started.elapsed() > Duration::from_secs(600) {
                    let _ = build.kill();
                    panic!("o cargo build do tyba-ptyd passou de 10 min");
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            assert!(status.success(), "cargo build -p tyba-ptyd: {status}");
            let bin = profile.join("tyba-ptyd");
            assert!(bin.is_file(), "sem {}", bin.display());
            bin
        });
        let copy = dir.join("tyba-ptyd");
        crate::test_exec::copy_exec(built, &copy, 0o755);
        copy
    }

    /// O `claude` FALSO do servidor (script sintético; nunca o de verdade,
    /// que chamaria a API): confere que veio pelo `_jail` (`--settings` e
    /// `TYBA_HOSTED`) e, no lugar do modelo, roda os comandos de hook do
    /// `--settings` como o claude: o `PreToolUse` de um `gh pr merge` (só
    /// roda o `gh` se o hook não negar), o de um `git status` e um
    /// `Notification` `agent_needs_input` com uma chave sintética no texto.
    const SERVER_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys

args = sys.argv[1:]
print("[claude-falso]")
if len(args) < 2 or args[0] != "--settings" or os.environ.get("TYBA_HOSTED") != "1":
    print("[sem-jail]")
    sys.exit(3)
hooks = json.loads(args[1])["hooks"]

def hook(event, payload):
    command = hooks[event][0]["hooks"][0]["command"]
    out = subprocess.run(["/bin/sh", "-c", command], input=json.dumps(payload).encode(),
                         capture_output=True, timeout=20)
    return out.returncode, out.stdout.decode()

def denied(out):
    try:
        return json.loads(out)["hookSpecificOutput"]["permissionDecision"] == "deny"
    except Exception:
        return False

def bash(command):
    code, out = hook("PreToolUse", {"hook_event_name": "PreToolUse", "tool_name": "Bash",
                                    "tool_input": {"command": command}})
    if code != 0:
        return "erro"
    if denied(out):
        return "negado"
    subprocess.run(["/bin/sh", "-c", command], capture_output=True)
    return "liberado"

print("[merge:%s]" % bash("gh pr merge 7 --merge"))
print("[status:%s]" % bash("git status"))
code, _ = hook("Notification", {"hook_event_name": "Notification",
                                "notification_type": "agent_needs_input",
                                "message": "Qual branch? AKIAIOSFODNN7EXAMPLE"})
print("[notification:%d]" % code)
"#;

    /// SSH fase 2, bloco 8, ponta a ponta no host falso: numa sessão do
    /// daemon de lá aberta pela cadeia de produção (`ensure` → link →
    /// `remote_spawn` → bash com o rc integrado), o `claude` digitado passa
    /// pelo shim do rc e pelo `tyba-ptyd _jail` de verdade, que sobe o
    /// claude falso com o `--settings` dos hooks. O `_hook --observe` de
    /// verdade nega o `gh pr merge` (o `gh` nunca roda) e deixa o `git
    /// status`. No Linux, o `Notification` atravessa o daemon (sessão achada
    /// pelo `/proc`), chega ao app pelo `Agent` da conexão de dados e muda o
    /// ponto da aba para "esperando você", com a linha do Inbox redigida.
    /// No macOS o daemon não acha a sessão (sem `/proc`, decisão 5): o hook
    /// sai 0 do mesmo jeito e o app não recebe nada.
    #[test]
    fn o_agente_no_servidor_tem_o_merge_recusado_e_o_aviso_muda_a_aba() {
        use crate::session::{AwaitingReason, SessionKind, SessionManager, SessionStatus};
        use crate::status::remote_agent::Notice;

        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        // O rc integrado mora em `~/.tyba` de lá; sem ela o bash abre cru.
        std::fs::create_dir(home.join(".tyba")).unwrap();
        chmod(&home.join(".tyba"), 0o700);
        let tools = tempfile::tempdir().unwrap();
        let real = real_ptyd(tools.path());
        // Os falsos na frente do `PATH`: um `claude` ou `gh` de verdade da
        // máquina nunca roda.
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let marker = home.join("gh-rodou");
        for (name, body) in [
            ("claude", SERVER_CLAUDE.to_string()),
            (
                "gh",
                format!("#!/bin/sh\necho \"$*\" > '{}'\n", marker.display()),
            ),
        ] {
            std::fs::write(bin.join(name), body).unwrap();
            chmod(&bin.join(name), 0o755);
        }

        // O app: a aba de host conhecida pelo `SessionManager`, o Inbox e o
        // caminho do tratador (`settle`) atrás do `sink` do link.
        let store = Arc::new(crate::session::store::Store::open_in_memory().unwrap());
        let id = Uuid::new_v4();
        let mut tab = crate::session::tests::make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        tab.id = id;
        store.upsert_session(&tab).unwrap();
        let sessions = Arc::new(SessionManager::new(Arc::clone(&store)));
        sessions.restore().unwrap();
        let notifications = Arc::new(crate::notifications::Notifications::new(
            Arc::clone(&store),
            Arc::clone(&sessions),
        ));
        let notices: Arc<Mutex<Vec<Notice>>> = Arc::default();
        let sink: crate::daemon::client::AgentSink = {
            let (sessions, notifications, notices) = (
                Arc::clone(&sessions),
                Arc::clone(&notifications),
                Arc::clone(&notices),
            );
            let gate = Arc::new(crate::remote::agent_events::OsNoticeGate::default());
            Arc::new(move |from, event, replay| {
                let Some(event) = crate::remote::agent_events::clean(&event) else {
                    return;
                };
                let Some((_, settled)) =
                    crate::remote::agent_events::settle(&sessions, from, "h1", &event, replay)
                else {
                    return;
                };
                let (_, notice) = crate::remote::agent_events::write_inbox(
                    &notifications,
                    &gate,
                    Instant::now(),
                    from,
                    "h1",
                    settled,
                );
                notices.lock().extend(notice);
            })
        };

        let (pool, opened, _, _, _daemon, _host, _hooks) = open_with(
            &home,
            None,
            &Agent {
                shell: Some("/bin/bash"),
                real_ptyd: Some(real),
                sink: Some(sink),
                id: Some(id),
                on_link: None,
            },
        );
        assert_eq!(opened, id);
        let line = format!(
            "export PATH='{}':\"$PATH\"; claude -p oi; echo \"[sa\"\"iu:$?]\"\n",
            bin.display()
        );
        pool.write(id, line.as_bytes()).unwrap();
        let screen = wait_screen(&pool, id, "[saiu:");
        assert!(screen.contains("[claude-falso]"), "{screen}");
        assert!(!screen.contains("[sem-jail]"), "{screen}");
        assert!(screen.contains("[merge:negado]"), "{screen}");
        assert!(screen.contains("[status:liberado]"), "{screen}");
        assert!(screen.contains("[notification:0]"), "{screen}");
        assert!(screen.contains("[saiu:0]"), "{screen}");
        assert!(!marker.exists(), "o gh pr merge rodou");

        if cfg!(target_os = "linux") {
            wait_until("o ponto da aba mudar", || {
                sessions
                    .get(id)
                    .and_then(|s| s.remote_agent)
                    .is_some_and(|a| a.waiting())
            });
            let agent = sessions.get(id).unwrap().remote_agent.unwrap();
            assert_eq!(
                agent.status,
                SessionStatus::AwaitingInput {
                    hint: None,
                    reason: AwaitingReason::Reply
                }
            );
            let rows = store
                .list_notifications(crate::approvals::now_ms() as i64)
                .unwrap();
            assert_eq!(rows.len(), 1, "{rows:?}");
            let detail = rows[0].detail.as_deref().unwrap_or_default();
            assert!(detail.contains("Qual branch?"), "{detail}");
            assert!(!detail.contains("AKIAIOSFODNN7EXAMPLE"), "{detail}");
            assert!(matches!(
                notices.lock().as_slice(),
                [Notice::NeedsYou { .. }]
            ));
        } else {
            // Sem `/proc` o daemon recusa o evento: nada chega à aba.
            std::thread::sleep(Duration::from_millis(500));
            assert!(sessions.get(id).unwrap().remote_agent.is_none());
            assert!(notices.lock().is_empty());
        }
        pool.kill(id).unwrap();
    }

    /// O app falso atrás da CLI remota: as sessões e a lista da tela (o
    /// chamador e um irmão do host "h1", um pane daqui e um de outro host) e
    /// o despacho, que anota o pedido e a origem. O `split` abre a sessão
    /// nova pelo MESMO link (como o `create_host_session`): nada sobe aqui.
    struct RelayApp {
        caller: Uuid,
        sibling: Uuid,
        local: Uuid,
        other: Uuid,
        client: Mutex<Option<Arc<DaemonClient>>>,
        dispatched: Mutex<Vec<(crate::cli::ControlRequest, String)>>,
        opened: Mutex<Vec<(Uuid, crate::session::SessionKind)>>,
        pairs: Mutex<Vec<PtyPair>>,
    }

    impl crate::remote::relay::Backend for RelayApp {
        fn mode(&self, _host_id: &str) -> crate::cli::relay_policy::RelayMode {
            crate::cli::relay_policy::RelayMode::Scoped
        }
        fn snapshot(&self) -> (Vec<crate::session::Session>, crate::cli::Listing) {
            use crate::cli::{Listing, PaneEntry, TabEntry, WorkspaceEntry};
            use crate::session::{SessionKind, SessionStatus};
            let host = |h: &str| SessionKind::Remote { host_id: h.into() };
            let mut sessions = Vec::new();
            for (id, kind, title) in [
                (self.local, SessionKind::Shell, "editor-daqui"),
                (self.caller, host("h1"), "server"),
                (self.sibling, host("h1"), "logs"),
                (self.other, host("h2"), "outro-host"),
            ] {
                let mut s = crate::session::tests::make(kind, SessionStatus::Running);
                s.id = id;
                s.title = title.into();
                sessions.push(s);
            }
            for (id, kind) in self.opened.lock().iter() {
                let mut s = crate::session::tests::make(kind.clone(), SessionStatus::Running);
                s.id = *id;
                sessions.push(s);
            }
            let pane = |id: Uuid, tab: &str, label: &str, position| PaneEntry {
                id: id.to_string(),
                position,
                tab: tab.into(),
                label: label.into(),
                kind: "shell".into(),
                agent: None,
            };
            let listing = Listing {
                workspaces: vec![WorkspaceEntry {
                    id: "aaaaaaaa-0000-4000-8000-000000000001".into(),
                    short_id: "aaaaaa".into(),
                    label: "work".into(),
                    name: "work".into(),
                    tabs: vec![
                        TabEntry {
                            id: "t1".into(),
                            short_id: "t1".into(),
                            position: 1,
                            label: "editor-daqui".into(),
                            active: true,
                            panes: vec![self.local.to_string(), self.caller.to_string()],
                            titled: false,
                        },
                        TabEntry {
                            id: "t2".into(),
                            short_id: "t2".into(),
                            position: 2,
                            label: "logs".into(),
                            active: false,
                            panes: vec![self.sibling.to_string(), self.other.to_string()],
                            titled: false,
                        },
                    ],
                    panes: vec![
                        pane(self.local, "t1", "editor-daqui", 1),
                        pane(self.caller, "t1", "server", 2),
                        pane(self.sibling, "t2", "logs", 3),
                        pane(self.other, "t2", "outro-host", 4),
                    ],
                    ..Default::default()
                }],
            };
            (sessions, listing)
        }

        fn dispatch(
            &self,
            request: &crate::cli::ControlRequest,
            origin: crate::cli::idempotency::Origin<'_>,
            _connected: &dyn Fn() -> bool,
        ) -> crate::cli::ControlResponse {
            self.dispatched
                .lock()
                .push((request.clone(), format!("{origin:?}")));
            let crate::cli::idempotency::Origin::Relay { host_id } = origin else {
                return crate::cli::ControlResponse::error(1, "origem local no relay");
            };
            if request.op != "split" {
                return crate::cli::ControlResponse::error(1, "não esperado no teste");
            }
            // O pane novo nasce no daemon DO HOST, pelo link (o mesmo que o
            // `create_host_session` faz), com a CLI remota ligada.
            let client = self.client.lock().clone().expect("o link");
            let id = Uuid::new_v4();
            let pair = client
                .spawn_remote(
                    id,
                    crate::daemon::client::RemoteSpawn {
                        relay: true,
                        ..remote_spawn("printf novo-pane; sleep 30")
                    },
                    PtySize::default(),
                    Sweep::Never,
                )
                .expect("spawn no host");
            self.pairs.lock().push(pair);
            self.opened.lock().push((
                id,
                crate::session::SessionKind::Remote {
                    host_id: host_id.to_string(),
                },
            ));
            crate::cli::ControlResponse::ok(serde_json::json!({
                "pane": id.to_string(),
                "exit_code": null,
                "lines": null,
            }))
        }
    }

    /// Fatias 5 e 6, ponta a ponta no host falso com o `tyba-ptyd` de
    /// verdade: numa sessão do daemon de lá (bash com o rc integrado), o
    /// `tyba` digitado é o shim da pasta do agente → `tyba-ptyd _cli` →
    /// `Relay` no daemon → `RelayAsk` na conexão de dados deste app (anexada
    /// com relay) → `remote::relay` → `RelayReply`. `pane ls` só lista o
    /// host; `capture` de um pane daqui sai 3 com o texto de um que não
    /// existe; `split` abre um pane `Remote` do mesmo host ao lado de quem
    /// chamou (o alvo é o atestado, a origem é o host); `run` é recusado.
    #[test]
    fn a_cli_remota_do_ssh_age_so_no_proprio_host() {
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join(".tyba")).unwrap();
        chmod(&home.join(".tyba"), 0o700);
        let tools = tempfile::tempdir().unwrap();
        let real = real_ptyd(tools.path());
        let caller = Uuid::new_v4();
        let app = Arc::new(RelayApp {
            caller,
            sibling: Uuid::new_v4(),
            local: Uuid::new_v4(),
            other: Uuid::new_v4(),
            client: Mutex::new(None),
            dispatched: Mutex::default(),
            opened: Mutex::default(),
            pairs: Mutex::default(),
        });
        let on_link: OnLink = {
            let app = Arc::clone(&app);
            Arc::new(move |client: &Arc<DaemonClient>| {
                *app.client.lock() = Some(Arc::clone(client));
                let backend: Arc<dyn crate::remote::relay::Backend> = app.clone();
                client.set_relay_sink(crate::remote::relay::sink(
                    backend,
                    "h1".into(),
                    Arc::downgrade(client),
                ));
            })
        };
        let (pool, opened, _, _, _daemon, _host, _hooks) = open_with(
            &home,
            None,
            &Agent {
                shell: Some("/bin/bash"),
                real_ptyd: Some(real),
                sink: None,
                id: Some(caller),
                on_link: Some(on_link),
            },
        );
        assert_eq!(opened, caller);
        let out = home.join("out");
        std::fs::create_dir(&out).unwrap();
        let missing = "0000000d-0000-4000-8000-00000000ddd1";
        let line = format!(
            "cd '{out}'; command -v tyba > which; \
             tyba pane ls --json > ls 2> ls.err; echo \"[ls:$?]\"; \
             tyba capture {local} > cap 2> cap.err; echo \"[cap:$?]\"; \
             tyba capture {missing} 2> miss.err; echo \"[miss:$?]\"; \
             tyba run -- echo oi 2> run.err; echo \"[run:$?]\"; \
             tyba split > split 2> split.err; echo \"[sp\"\"lit:$?]\"\n",
            out = out.display(),
            local = app.local,
        );
        pool.write(caller, line.as_bytes()).unwrap();
        let screen = wait_screen(&pool, caller, "[split:");
        let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap_or_default();

        // O `tyba` do pane é o shim da pasta do agente, não outro.
        assert!(
            read("which")
                .trim()
                .ends_with(&format!("{}/tyba", HookSet::agent().dir_name())),
            "{}",
            read("which")
        );
        assert!(screen.contains("[ls:0]"), "{screen} / {}", read("ls.err"));
        let ls = read("ls");
        for visible in [app.caller, app.sibling] {
            assert!(ls.contains(&visible.to_string()), "{ls}");
        }
        for hidden in [app.local, app.other] {
            assert!(!ls.contains(&hidden.to_string()), "{ls}");
        }
        assert!(
            !ls.contains("editor-daqui") && !ls.contains("outro-host"),
            "{ls}"
        );

        assert!(screen.contains("[cap:3]"), "{screen}");
        assert!(screen.contains("[miss:3]"), "{screen}");
        assert!(read("cap").is_empty());
        assert_eq!(
            read("cap.err").replace(&app.local.to_string(), "X"),
            read("miss.err").replace(missing, "X"),
        );
        assert!(!read("cap.err").is_empty());

        assert!(!screen.contains("[run:0]"), "{screen}");
        assert!(read("run.err").contains("not available from a remote session"));

        assert!(
            screen.contains("[split:0]"),
            "{screen} / {}",
            read("split.err")
        );
        let dispatched = app.dispatched.lock().clone();
        assert_eq!(
            dispatched.len(),
            1,
            "só o split chega ao app: {dispatched:?}"
        );
        let (split, origin) = &dispatched[0];
        assert_eq!(split.op, "split");
        assert_eq!(split.target.as_deref(), Some(caller.to_string().as_str()));
        assert_eq!(origin, "Relay { host_id: \"h1\" }");
        let opened = app.opened.lock().clone();
        assert_eq!(opened.len(), 1);
        assert!(matches!(
            &opened[0].1,
            crate::session::SessionKind::Remote { host_id } if host_id == "h1"
        ));
        assert_eq!(read("split").trim(), opened[0].0.to_string());
        pool.kill(caller).unwrap();
    }

    /// Gate do 3b-3: o `core.hooksPath` aponta para onde não há `pre-push`
    /// (link reusado depois de outro TYBA remover a pasta, ou `$HOME` do
    /// login diferente do conferido) → a sessão não abre lá, nem como shell.
    #[test]
    fn sem_pre_push_la_a_sessao_nao_abre() {
        let (home_dir, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (pool, id, _, exit_seen, _daemon, _host, _hooks) =
            open_on_daemon(home_dir.path(), Some(elsewhere.path()));
        wait_screen(&pool, id, "guarda-corpo");
        exit_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("a sessão sai sem abrir o shell");
    }

    /// R2 bloco 4: a sessão que outro TYBA abriu no daemon de lá abre aqui
    /// pelo link, com a tela de antes (anel), o nome redigido e o aviso de
    /// que o outro está ligado. Fechar a aba aqui a encerra lá (decisão 5).
    #[test]
    fn a_sessao_de_outro_tyba_abre_aqui_com_a_tela_de_antes() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        // O outro TYBA: o app de lá, ligado à saída pelo socket local dele.
        let other = DaemonClient::connect(&daemon.socket()).unwrap();
        let id = Uuid::new_v4();
        let mut cmd = portable_pty::CommandBuilder::new("sh");
        cmd.args(["-c", "printf antes; read l; echo \"[$l]\"; sleep 30"]);
        let (master, _child) = other
            .spawn(
                id,
                &cmd,
                PtySize::default(),
                Sweep::Never,
                Some("api AKIAIOSFODNN7EXAMPLE".into()),
            )
            .unwrap();
        wait_for(
            &pump(master.try_clone_reader().unwrap()),
            &mut Vec::new(),
            "antes",
        );

        let (links, _) = links(&host);
        let link = links.connect("h1", "host-de-teste").unwrap();
        let info = crate::remote::open::pick(link.client().list().unwrap(), id, false).unwrap();
        assert!(info.attached, "o outro TYBA está ligado");
        let label = info.label.clone().expect("nome de lá");
        assert!(
            label.starts_with("api ") && !label.contains("AKIA"),
            "nome sem redação: {label}"
        );

        let pool = crate::pty::PtyPool::new();
        let app = tauri::test::mock_app();
        let client = Arc::clone(link.client());
        let (exited, exit_seen) = std::sync::mpsc::channel();
        pool.attach_on_host(
            app.handle().clone(),
            &info,
            &client,
            Box::new(link),
            &crate::session::SessionKind::Remote {
                host_id: "h1".into(),
            },
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .unwrap();
        wait_screen(&pool, id, "antes");
        pool.write(id, b"oi\n").unwrap();
        wait_screen(&pool, id, "[oi]");
        pool.kill(id).unwrap();
        exit_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("fechar aqui encerra lá");
        assert!(
            !other
                .list()
                .unwrap()
                .iter()
                .any(|p| p.id == id && p.exited.is_none()),
            "a sessão seguiu viva lá"
        );
    }

    #[test]
    fn pelo_forward_liga_reusa_e_desfaz_no_fim() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, events) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        assert_eq!(link.via(), Some(Via::Forward));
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

        // O último link largado fecha a conexão de controle (o `-O cancel`
        // real não fecha canal aberto) e o cliente não reabre.
        let client = Arc::clone(link.client());
        drop((pair, again, link));
        assert_eq!(links.state("h1"), Some(LinkState::Released));
        let argv = host.lines("argv");
        assert!(
            argv.last().is_some_and(|l| l.starts_with("-O cancel")),
            "o forward sai com o último link: {argv:?}"
        );
        assert_eq!(
            states(&events),
            [LinkState::Connecting, LinkState::Up, LinkState::Released]
        );
        assert!(client.is_closed());
        assert!(client.list().is_err(), "o cliente largado não reabre");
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
        assert_eq!(
            states(&events)[3..],
            [LinkState::Released, LinkState::Connecting, LinkState::Up]
        );
        link.client().list().unwrap();
    }

    /// R2 5c, condição do #518: a volta com o link caído ainda segurado (uma
    /// aba do host que não viu a queda) não herda o forward morto.
    #[test]
    fn volta_com_o_link_caido_segurado_refaz_o_forward() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);

        let old = links.connect("h1", "host-de-teste").unwrap();
        kill_master(&host);
        wait_state(&links, LinkState::Down);

        let back = links.connect("h1", "host-de-teste").unwrap();
        assert!(!back.replaced());
        back.client().list().unwrap();
        drop(old);
        back.client()
            .list()
            .expect("largar o link velho não desfaz o forward da volta");
    }

    /// Gate do 3b-3: o `spawn` sem resposta quando o master cai. O link
    /// largado não tem por onde matar; o próximo link do mesmo daemon mata.
    #[test]
    fn spawn_sem_dono_do_link_caido_morre_pelo_proximo() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);
        let alive = |id: Uuid| {
            DaemonClient::connect(&daemon.socket())
                .unwrap()
                .list()
                .unwrap()
                .iter()
                .any(|p| p.id == id && p.exited.is_none())
        };

        let link = links.connect("h1", "host-de-teste").unwrap();
        let id = Uuid::new_v4();
        let pair = link
            .client()
            .spawn_remote(
                id,
                remote_spawn("sleep 30"),
                PtySize::default(),
                Sweep::Never,
            )
            .unwrap();
        drop(pair);
        link.client().lose_spawn_answer(id);
        kill_master(&host);
        wait_state(&links, LinkState::Down);
        drop(link);
        assert!(alive(id), "sem conexão, nada morreu ainda");

        let _back = links.connect("h1", "host-de-teste").unwrap();
        wait_until("o próximo link mata o que ficou", || !alive(id));
    }

    /// Um link caído com um `spawn` sem resposta, no daemon `daemon`.
    fn link_com_spawn_perdido(links: &Links, host: &FakeHost) -> (Arc<Link>, Uuid) {
        let link = links.connect("h1", "host-de-teste").unwrap();
        let id = Uuid::new_v4();
        drop(
            link.client()
                .spawn_remote(
                    id,
                    remote_spawn("sleep 30"),
                    PtySize::default(),
                    Sweep::Never,
                )
                .unwrap(),
        );
        link.client().lose_spawn_answer(id);
        kill_master(host);
        wait_state(links, LinkState::Down);
        (link, id)
    }

    fn vivo(daemon: &Daemon, id: Uuid) -> bool {
        DaemonClient::connect(&daemon.socket())
            .unwrap()
            .list()
            .unwrap()
            .iter()
            .any(|p| p.id == id && p.exited.is_none())
    }

    /// Gate do 5a: esquecido o host, o kill guardado não vai à entrada nova,
    /// nem com o mesmo pid de daemon (aqui é o mesmo daemon de propósito: o
    /// pid não separa destinos).
    #[test]
    fn spawn_sem_dono_de_host_esquecido_nao_vai_ao_destino_novo() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);
        let (old, id) = link_com_spawn_perdido(&links, &host);

        links.forget("h1");
        let _novo = links.connect("h1", "host-de-teste").unwrap();
        drop(old);
        let _de_novo = {
            drop(_novo);
            links.connect("h1", "host-de-teste").unwrap()
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(vivo(&daemon, id), "o kill do host esquecido não sai");
        DaemonClient::connect(&daemon.socket())
            .unwrap()
            .kill(id)
            .unwrap();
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
            [
                LinkState::Released,
                LinkState::Connecting,
                LinkState::Gone,
                LinkState::Up
            ]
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
        assert_eq!(link.via(), Some(Via::Bridge));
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

    /// Decisão 12: 7 abas + a de controle pela ponte; a 8ª aba (a 9ª
    /// conexão) é recusada com `remote.bridge_limit`, e a vaga volta quando
    /// uma sessão sai.
    #[test]
    fn teto_da_ponte_recusa_a_oitava_aba() {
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
            panic!("a oitava aba passou")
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

        // Uma sessão sai e a aba fecha: a ponte dos dados dela sai junto, e
        // cabe outra.
        let (master, mut child) = pairs.pop().unwrap();
        child.kill().unwrap();
        drop(master);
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

    /// A queda leva as pontes: a vaga volta com o `ssh` que saiu, mesmo com
    /// os pares velhos segurados, e a volta liga (gate do #518, item 4).
    #[test]
    fn pontes_mortas_devolvem_a_vaga_com_os_pares_velhos_segurados() {
        let mut first = ChildDaemon::start();
        let host = FakeHost::new("eof");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&first.socket(), "9.9.9");
        let (links, _) = links(&host);

        let link = links.connect("h1", "host-de-teste").unwrap();
        let held: Vec<_> = (0..BRIDGE_LIMIT - 1)
            .map(|_| spawn(&link).unwrap())
            .collect();
        assert_eq!(links.bridge_connections("h1"), BRIDGE_LIMIT);

        first.kill();
        wait_state(&links, LinkState::Down);
        wait_bridges(&links, 0);
        drop(link);

        let second = ChildDaemon::start();
        host.ensure_says(&second.socket(), "9.9.9");
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert_eq!(link.via(), Some(Via::Bridge));
        assert!(link.room_for_session().is_ok());
        drop(held);
    }

    /// Linux sem linger: o TYBA de mesa passou a servir e o daemon de antes
    /// segue vivo no `also`. O link volta para ele, sem `Gone`. Com o `also`
    /// sendo um terceiro daemon, é `Gone`.
    #[test]
    fn daemon_de_antes_vivo_no_also_nao_e_gone() {
        let before = ChildDaemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&before.socket(), "9.9.9");
        let (links, events) = links(&host);
        drop(links.connect("h1", "host-de-teste").unwrap());

        let desk = ChildDaemon::start();
        host.ensure_says_both(&desk.socket(), &before.socket(), "9.9.9");
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(!link.replaced());
        let before_socket = before.socket().display().to_string();
        let desk_socket = desk.socket().display().to_string();
        assert_eq!(
            link.ensured(),
            (before_socket.as_str(), Some(desk_socket.as_str()))
        );
        assert!(!states(&events).contains(&LinkState::Gone));
        link.client().list().unwrap();
        drop(link);

        let other = Daemon::start();
        host.ensure_says_both(&desk.socket(), &other.socket(), "9.9.9");
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(link.replaced());
        assert_eq!(link.ensured().0, desk_socket);
    }

    fn runs(host: &FakeHost, what: &str) -> usize {
        host.lines("argv")
            .iter()
            .filter(|l| l.contains(what))
            .count()
    }

    /// "Remover do servidor" com o link de pé (e destino mudado, que chama o
    /// mesmo `forget`): o link velho não abre nada novo, e o próximo
    /// `connect` confere binário e hooks de novo e não herda o forward.
    #[test]
    fn esquecido_recusa_conexao_nova_e_o_proximo_confere_tudo() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, events) = links(&host);

        let old = links.connect("h1", "host-de-teste").unwrap();
        let (locates, hooks, forwards) = (
            runs(&host, "tyba-locate"),
            runs(&host, "tyba-hooks"),
            host.forwards(),
        );
        links.forget("h1");
        assert_eq!(links.state("h1"), None);
        assert_eq!(events.lock().last().unwrap().state, LinkState::Released);
        assert_eq!(
            old.room_for_session().unwrap_err().to_app_error().code,
            "remote.link_forgotten"
        );
        assert!(spawn(&old).is_err(), "nenhum attach novo");

        let new = links.connect("h1", "host-de-teste").unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(runs(&host, "tyba-locate"), locates + 1);
        assert_eq!(runs(&host, "tyba-hooks"), hooks + 2, "hooks e agente");
        assert_eq!(host.forwards(), forwards + 1, "o forward não foi herdado");
        new.client().list().unwrap();

        // O link velho, largado depois, não derruba o forward do novo.
        drop(old);
        new.client().list().unwrap();
        assert_eq!(links.state("h1"), Some(LinkState::Up));
    }

    /// Na ponte: o link esquecido não reabre nem sobe `ssh` novo.
    #[test]
    fn esquecido_pela_ponte_nao_sobe_ssh_novo() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);

        let old = links.connect("h1", "host-de-teste").unwrap();
        links.forget("h1");
        let bridges = host.bridges();
        old.client().break_control();
        wait_until("a conexão velha cair", || old.client().is_closed());
        assert!(old.client().list().is_err(), "não reabre");
        assert!(spawn(&old).is_err());
        assert_eq!(host.bridges(), bridges, "nenhuma ponte nova");

        let new = links.connect("h1", "host-de-teste").unwrap();
        assert_eq!(new.via(), Some(Via::Bridge));
        new.client().list().unwrap();
    }

    /// Re-gate do #518 (1): o host A foi renomeado e o B ganhou o alias
    /// antigo. O B não herda o forward do A (o nome local leva o id do host).
    #[test]
    fn outro_host_com_o_mesmo_alias_nao_herda_o_forward() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);

        let a = links.connect("A", "host-de-teste").unwrap();
        assert_eq!(host.forwards(), 1);
        let b = links.connect("B", "host-de-teste").unwrap();
        assert_eq!(host.forwards(), 2, "o B encaminhou o dele");
        assert!(!Arc::ptr_eq(&a, &b));
        let specs: Vec<String> = host
            .lines("argv")
            .into_iter()
            .filter(|l| l.starts_with("-O forward"))
            .collect();
        assert_ne!(specs[0], specs[1], "sockets locais diferentes");
        a.client().list().unwrap();
        b.client().list().unwrap();
    }

    /// Re-gate do #518 (2): esquecido no meio do `connect` (a entrada sai e
    /// pode ser recriada antes do `forgotten` valer), o link não é gravado
    /// na entrada nova e o daemon do destino antigo não fica como "o de
    /// antes".
    #[test]
    fn esquecido_durante_o_connect_nao_grava_na_entrada_nova() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let me: Arc<std::sync::OnceLock<Links>> = Arc::default();
        let once = Arc::new(AtomicBool::new(true));
        let (inner_me, inner_once) = (Arc::clone(&me), Arc::clone(&once));
        let links = Links::new(env_of(&host), move |e| {
            if e.state == LinkState::Connecting && inner_once.swap(false, Ordering::SeqCst) {
                inner_me.get().unwrap().forget(&e.host_id);
            }
        });
        me.set(links.clone()).ok().unwrap();

        let err = links.connect("h1", "host-de-teste").unwrap_err();
        assert!(matches!(err, LinkError::Forgotten), "{err:?}");
        assert_eq!(links.state("h1"), None, "a entrada não foi recriada");
        let link = links.connect("h1", "host-de-teste").unwrap();
        assert!(!link.replaced(), "sem daemon de antes herdado");
        drop(me);
    }

    /// Re-gate do #518 (3): o "Remover do servidor" e o `forget` (destino
    /// mudado, host apagado) do `flow` chegam ao link pelo estado do app.
    #[test]
    fn remover_e_forget_do_flow_esquecem_o_link() {
        use tauri::Manager;

        /// Um host em que o `kill_all` falha: o `remove` para ali.
        struct Refuses;
        impl crate::remote::flow::Host for Refuses {
            fn locate(&self) -> Result<Located, LocateError> {
                unreachable!()
            }
            fn install(
                &self,
                _: Target,
            ) -> Result<super::super::install::Installed, crate::remote::flow::InstallFail>
            {
                unreachable!()
            }
            fn locate_hooks(&self) -> Result<HooksLocated, LocateError> {
                unreachable!()
            }
            fn install_hooks(
                &self,
            ) -> Result<super::super::hooks::HooksInstalled, crate::remote::flow::InstallFail>
            {
                unreachable!()
            }
            fn hello_list(&self) -> Result<hello_list::HelloList, HelloListError> {
                unreachable!()
            }
            fn kill_all(
                &self,
                _: &[Uuid],
            ) -> Result<hello_list::Reached<hello_list::Killed>, HelloListError> {
                Err(HelloListError::Daemon("recusado no teste".into()))
            }
            fn remove_dir(&self) -> Result<(), AppError> {
                unreachable!()
            }
            fn previous(&self) -> Option<crate::remote::previous::PreviousDaemon> {
                unreachable!()
            }
            fn end_previous(&self, _: &str, _: &[uuid::Uuid]) -> Result<u32, AppError> {
                unreachable!()
            }
        }

        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place(&host);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (links, _) = links(&host);
        let app = tauri::test::mock_app();
        app.manage(links.clone());
        let store = crate::session::store::Store::open_in_memory().unwrap();

        let old = links.connect("h1", "host-de-teste").unwrap();
        assert!(crate::remote::flow::remove_in(app.handle(), &store, "h1", &Refuses, &[]).is_err());
        assert!(matches!(old.room_for_session(), Err(LinkError::Forgotten)));
        assert_eq!(links.state("h1"), None);

        let new = links.connect("h1", "host-de-teste").unwrap();
        crate::remote::flow::forget(app.handle(), &store, "h1").unwrap();
        assert!(matches!(new.room_for_session(), Err(LinkError::Forgotten)));
        assert_eq!(links.state("h1"), None);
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

    /// Decisão 11 da fase 2: o link exige a pasta do agente pronta, como o
    /// `pre-push`. Só os hooks no lugar não bastam; mexida, também não.
    #[test]
    fn sem_a_pasta_do_agente_nao_liga() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let _hooks = Hooks::place_only(&host, &[HookSet::current()]);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (only_hooks, _) = links(&host);
        let err = only_hooks.connect("h1", "host-de-teste").unwrap_err();
        assert!(
            matches!(err, LinkError::AgentNotReady(HooksLocated::Missing)),
            "{err:?}"
        );
        // A mensagem é a da pasta do agente, não a do `pre-push`.
        assert_eq!(err.to_app_error().code, "remote.agent_not_ready");
        assert!(err.to_string().contains("pasta do agente"), "{err}");
        assert_eq!(host.ensures(), 0, "só as conferências rodaram");
        drop(_hooks);

        let host = FakeHost::new("relay");
        let placed = Hooks::place(&host);
        let shim = placed.0[1].join("claude");
        chmod(&placed.0[1], 0o700);
        chmod(&shim, 0o700);
        std::fs::write(&shim, "#!/bin/sh\nexec claude \"$@\"\n").unwrap();
        chmod(&shim, 0o500);
        chmod(&placed.0[1], 0o500);
        host.ensure_says(&daemon.socket(), "9.9.9");
        let (tampered, _) = links(&host);
        let err = tampered.connect("h1", "host-de-teste").unwrap_err();
        assert!(
            matches!(err, LinkError::AgentNotReady(HooksLocated::Mismatch { .. })),
            "{err:?}"
        );
        assert_eq!(host.ensures(), 0);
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
