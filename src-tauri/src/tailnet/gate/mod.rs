//! Tailscale embutido, bloco T5: o portão. Cada conexão que o auxiliar
//! entrega (fd + WhoIs, T2) passa, nesta ordem, por:
//!
//! 1. **Nó servindo:** só com o nó `Running` e a lista de pareamentos ligada
//!    ao `StableNodeID` dele ([`Gate::set_node`], decisão 8).
//! 2. **WhoIs** ([`check_peer`], T4): tag, compartilhado ou outra pessoa →
//!    o fd fecha, nenhum byte lido ou escrito.
//! 3. **Tetos antes do handshake** ([`limit`]): taxa por nó e global (o
//!    coordenador comprometido troca de identidade), vagas de conexão no
//!    total e em handshake (no total e por nó: um nó não pareado não ocupa
//!    todas). Recusa = o fd fecha.
//! 4. **Noise IK** (T3) com prazo absoluto ([`Limits::handshake_timeout`])
//!    e o `authorize` puro do T4: nada de "último uso", "conectando" nem
//!    aviso antes de `accept` voltar `Ok`.
//! 5. **`admit`** (T4) com o teto por aparelho e um fechador que é um
//!    `try_clone` próprio do socket (a revogação derruba a ponte na hora).
//! 6. **Ponte cifrada** até o `tyba-ptyd` local: o primeiro quadro do par
//!    tem de ser o `Hello`, com prazo; depois, cada pedido passa pelo
//!    [`filter`] (o conjunto do cliente remoto do R2) e cada resposta
//!    também. Do registro de sessões, só a leitura, respondida pelo portão
//!    com a visão do par ([`registry`], S6). Os quadros do daemon viajam como um fluxo de bytes dentro das
//!    mensagens do Noise, com teto de cabeçalho e de corpo por quadro.
//!
//! ## Spawn montado deste lado
//! O par só pede "sessão nova" (id, tamanho, nome): o `argv`, o `env` e a
//! pasta saem de [`crate::remote::spawn::guarded_spawn`], o mesmo do R2 —
//! env mínimo da decisão 9 com a conta deste usuário (passwd, nunca o env do
//! app), o `core.hooksPath` com o `pre-push` deste app (conferido e
//! regravado a cada sessão; sem ele, não há sessão) e o shell de login.
//! Paridade com o R2 (pergunta 6 do estudo, gate do T5): a sessão leva o
//! `TYBA_BIN` (o `tyba-ptyd` local), o `TYBA_WRAPPER_DIR` (a pasta do agente
//! com os shims do R2, [`ensure_agent_dir`]) e o `TYBA_PTYD_SOCKET`, para
//! que o `claude`/`codex` digitado ali passe pelo `tyba-ptyd _jail` e leve o
//! guarda-corpo por texto (princípio 5). Sem a pasta do agente, não há
//! sessão, como sem o `pre-push`.
//!
//! ## CLI remota
//! A sessão que o portão abre nasce com `relay` (o daemon põe o
//! `TYBA_RELAY_TOKEN` no env dela) e a pasta do agente tem o shim `tyba`: o
//! `tyba` digitado ali pergunta ao TYBA do aparelho que mostra a sessão. O
//! `RelayAsk` do daemon chega pela conexão da ponte que se ligou com
//! `relay` e só sai para o par se o [`filter`] deixar (id do `Known`) e se
//! couber no teto do aparelho ([`limit::RelayRids`]). Só responde à CLI
//! remota de uma sessão o aparelho que a ABRIU pelo portão
//! ([`Gate::relay_attach`]): o `Known` é do portão inteiro, e sem isso outro
//! aparelho pareado se ligaria por último com `relay` e passaria a receber
//! (e responder) os pedidos de uma sessão alheia. O `rid` fica preso
//! ao aparelho e à ponte, e só o `RelayReply` deles, uma vez, vai ao
//! daemon. Nada disto é logado (o `argv` e o stdout são do usuário). O que
//! o pedido pode fazer é decidido do outro lado, por quem responde
//! (`cli::relay_policy`).
//!
//! ## Sessões do portão
//! O portão guarda o aparelho de cada sessão que abriu ([`Gate::sessions`],
//! o "aparelho X nesta sessão" da T7), com teto no total e por aparelho
//! (o `Spawn` além dele não chega ao daemon). O mapa fica em disco
//! ([`owners`]) e volta no [`Gate::new`], conferido contra o `List` do
//! daemon: o app que serve reinicia e as sessões de antes seguem do aparelho
//! (contam no teto, morrem na revogação). Revogar o aparelho
//! ([`Gate::revoke`]), o logout ([`Gate::logout`]) e a troca de nó derrubam
//! a ponte **e matam** essas sessões no daemon.
//!
//! ## Fim da conexão
//! [`End::Revoked`] só quando o fechador do `admit` foi chamado (revogação,
//! logout, troca de nó). Todo o resto é [`End::Dropped`], inclusive o
//! `Closed` limpo do Noise: EOF entre quadros não é autenticado (um
//! intermediário corta onde quiser), então nunca é fim proposital do par.
//! A queda só fecha a ponte: as sessões seguem no daemon, como no R2. Só a
//! revogação as mata. A exceção é o `Spawn` em voo (gate do T6a): a ponte
//! que cai entre o `Spawn` e o `Spawned` deixaria no daemon uma sessão que o
//! cliente não conhece e cujo `Kill` o filtro recusaria (o id não chegou ao
//! [`Known`]). O fim da ponte espera a resposta do daemon pela mesma
//! conexão e mata a sessão que nasceu sem o `Spawned` chegar ao par.
//!
//! ## Pareamento na mesma porta (T6b)
//! Quem disca para parear manda antes um byte [`PAIR_PREFACE`]. O quadro do
//! IK começa com o tamanho em 16 bits e é sempre menor que 256 bytes, então o
//! primeiro byte de uma conexão de sessão é `0`: o portão espia (sem
//! consumir) o primeiro byte, dentro do prazo do handshake. `PAIR_PREFACE`
//! vai à janela aberta à mão ([`Gate::set_pairing`]); sem janela, o fd fecha
//! sem nenhum byte escrito (fora da janela, nem o pareamento responde). O
//! WhoIs, a taxa e as vagas valem antes, para as duas.
//!
//! Atrás da flag `[experimental] tailnet`: sem ela, [`Gate::new`] recusa.
//! Quem liga o portão ao nó no app é o `tailnet::service` (T6b:
//! [`Gate::handler`] em `Options::incoming`, que faz o nó escutar
//! [`super::GATE_PORT`], e [`Gate::set_node`] no `on_change`). O pid
//! mascarado usa o sal guardado ([`salt`]).

pub mod filter;
pub mod limit;
pub mod owners;
pub mod registry;
pub mod salt;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tyba_ptyd::protocol::{
    read_frame, read_frame_within, write_frame, Frame, Reply, Request, Sweep,
};
use tyba_ptyd::woken::{wait_readable, WokenRead};

use self::filter::{Known, NewSession, Pending, Verdict};
use self::limit::{Full, KeySlots, Rate, RateLimit, RelayRids, Sessions, Slot};
use super::identity::{DeviceKey, PublicKey};
use super::noise::{self, Binding, Receiver, Sender, Transport, MAX_PLAINTEXT};
use super::pairing::flow::Until;
use super::pairing::{check_peer, Direction, Live, Pairings, Refusal, VerifiedPeer};
use super::state::{NodeState, PeerInfo, SelfInfo};
use crate::remote::spawn::{agent_vars, guarded_spawn, RemotePasswd};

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
    /// Conexões em handshake ao mesmo tempo de um mesmo nó.
    pub max_handshaking_per_node: usize,
    /// Conexões no total (em handshake e vivas). Cada ponte viva é uma
    /// conexão com o `tyba-ptyd` local, que tem 256 no total para o app
    /// daqui também (T8): o portão fica com menos da metade.
    pub max_total: usize,
    /// Conexões vivas por aparelho (uma de controle, uma por PTY e uma por
    /// `capture|wait -S`). Folga para as pontes velhas de um cliente que
    /// caiu e religou: a ponte ociosa não é detectada deste lado (o fd vem
    /// do auxiliar por socket unix, sem keepalive TCP aqui, e uma aba parada
    /// não manda nada), gate do T8b.
    pub max_per_device: usize,
    /// Leituras do daemon que o par dispara sem ponte própria (o
    /// `RegistryGet`, a poda de um `Spawn` no teto): taxa por aparelho e
    /// global, e conexões ao daemon ao mesmo tempo por aparelho e no total
    /// (T8; cada uma abre uma conexão própria, com prazo de 5 s).
    pub read_rate: Rate,
    pub global_read_rate: Rate,
    pub max_reads_per_device: usize,
    pub max_reads: usize,
    /// Intervalo mínimo entre dois avisos "X entrou" do mesmo aparelho na
    /// mesma sessão (T8: o laço `Attach`/`Detach`).
    pub enter_every: Duration,
    /// Bytes à espera de um par lento. Passou, a ponte cai (o par religa e
    /// recebe o anel): o par lento nunca segura a leitura do daemon, e com
    /// ela o PTY daqui (T8, princípio 4).
    pub peer_backlog: usize,
    /// Quadros à espera de um par lento, como o `OUTBOX_FRAMES` do daemon
    /// (gate do T8b): quadro de corpo vazio também conta.
    pub peer_backlog_frames: usize,
    /// Sessões abertas pelo portão, no total e por aparelho.
    pub max_sessions: usize,
    pub max_sessions_per_device: usize,
    /// Pedidos da CLI remota repassados e ainda sem resposta, por aparelho
    /// e no total. O daemon já limita (4 em voo por PTY, 32 nele todo);
    /// acima daqui o `RelayAsk` não sai para o par (sem fila).
    pub max_relays_per_device: usize,
    pub max_relays: usize,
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
            max_handshaking_per_node: 2,
            max_total: 96,
            max_per_device: 48,
            // O `events -S` relê a cada 2 s, até 4 por app: 2 por segundo.
            read_rate: Rate {
                burst: 16.0,
                per_sec: 4.0,
            },
            // 3–4 aparelhos com uso real ao mesmo tempo (gate do T8b).
            global_read_rate: Rate {
                burst: 48.0,
                per_sec: 16.0,
            },
            // Os 4 `events -S` de um app relendo juntos.
            max_reads_per_device: 4,
            max_reads: 16,
            enter_every: Duration::from_secs(60),
            peer_backlog: 4 << 20,
            peer_backlog_frames: 1024,
            max_sessions: 16,
            max_sessions_per_device: 8,
            max_relays_per_device: 16,
            max_relays: 32,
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

/// O primeiro byte de uma conexão de pareamento (ver o topo).
pub const PAIR_PREFACE: u8 = b'P';

/// Quem atende uma conexão de pareamento: o WhoIs cru (o fluxo confere de
/// novo) e a conexão, já sem o [`PAIR_PREFACE`]. Roda na thread da conexão.
pub type PairHook = Arc<dyn Fn(PeerInfo, UnixStream) + Send + Sync>;

/// Avisado a cada mudança da tabela de sessões do portão (a T7 relê
/// [`Gate::sessions`]).
pub type OnSessions = Arc<dyn Fn() + Send + Sync>;

/// Avisado quando o portão barra um par pelo WhoIs (outra conta, tag,
/// compartilhado) com a janela de pareamento aberta.
pub type PairRefused = Arc<dyn Fn(Refusal) + Send + Sync>;

/// Avisado quando um aparelho entra numa sessão (a primeira conexão dele
/// ligada a ela): o aviso do SO "X entrou em …" da T7b (escolha 25).
pub type OnEnter = Arc<dyn Fn(PublicKey, uuid::Uuid) + Send + Sync>;

/// Um aparelho ligado a uma sessão agora (T7b, "aparelho X nesta sessão"):
/// um `Attached` que o portão entregou a uma ponte viva. Sai no `Detach`, no
/// `Exit` da sessão e no fim da ponte. Sessão é do daemon deste lado, aberta
/// por ele ou não.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub session: uuid::Uuid,
    pub device: PublicKey,
    /// Segundos Unix da primeira conexão dele ligada à sessão.
    pub since: i64,
}

struct Attachment {
    conn: u64,
    session: uuid::Uuid,
    device: PublicKey,
    since: i64,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Abre uma conexão nova com o `tyba-ptyd` local.
pub type DaemonDial = Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;
/// A pasta de hooks do guarda-corpo, conferida (e regravada) agora.
pub type HooksDir = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

/// O agente da sessão (paridade com o R2): o `tyba-ptyd` local, a pasta com
/// os shims do agente ([`ensure_agent_dir`]) e o socket do daemon local.
#[derive(Debug, Clone)]
pub struct LocalAgent {
    pub bin: PathBuf,
    pub wrapper_dir: PathBuf,
    pub socket: PathBuf,
}

/// O agente da sessão, conferido agora.
pub type AgentDir = Arc<dyn Fn() -> Result<LocalAgent, String> + Send + Sync>;

/// Grava (ou confere) os shims `claude` e `codex` do R2
/// ([`crate::remote::hooks::HookSet::agent`]) em `<base>/.tyba/remote-server/agent-<id>`:
/// o caminho que o shim e o `tyba-ptyd _jail` pulam ao procurar o agente de
/// verdade no `PATH` (sem isso, o shim chamaria a si mesmo). Pasta e
/// arquivos só do dono.
pub fn ensure_agent_dir(base: &std::path::Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let set = crate::remote::hooks::HookSet::agent();
    let dir = base.join(set.path());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, body) in set.files() {
        let path = dir.join(name);
        if std::fs::read(&path).ok().as_deref() != Some(body.as_bytes()) {
            std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(dir)
}

pub struct Config {
    pub key: Arc<DeviceKey>,
    pub pairings: Pairings,
    pub daemon: DaemonDial,
    /// A conta deste usuário (passwd), para o env mínimo.
    pub account: RemotePasswd,
    pub hooks: HooksDir,
    pub agent: AgentDir,
    pub limits: Limits,
    /// O sal do pid mascarado, guardado ([`salt::pid_salt`]): o mesmo daemon
    /// dá o mesmo pid ao par depois de o app reiniciar.
    pub pid_salt: [u8; salt::LEN],
    /// A pasta de dados privada do app: o aparelho de cada sessão aberta
    /// fica em `<base>/tailnet/gate` ([`owners`]).
    pub base: PathBuf,
    /// Se a leitura do registro pode ser servida agora ([`registry`]).
    pub registry: registry::RegistryServe,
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
    /// O fechador do `admit` foi chamado: revogação, logout, troca de nó
    /// ou "Derrubar".
    Revoked,
    /// Conexão de pareamento: entregue à janela ([`Gate::set_pairing`]).
    Pairing,
    /// Conexão de pareamento sem janela aberta: o fd fechou sem resposta.
    NoWindow,
    /// Rede, par ou daemon. Inclui o `Closed` limpo: nunca fim proposital.
    Dropped,
}

pub const SPAWN_REFUSED: &str = "o guarda-corpo deste aparelho não está pronto; a sessão não abre";
pub const SESSIONS_FULL: &str = "teto de sessões do tailnet; feche uma antes de abrir outra";
pub const SESSION_TAKEN: &str = "sessão já em uso";

/// Prazo de cada conversa do portão com o daemon (matar, listar).
const DAEMON_TIMEOUT: Duration = Duration::from_secs(5);
/// Quanto um `rid` da CLI remota vale no portão: o prazo do daemon e folga.
const RELAY_RID_TTL: Duration =
    Duration::from_secs(tyba_ptyd::relay::RELAY_DEADLINE.as_secs() + 10);
/// Quanto o fim da ponte espera a resposta dos `Spawn` em voo.
const SPAWN_DRAIN: Duration = Duration::from_secs(10);

pub struct Gate {
    cfg: Config,
    me: Mutex<Option<SelfInfo>>,
    rate: RateLimit,
    handshaking: Arc<AtomicUsize>,
    node_handshaking: Arc<KeySlots>,
    total: Arc<AtomicUsize>,
    known: Arc<Known>,
    sessions: Sessions,
    pairing: Mutex<Option<PairHook>>,
    pair_refused: Mutex<Option<PairRefused>>,
    on_sessions: Mutex<Option<OnSessions>>,
    on_conns: Mutex<Option<OnSessions>>,
    /// Quem está ligado a que sessão agora ([`Gate::presence`]).
    attached: Mutex<Vec<Attachment>>,
    next_conn: std::sync::atomic::AtomicU64,
    on_enter: Mutex<Option<OnEnter>>,
    /// O último aviso "X entrou" de cada (aparelho, sessão) ([`Gate::attach`]).
    entered: Mutex<HashMap<(PublicKey, uuid::Uuid), Instant>>,
    /// As leituras do daemon que o par dispara ([`Gate::side_read`]).
    read_rate: RateLimit,
    reads: Arc<AtomicUsize>,
    device_reads: Arc<KeySlots>,
    /// A escrita ao par de cada ponte viva, para o "Derrubar" dizer o motivo
    /// antes de fechar ([`Gate::drop_device`]).
    peers: Mutex<Vec<(u64, PublicKey, PeerWriter)>>,
    /// Os `rid` da CLI remota repassados e ainda sem resposta.
    relays: RelayRids,
}

type PeerWriter = Arc<Mutex<NoiseWrite<UnixStream>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Gate {
    pub fn new(enabled: bool, cfg: Config) -> Result<Arc<Gate>, String> {
        if !enabled {
            return Err("disabled".into());
        }
        let rate = RateLimit::new(cfg.limits.node_rate, cfg.limits.global_rate);
        let read_rate = RateLimit::new(cfg.limits.read_rate, cfg.limits.global_read_rate);
        let relays = RelayRids::new(
            cfg.limits.max_relays,
            cfg.limits.max_relays_per_device,
            RELAY_RID_TTL,
        );
        let store = owners::Owners::open(&cfg.base)?;
        let loaded = store.load()?;
        let checked = !loaded.is_empty();
        let sessions = Sessions::with_store(
            cfg.limits.max_sessions,
            cfg.limits.max_sessions_per_device,
            loaded,
            Box::new(move |all| store.save(all)),
        );
        let gate = Gate {
            cfg,
            me: Mutex::new(None),
            rate,
            handshaking: Default::default(),
            node_handshaking: Default::default(),
            total: Default::default(),
            known: Default::default(),
            sessions,
            pairing: Mutex::new(None),
            pair_refused: Mutex::new(None),
            on_sessions: Mutex::new(None),
            on_conns: Mutex::new(None),
            attached: Mutex::new(Vec::new()),
            next_conn: Default::default(),
            on_enter: Mutex::new(None),
            entered: Mutex::new(HashMap::new()),
            read_rate,
            reads: Default::default(),
            device_reads: Default::default(),
            peers: Mutex::new(Vec::new()),
            relays,
        };
        // As de antes que o daemon não tem mais saem. Sem daemon agora,
        // ficam: matar um id que já não existe não faz mal.
        if checked {
            gate.prune();
        }
        Ok(Arc::new(gate))
    }

    /// O estado do nó (o `on_change` do [`super::Node`]). Só serve em
    /// `Running`, e só depois de ligar a lista ao `StableNodeID` dele: um nó
    /// novo exige pareamento novo (decisão 8), e as sessões que o portão
    /// abriu morrem com as conexões. Gravação que falha = não serve.
    pub fn set_node(&self, state: &NodeState) {
        let me = match state {
            NodeState::Running { me } => me.stable_node_id.as_deref().and_then(|id| {
                let bound = self.cfg.pairings.bind_node(id);
                if bound == Ok(true) {
                    // Nó novo: as conexões já caíram.
                    self.end_sessions(self.sessions.take(None));
                }
                bound.ok().map(|_| me.clone())
            }),
            _ => None,
        };
        *lock(&self.me) = me;
    }

    /// Revoga o aparelho: a ponte cai na hora ([`Pairings::revoke`]) e as
    /// sessões que ele abriu morrem no daemon, mesmo se a gravação falhar.
    pub fn revoke(&self, key: &PublicKey) -> Result<bool, String> {
        let r = self.cfg.pairings.revoke(key);
        self.end_sessions(self.sessions.take(Some(key)));
        r
    }

    /// Logout do nó: toda ponte cai ([`Pairings::logout`]) e toda sessão que
    /// o portão abriu morre no daemon.
    pub fn logout(&self) -> Result<(), String> {
        let r = self.cfg.pairings.logout();
        self.end_sessions(self.sessions.take(None));
        r
    }

    /// As sessões abertas pelo portão e o aparelho de cada uma (T7:
    /// "aparelho X nesta sessão").
    pub fn sessions(&self) -> Vec<(uuid::Uuid, PublicKey)> {
        self.sessions.open()
    }

    /// "Derrubar" (T7b, quadro T4g, escolha 24): sem revogar, as conexões
    /// que o aparelho tem aqui caem **e as sessões ficam abertas** — as que
    /// ele abriu seguem na tabela dele (contam no teto e morrem se ele for
    /// revogado). Ele segue pareado e pode voltar. Quem tira a chave e fecha
    /// as sessões é o [`Gate::revoke`].
    ///
    /// Antes de fechar, cada ponte dele recebe o motivo
    /// ([`crate::daemon::client::DROPPED_BY_OWNER`], gate do T7b, C1): o
    /// cliente de lá trata como fim e não religa sozinho (só no "Reconectar"
    /// do dono de lá). A revogação não manda: o par não volta de jeito nenhum.
    pub fn drop_device(&self, key: &PublicKey) {
        let writers: Vec<PeerWriter> = lock(&self.peers)
            .iter()
            .filter(|(_, k, _)| k == key)
            .map(|(_, _, w)| w.clone())
            .collect();
        let notice = Frame::new(Reply::Error {
            seq: 0,
            message: crate::daemon::client::DROPPED_BY_OWNER.into(),
        });
        for w in writers {
            // Par lento ou já fora: o fechamento abaixo segue igual.
            let _ = write_frame(&mut *lock(&w), &notice);
        }
        self.cfg.pairings.disconnect(key, Direction::In);
    }

    /// Quem está ligado a que sessão agora, um por (sessão, aparelho), com a
    /// hora da primeira conexão dele ali.
    pub fn presence(&self) -> Vec<Presence> {
        let mut out: Vec<Presence> = Vec::new();
        for a in lock(&self.attached).iter() {
            match out
                .iter_mut()
                .find(|p| p.session == a.session && p.device == a.device)
            {
                Some(p) => p.since = p.since.min(a.since),
                None => out.push(Presence {
                    session: a.session,
                    device: a.device,
                    since: a.since,
                }),
            }
        }
        out
    }

    /// Quem é avisado quando um aparelho entra numa sessão.
    pub fn on_enter(&self, f: Option<OnEnter>) {
        *lock(&self.on_enter) = f;
    }

    /// A ponte `conn` do aparelho entregou um `Attached` da sessão. O aviso
    /// "X entrou" sai na primeira conexão dele ali, e no máximo uma vez a
    /// cada [`Limits::enter_every`] por (aparelho, sessão): o laço
    /// `Attach`/`Detach` não vira um aviso (e uma leitura do daemon) por
    /// volta (T8).
    fn attach(&self, conn: u64, device: PublicKey, session: uuid::Uuid) {
        let first = {
            let mut all = lock(&self.attached);
            if all.iter().any(|a| a.conn == conn && a.session == session) {
                return;
            }
            let first = !all
                .iter()
                .any(|a| a.device == device && a.session == session);
            all.push(Attachment {
                conn,
                session,
                device,
                since: unix_now(),
            });
            first
        };
        self.sessions_changed();
        if first && self.enter_due(device, session, Instant::now()) {
            let f = lock(&self.on_enter).clone();
            if let Some(f) = f {
                f(device, session);
            }
        }
    }

    /// O aviso de (`device`, `session`) pode sair agora? Marca a hora se
    /// sim. O mapa só guarda os da janela: os mais velhos saem a cada aviso.
    fn enter_due(&self, device: PublicKey, session: uuid::Uuid, now: Instant) -> bool {
        let every = self.cfg.limits.enter_every;
        let mut m = lock(&self.entered);
        if m.get(&(device, session))
            .is_some_and(|t| now.saturating_duration_since(*t) < every)
        {
            return false;
        }
        m.retain(|_, t| now.saturating_duration_since(*t) < every);
        m.insert((device, session), now);
        true
    }

    /// Uma leitura do daemon disparada pelo par `device` (o `RegistryGet`, a
    /// poda do `Spawn` no teto), que abre uma conexão própria: só dentro da
    /// taxa e das vagas ([`Limits::read_rate`]). `None`: recusada; a vaga
    /// solta no `drop`.
    fn side_read(&self, device: &PublicKey) -> Option<(Slot, limit::KeySlot)> {
        let lim = &self.cfg.limits;
        let key = device.to_hex();
        let mine = KeySlots::take(&self.device_reads, &key, lim.max_reads_per_device)?;
        let all = Slot::take(&self.reads, lim.max_reads)?;
        self.read_rate
            .take(&key, Instant::now())
            .then_some((all, mine))
    }

    /// A ponte `conn` saiu da sessão (`Some`) ou acabou (`None`).
    fn detach(&self, conn: u64, session: Option<uuid::Uuid>) {
        let changed = {
            let mut all = lock(&self.attached);
            let before = all.len();
            all.retain(|a| a.conn != conn || session.is_some_and(|s| s != a.session));
            all.len() != before
        };
        if changed {
            self.sessions_changed();
        }
    }

    /// O nome de cada sessão `ids` no daemon (o `label` do `List`), para a
    /// tela dizer quais caem na revogação e onde o aparelho está. Texto que
    /// pode ter vindo do par (o `Spawn` dele leva o nome): o daemon já o
    /// passou pelo `clean_label`, e aqui ainda vai a redação. Sem daemon,
    /// vazio (a tela mostra só a contagem).
    pub fn labels(&self, ids: &[uuid::Uuid]) -> HashMap<uuid::Uuid, String> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return out;
        }
        let Some((mut input, mut out_conn)) = self.daemon_conn() else {
            return out;
        };
        if write_frame(&mut out_conn, &Frame::new(Request::List { seq: 1 })).is_err() {
            return out;
        }
        loop {
            match read_frame::<Reply>(&mut input) {
                Ok(Some(Frame {
                    header: Reply::Ptys { ptys, .. },
                    ..
                })) => {
                    for p in ptys {
                        if !ids.contains(&p.id) {
                            continue;
                        }
                        let label = tyba_ptyd::protocol::clean_label(p.label)
                            .map(|l| crate::session::redact::redact(&l).into_owned());
                        if let Some(l) = label {
                            out.insert(p.id, l);
                        }
                    }
                    return out;
                }
                Ok(Some(_)) => {}
                _ => return out,
            }
        }
    }

    /// Liga (ou solta, com `None`) a janela de pareamento aberta à mão.
    pub fn set_pairing(&self, hook: Option<PairHook>) {
        *lock(&self.pairing) = hook;
    }

    /// Quem é avisado quando o portão barra um par pelo WhoIs com a janela
    /// aberta (o serviço fecha a janela e mostra o motivo).
    pub fn set_pair_refused(&self, hook: Option<PairRefused>) {
        *lock(&self.pair_refused) = hook;
    }

    /// Quem é avisado quando uma conexão de aparelho entra (`admit`) ou cai:
    /// a contagem "conectado agora" da tela muda.
    pub fn on_conns(&self, f: Option<OnSessions>) {
        *lock(&self.on_conns) = f;
    }

    fn conns_changed(&self) {
        let f = lock(&self.on_conns).clone();
        if let Some(f) = f {
            f();
        }
    }

    /// Quem é avisado quando a tabela de [`Gate::sessions`] muda.
    pub fn on_sessions(&self, f: Option<OnSessions>) {
        *lock(&self.on_sessions) = f;
    }

    /// Avisa depois de a mudança já valer em [`Gate::sessions`] (e fora da
    /// trava da tabela: quem é avisado pode relê-la na hora).
    fn sessions_changed(&self) {
        let f = lock(&self.on_sessions).clone();
        if let Some(f) = f {
            f();
        }
    }

    /// As abertas que saíram da tabela: o aviso e depois a morte no daemon.
    fn end_sessions(&self, open: Vec<uuid::Uuid>) {
        if !open.is_empty() {
            self.sessions_changed();
        }
        self.kill(open);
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
        let raw = peer.clone();
        let peer = match check_peer(&me, &peer) {
            Ok(p) => p,
            Err(why) => {
                let hook = lock(&self.pair_refused).clone();
                if let Some(hook) = hook {
                    hook(why);
                }
                return Err(Refused::Peer(why));
            }
        };
        if !self.rate.take(peer.stable_node_id(), Instant::now()) {
            return Err(Refused::Rate);
        }
        let total = Slot::take(&self.total, lim.max_total).ok_or(Refused::Busy)?;
        let handshaking =
            Slot::take(&self.handshaking, lim.max_handshaking).ok_or(Refused::Busy)?;
        let node_handshaking = KeySlots::take(
            &self.node_handshaking,
            peer.stable_node_id(),
            lim.max_handshaking_per_node,
        )
        .ok_or(Refused::Busy)?;
        let stream = UnixStream::from(fd);
        let gate = self.clone();
        std::thread::Builder::new()
            .name("tailnet-gate".into())
            .spawn(move || {
                let _total = total;
                gate.serve(&me, &peer, raw, stream, (handshaking, node_handshaking))
            })
            .map_err(|_| Refused::Busy)
    }

    fn serve(
        self: &Arc<Self>,
        me: &SelfInfo,
        peer: &VerifiedPeer,
        raw: PeerInfo,
        mut stream: UnixStream,
        handshaking: (Slot, limit::KeySlot),
    ) -> End {
        let lim = &self.cfg.limits;
        let Some(my_id) = me.stable_node_id.as_deref() else {
            return End::Handshake(noise::Error::BadBinding);
        };
        let _ = stream.set_read_timeout(Some(lim.handshake_timeout));
        match peek_byte(&stream) {
            Ok(PAIR_PREFACE) => {
                drop(handshaking);
                let mut one = [0u8; 1];
                let hook = lock(&self.pairing).clone();
                return match hook {
                    Some(hook) if stream.read_exact(&mut one).is_ok() => {
                        hook(raw, stream);
                        End::Pairing
                    }
                    _ => End::NoWindow,
                };
            }
            Ok(_) => {}
            Err(e) => return End::Handshake(noise::Error::Io(e.kind())),
        }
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
                self.cfg.pairings.authorize(k, peer, Direction::In)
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
        let live = match self.cfg.pairings.admit(
            &key,
            peer,
            Direction::In,
            lim.max_per_device,
            move || {
                let _ = closer.shutdown(Shutdown::Both);
            },
        ) {
            Ok(l) => l,
            Err(e) => return End::Admit(e),
        };
        self.conns_changed();
        let end = self.bridge(stream, transport, key, &live);
        let revoked = live.revoked();
        // A conexão sai da contagem antes do aviso: quem relê vê o número novo.
        drop(live);
        self.conns_changed();
        if revoked {
            End::Revoked
        } else {
            end
        }
    }

    fn bridge(
        self: &Arc<Self>,
        stream: UnixStream,
        transport: Transport,
        device: PublicKey,
        live: &Live,
    ) -> End {
        let lim = &self.cfg.limits;
        let conn = self
            .next_conn
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (Ok(rx_io), Ok(tx_io), Ok(peer_closer)) =
            (stream.try_clone(), stream.try_clone(), stream.try_clone())
        else {
            return End::Dropped;
        };
        let _ = stream.set_write_timeout(Some(lim.write_timeout));
        // O `Hello` lê com o prazo do socket; só depois dele a leitura do par
        // passa a esperar no `poll` (ver [`PeerRead`]).
        let untimed = Arc::new(AtomicBool::new(false));
        let rx_io = PeerRead {
            io: rx_io,
            untimed: untimed.clone(),
        };
        let (rx, tx) = transport.split(rx_io, tx_io);
        let mut from_peer = NoiseRead::new(rx);
        let to_peer = Arc::new(Mutex::new(NoiseWrite(tx)));
        lock(&self.peers).push((conn, device, to_peer.clone()));
        let _unlisted = Unlist { gate: self, conn };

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
        untimed.store(true, std::sync::atomic::Ordering::SeqCst);
        if live.revoked() {
            let _ = stream.shutdown(Shutdown::Both);
            return End::Revoked;
        }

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
        // Sessões que nasceram no daemon sem que o `Spawned` chegasse ao par.
        let undelivered: Arc<Mutex<Vec<uuid::Uuid>>> = Arc::default();
        // Do daemon ao par por uma fila com teto e uma thread que escreve
        // (T8): a leitura do daemon nunca espera o par. Par lento demais = a
        // ponte cai (ver [`Limits::peer_backlog`]).
        let queue = Arc::new(PeerQueue::new(lim.peer_backlog, lim.peer_backlog_frames));
        let writer = {
            let (queue, to_peer, undelivered) =
                (queue.clone(), to_peer.clone(), undelivered.clone());
            let Ok(closer) = stream.try_clone() else {
                let _ = daemon.shutdown(Shutdown::Both);
                return End::Dropped;
            };
            std::thread::Builder::new()
                .name("tailnet-gate-writer".into())
                .spawn(move || {
                    while let Some((f, born)) = queue.pop() {
                        if write_frame(&mut *lock(&to_peer), &f).is_err() {
                            let mut lost = born;
                            lost.extend(queue.fail());
                            lock(&undelivered).extend(lost);
                            let _ = closer.shutdown(Shutdown::Both);
                            return;
                        }
                    }
                })
        };
        let Ok(writer) = writer else {
            let _ = daemon.shutdown(Shutdown::Both);
            let _ = stream.shutdown(Shutdown::Both);
            return End::Dropped;
        };
        let replies = {
            let (gate, pending, queue) = (self.clone(), pending.clone(), queue.clone());
            let undelivered = undelivered.clone();
            std::thread::Builder::new()
                .name("tailnet-gate-replies".into())
                .spawn(move || {
                    let mut input = BufReader::new(daemon_in);
                    // Segue lendo depois de o par cair: o `Spawned` de um
                    // `Spawn` em voo ainda tem de chegar (ver o fim da ponte).
                    // Pelo `poll`: quem a encerra é o `shutdown` do fim da
                    // ponte, que o `recv` puro do macOS pode perder.
                    while let Ok(Some(f)) = read_frame::<Reply>(&mut WokenRead(&mut input)) {
                        let mut born = Vec::new();
                        let spawned = |id, ok| {
                            gate.spawn_resolved(id, ok);
                            if ok {
                                born.push(id);
                            }
                        };
                        let mask = |p| mask(&gate.cfg.pid_salt, p);
                        let Some(f) = filter::reply(f, &gate.known, &pending, mask, spawned) else {
                            continue;
                        };
                        // Quem está nesta sessão (T7b): o `Attached` vivo entra
                        // antes de chegar ao par, para quem o recebe já ver a
                        // presença; se a escrita falhar, o fim da ponte o tira.
                        if let Reply::Attached {
                            id, exited: None, ..
                        } = &f.header
                        {
                            if !queue.is_gone() {
                                gate.attach(conn, device, *id);
                            }
                        }
                        // CLI remota: o `rid` fica preso a este aparelho e a
                        // esta ponte antes de o pedido sair. Sem vaga (ou
                        // com o par já fora), não sai: o daemon o encerra
                        // no prazo dele.
                        if let Reply::RelayAsk { rid, .. } = &f.header {
                            if queue.is_gone()
                                || !gate.relays.issue(rid, &device, conn, Instant::now())
                            {
                                continue;
                            }
                        }
                        let exit = match &f.header {
                            Reply::Exit { id, .. } => Some(*id),
                            _ => None,
                        };
                        if let Err(lost) = queue.push(f, born) {
                            lock(&undelivered).extend(lost);
                            let _ = peer_closer.shutdown(Shutdown::Both);
                        }
                        // O `Exit` dela sai.
                        if let Some(id) = exit {
                            gate.detach(conn, Some(id));
                        }
                    }
                    let _ = peer_closer.shutdown(Shutdown::Both);
                })
        };
        let Ok(replies) = replies else {
            let _ = daemon.shutdown(Shutdown::Both);
            let _ = stream.shutdown(Shutdown::Both);
            queue.close();
            let _ = writer.join();
            return End::Dropped;
        };

        while let Ok(Some(frame)) =
            read_frame_within::<Request>(&mut from_peer, lim.max_header, lim.max_body)
        {
            // A marca vem antes do fechamento do socket (`pairing::close_all`),
            // e é ela que vale: revogada ou derrubada, a conexão não repassa
            // mais nada, nem o que o socket ainda entregar.
            if live.revoked() {
                break;
            }
            let sent = match filter::request(frame, &self.known, &pending) {
                Verdict::Forward(f) => {
                    let f = self.relay_attach(f, &device);
                    match &f.header {
                        Request::Detach { id, .. } => self.detach(conn, Some(*id)),
                        // Digitar, redimensionar ou matar sem `Attach` também
                        // é estar na sessão (gate do T7b, S2): aparece na
                        // faixa, na pílula e no aviso, e sai no fim da ponte.
                        Request::Write { id, .. }
                        | Request::Resize { id, .. }
                        | Request::Kill { id, .. } => self.attach(conn, device, *id),
                        _ => {}
                    }
                    write_frame(&mut daemon_out, &f)
                }
                Verdict::Refuse(r) => write_frame(&mut *lock(&to_peer), &r),
                // Só a resposta do aparelho (e da ponte) que recebeu o
                // `RelayAsk`, uma vez: qualquer outra não chega ao daemon.
                Verdict::Answer { seq, rid, frame } => {
                    if self.relays.redeem(&rid, &device, conn, Instant::now()) {
                        write_frame(&mut daemon_out, &frame)
                    } else {
                        pending.cancel_ack(seq);
                        let r = Reply::Error {
                            seq,
                            message: filter::RELAY_UNKNOWN.into(),
                        };
                        write_frame(&mut *lock(&to_peer), &Frame::new(r))
                    }
                }
                Verdict::Registry(seq) => {
                    let r = self.registry_reply(seq, &device);
                    write_frame(&mut *lock(&to_peer), &r)
                }
                Verdict::Open(s) => match self.open(&s, &device) {
                    Ok(req) => write_frame(&mut daemon_out, &Frame::new(req)),
                    Err(message) => {
                        pending.cancel_spawn(s.seq);
                        let r = Reply::Error {
                            seq: s.seq,
                            message: message.into(),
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
        let _ = stream.shutdown(Shutdown::Both);
        self.detach(conn, None);
        // `Spawn` em voo: o daemon pode criar a sessão depois de o par cair
        // (`Sweep::Never`, sem dono). Espera a resposta dele pela mesma
        // conexão (o daemon atende cada conexão em ordem) e mata a que
        // nasceu sem o `Spawned` chegar ao par. Nunca um `Kill` às cegas: o
        // id pode ser o de uma sessão que não é do portão, e o daemon
        // recusaria o spawn.
        let until = Instant::now() + SPAWN_DRAIN;
        while !pending.spawns().is_empty() && !replies.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = daemon.shutdown(Shutdown::Both);
        let _ = replies.join();
        // O par já fechou: o que sobrou na fila não chega (e conta no
        // `undelivered`).
        lock(&undelivered).extend(queue.fail());
        queue.close();
        let _ = writer.join();
        // Um `Attached` que entrou entre o fim da ponte e o fim das respostas.
        self.detach(conn, None);
        // Os `rid` desta ponte não voltam mais.
        self.relays.forget_conn(conn);
        let orphans = std::mem::take(&mut *lock(&undelivered));
        self.kill(orphans.clone());
        let forgot = !orphans.is_empty();
        for id in orphans {
            self.sessions.forget(id);
        }
        if forgot {
            self.sessions_changed();
        }
        // Spawn sem resposta nem no prazo: a reserva sai (o id pode nem ser
        // do portão).
        for id in pending.spawns() {
            self.sessions.cancel(id);
        }
        End::Dropped
    }

    /// O `Attach` como vai ao daemon: o `relay` só fica para o aparelho que
    /// abriu a sessão pelo portão. Para qualquer outro (ou sessão da grade,
    /// que não nasceu pelo portão), o `attach` segue, sem `relay`: ele vê a
    /// sessão e digita nela, mas não responde ao `tyba` de lá.
    fn relay_attach(&self, mut frame: Frame<Request>, device: &PublicKey) -> Frame<Request> {
        if let Request::Attach { id, relay, .. } = &mut frame.header {
            *relay = *relay && self.sessions.opened_by(*id, device);
        }
        frame
    }

    /// Um `Spawn` do portão se resolveu no daemon. Aberto sem a reserva (o
    /// aparelho foi revogado enquanto abria): a sessão é do portão e morre.
    fn spawn_resolved(&self, id: uuid::Uuid, ok: bool) {
        if !ok {
            self.sessions.cancel(id);
        } else if !self.sessions.confirm(id) {
            self.kill(vec![id]);
        } else {
            // Abriu: agora aparece em `sessions()`.
            self.sessions_changed();
        }
    }

    /// O spawn da sessão nova, todo deste lado, já reservado na tabela do
    /// aparelho. `Err`: a mensagem ao par. Sem guarda-corpo (hooks ou
    /// agente) ou com a conta fora do formato, não há sessão; o motivo não
    /// vai ao par (tem caminho local).
    fn open(&self, s: &NewSession, device: &PublicKey) -> Result<Request, &'static str> {
        let spawn = self.build(s).ok_or(SPAWN_REFUSED)?;
        let reserved = match self.sessions.reserve(s.id, device) {
            // Cheio: talvez com sessões que já acabaram; o daemon diz quais.
            // A releitura conta na taxa do par (T8): `Spawn` no teto em laço
            // não vira um `List` por pedido.
            Err(Full::Cap) => match self.side_read(device) {
                Some(_read) => {
                    self.prune();
                    self.sessions.reserve(s.id, device)
                }
                None => Err(Full::Cap),
            },
            r => r,
        };
        match reserved {
            Ok(()) => Ok(spawn),
            Err(Full::Cap) => Err(SESSIONS_FULL),
            Err(Full::Taken) => Err(SESSION_TAKEN),
            Err(Full::Store) => Err(SPAWN_REFUSED),
        }
    }

    fn build(&self, s: &NewSession) -> Option<Request> {
        let dir = (self.cfg.hooks)().ok()?;
        let agent = (self.cfg.agent)().ok()?;
        let agent = agent_env(&agent)?;
        let spawn = guarded_spawn(&self.cfg.account, s.id, false, agent, |base| {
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
            // CLI remota: o daemon põe o `TYBA_RELAY_TOKEN` no env da
            // sessão; quem responde é o par que se ligar com `relay`.
            relay: true,
        })
    }
}

impl Gate {
    /// Uma conexão própria com o daemon, já com o `Hello`.
    fn daemon_conn(&self) -> Option<(BufReader<UnixStream>, UnixStream)> {
        let conn = (self.cfg.daemon)().ok()?;
        conn.set_read_timeout(Some(DAEMON_TIMEOUT)).ok()?;
        conn.set_write_timeout(Some(DAEMON_TIMEOUT)).ok()?;
        let mut out = conn.try_clone().ok()?;
        let mut input = BufReader::new(conn);
        let v = tyba_ptyd::protocol::PROTOCOL_VERSION;
        write_frame(&mut out, &Frame::new(Request::Hello { v })).ok()?;
        match read_frame::<Reply>(&mut input) {
            Ok(Some(f)) if matches!(f.header, Reply::HelloOk { .. }) => Some((input, out)),
            _ => None,
        }
    }

    /// Mata `ids` no daemon e espera as respostas (com prazo).
    fn kill(&self, ids: Vec<uuid::Uuid>) {
        if ids.is_empty() {
            return;
        }
        let Some((mut input, mut out)) = self.daemon_conn() else {
            return;
        };
        for (seq, id) in (1u64..).zip(&ids) {
            if write_frame(&mut out, &Frame::new(Request::Kill { seq, id: *id })).is_err() {
                return;
            }
        }
        let mut left = ids.len();
        while left > 0 {
            match read_frame::<Reply>(&mut input) {
                Ok(Some(Frame {
                    header: Reply::Ok { .. } | Reply::Error { .. },
                    ..
                })) => left -= 1,
                Ok(Some(_)) => {}
                _ => return,
            }
        }
    }

    /// Tira da tabela as sessões abertas que o daemon não tem mais vivas.
    fn prune(&self) {
        let Some((mut input, mut out)) = self.daemon_conn() else {
            return;
        };
        if write_frame(&mut out, &Frame::new(Request::List { seq: 1 })).is_err() {
            return;
        }
        loop {
            match read_frame::<Reply>(&mut input) {
                Ok(Some(Frame {
                    header: Reply::Ptys { ptys, .. },
                    ..
                })) => {
                    let alive: Vec<_> = ptys
                        .iter()
                        .filter(|p| p.exited.is_none())
                        .map(|p| p.id)
                        .collect();
                    if self.sessions.retain_alive(&alive) {
                        self.sessions_changed();
                    }
                    return;
                }
                Ok(Some(_)) => {}
                _ => return,
            }
        }
    }
}

/// O primeiro byte da conexão, sem consumir (respeita o prazo de leitura).
fn peek_byte(s: &UnixStream) -> io::Result<u8> {
    use std::os::fd::AsRawFd;
    let mut b = 0u8;
    loop {
        // SAFETY: escreve no máximo 1 byte em `b`, que vive até o fim.
        let n = unsafe { libc::recv(s.as_raw_fd(), (&mut b as *mut u8).cast(), 1, libc::MSG_PEEK) };
        match n {
            1 => return Ok(b),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            _ => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

/// `TYBA_BIN`, `TYBA_WRAPPER_DIR` e `TYBA_PTYD_SOCKET` da sessão, os mesmos
/// do R2 ([`agent_vars`]). `None` (sem sessão): caminho relativo, com
/// controle, pasta com `:` (o rc a põe no `PATH`) ou fora do padrão das
/// pastas de agente (o shim e o `_jail` não a pulariam e se chamariam).
fn agent_env(a: &LocalAgent) -> Option<Vec<(String, String)>> {
    fn ok(p: &std::path::Path) -> Option<&str> {
        p.is_absolute()
            .then(|| p.to_str())
            .flatten()
            .filter(|s| !s.chars().any(char::is_control))
    }
    let (bin, wrapper, socket) = (ok(&a.bin)?, ok(&a.wrapper_dir)?, ok(&a.socket)?);
    if wrapper.contains(':') || !tyba_ptyd::jail::is_agent_dir(&a.wrapper_dir) {
        return None;
    }
    Some(agent_vars(bin, wrapper, socket))
}

/// O pid do daemon como o par o vê: igual para o mesmo pid com o mesmo sal
/// (guardado: sobrevive ao reinício do app, [`salt`]), sem dizer qual é.
fn mask(salt: &[u8; salt::LEN], pid: u32) -> u32 {
    let h = Sha256::new()
        .chain_update(salt)
        .chain_update(pid.to_be_bytes())
        .finalize();
    u32::from_be_bytes([h[0], h[1], h[2], h[3]])
}

/// A fila do daemon para o par de uma ponte (T8): quem lê o daemon põe, a
/// thread que escreve ao par tira. Com o par lento, a fila cresce até
/// `cap` bytes e, passando disso, o par é dado por perdido (a ponte cai):
/// a leitura do daemon nunca espera o par, e com ela a saída do PTY daqui
/// para todo mundo (princípio 4). Um quadro sozinho sempre entra (o anel de
/// um `Attached` pode passar do teto). Cada quadro leva os ids das sessões
/// que ele confirma (`Spawned`): os que não chegam ao par voltam de
/// [`PeerQueue::push`] e [`PeerQueue::fail`] para o fim da ponte matar.
struct PeerQueue {
    cap: usize,
    max_frames: usize,
    state: Mutex<QueueState>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct QueueState {
    frames: std::collections::VecDeque<(Frame<Reply>, Vec<uuid::Uuid>, usize)>,
    bytes: usize,
    /// O par caiu ou ficou para trás: nada mais entra nem sai.
    gone: bool,
    /// A ponte acabou: o escritor esvazia a fila e sai.
    closed: bool,
}

/// O peso de um quadro na fila: o quadro inteiro como vai ao fio
/// (tamanhos, cabeçalho e corpo). O cabeçalho conta: o `Ptys` não tem corpo
/// e pode ser grande (gate do T8b, S1).
fn queued_size(f: &Frame<Reply>) -> usize {
    let header = serde_json::to_vec(&f.header)
        .map(|h| h.len())
        .unwrap_or(tyba_ptyd::protocol::MAX_HEADER_BYTES as usize);
    8 + header + f.body.len()
}

impl PeerQueue {
    fn new(cap: usize, max_frames: usize) -> PeerQueue {
        PeerQueue {
            cap,
            max_frames,
            state: Mutex::default(),
            ready: std::sync::Condvar::new(),
        }
    }

    /// Põe `f` na fila. `Err`: o par já tinha caído ou passou do teto agora
    /// (e caiu), com os ids que não chegam a ele.
    fn push(&self, f: Frame<Reply>, born: Vec<uuid::Uuid>) -> Result<(), Vec<uuid::Uuid>> {
        let size = queued_size(&f);
        let mut s = lock(&self.state);
        if s.gone {
            return Err(born);
        }
        let full = s.bytes.saturating_add(size) > self.cap || s.frames.len() >= self.max_frames;
        if !s.frames.is_empty() && full {
            drop(s);
            let mut lost = born;
            lost.extend(self.fail());
            return Err(lost);
        }
        s.bytes += size;
        s.frames.push_back((f, born, size));
        self.ready.notify_all();
        Ok(())
    }

    /// O próximo quadro, esperando um. `None`: o par caiu, ou a ponte
    /// acabou e a fila esvaziou.
    fn pop(&self) -> Option<(Frame<Reply>, Vec<uuid::Uuid>)> {
        let mut s = lock(&self.state);
        loop {
            if s.gone {
                return None;
            }
            if let Some((f, born, size)) = s.frames.pop_front() {
                s.bytes -= size;
                return Some((f, born));
            }
            if s.closed {
                return None;
            }
            s = self.ready.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// O par caiu: a fila se esvazia sem sair, e os ids que ela levava
    /// voltam.
    fn fail(&self) -> Vec<uuid::Uuid> {
        let mut s = lock(&self.state);
        s.gone = true;
        s.bytes = 0;
        let lost = s.frames.drain(..).flat_map(|(_, born, _)| born).collect();
        self.ready.notify_all();
        lost
    }

    fn is_gone(&self) -> bool {
        lock(&self.state).gone
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.ready.notify_all();
    }
}

/// O socket do par na ponte. Com prazo (o `Hello`) lê direto: o prazo é o
/// `set_read_timeout` do socket, que um `poll` sem prazo na frente anularia.
/// Depois do `Hello` a leitura não tem prazo e espera no `poll` antes do
/// `recv`: quem a encerra é um `shutdown` neste mesmo socket, feito de outra
/// thread (revogar, derrubar, o fim das respostas, a escrita que falhou), e o
/// `recv` puro do macOS pode perdê-lo (ver [`tyba_ptyd::woken`]).
struct PeerRead {
    io: UnixStream,
    untimed: Arc<AtomicBool>,
}

impl Read for PeerRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.untimed.load(std::sync::atomic::Ordering::SeqCst) {
            wait_readable(&self.io);
        }
        self.io.read(buf)
    }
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
/// Tira a ponte `conn` da lista do "Derrubar" quando ela acaba, por
/// qualquer saída.
struct Unlist<'a> {
    gate: &'a Gate,
    conn: u64,
}

impl Drop for Unlist<'_> {
    fn drop(&mut self) {
        lock(&self.gate.peers).retain(|(c, _, _)| *c != self.conn);
    }
}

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
