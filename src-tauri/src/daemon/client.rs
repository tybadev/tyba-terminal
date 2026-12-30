//! O lado do app: os PTYs do daemon vistos pelas traits `MasterPty`/`Child`
//! do `portable-pty` — a mesma costura do spawn enjaulado do Windows. O
//! `PtyPool` recebe o par `(master, child)` e segue igual: lê, escreve,
//! redimensiona, consulta o grupo em primeiro plano e mata, tudo pelo socket.
//!
//! Duas espécies de conexão:
//! - **controle**, uma só: pedidos e respostas (`spawn`, `write`, `resize`,
//!   `kill`, consulta). Ela nunca recebe saída de PTY, então a thread que a
//!   lê nunca espera por aba nenhuma e toda resposta chega.
//! - **dados**, uma por PTY: só o `attach` e, depois, `Output`/`Exit`
//!   daquele PTY. A fila até o leitor do pool tem teto e o envio espera,
//!   como no PTY dentro do app: aba que não dá conta segura o PRÓPRIO
//!   processo (o daemon espera para entregar), nunca a saída das outras, e
//!   nada se perde — o `Exit` chega sempre.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use portable_pty::{Child, ChildKiller, CommandBuilder, ExitStatus, MasterPty, PtySize};
use uuid::Uuid;

use super::protocol::{
    read_frame, write_frame, Frame, Opaque, PtyInfo, RegistryVersion, Reply, Request, Sweep,
    MAX_BODY_BYTES, PROTOCOL_VERSION,
};

/// O token do pane (M6-B) no env do processo. O daemon o guarda como
/// metadado opaco e o devolve no `list` (D5): o app religado reconhece os
/// eventos do plugin de um processo que nasceu antes do ⌘Q.
const PANE_TOKEN_ENV: &str = "TYBA_PANE_TOKEN";

const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Teto de uma resposta comum. O daemon responde na hora (a escrita vai para
/// a fila do PTY); passar disso é daemon travado, e o app não trava junto.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// `spawn` abre o PTY e faz `fork`/`exec`: mais folga.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(10);
/// A consulta roda sob o lock do pool (`line_echo`, `foreground_group`):
/// curta, e na falta de resposta vale "não sei".
const QUERY_TIMEOUT: Duration = Duration::from_secs(1);
/// Escrita no socket que não anda (daemon parado): erro, não app parado.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Pedaços de saída entre a conexão de dados e o leitor do pool. Com a fila
/// cheia a thread de dados para de ler o socket, e o daemon espera.
const OUTPUT_CHUNKS: usize = 64;
/// Teto da reabertura da conexão de controle, do `connect` ao `hello` (D6):
/// quem pede pode estar segurando o lock do pool.
const REOPEN_TIMEOUT: Duration = Duration::from_secs(2);

/// Os tetos de uma conversa com o daemon. O local responde na hora; o
/// remoto passa pelo SSH (master, Wi-Fi, ponte que sobe um `ssh` exec por
/// conexão) e tem os dele, na ordem do `TALK_DEADLINE` do R1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Deadlines {
    hello: Duration,
    reply: Duration,
    query: Duration,
    write: Duration,
    reopen: Duration,
}

const LOCAL_DEADLINES: Deadlines = Deadlines {
    hello: HELLO_TIMEOUT,
    reply: REPLY_TIMEOUT,
    query: QUERY_TIMEOUT,
    write: WRITE_TIMEOUT,
    reopen: REOPEN_TIMEOUT,
};

/// No remoto a consulta (`line_echo`) sai da fila da aba de host
/// (`pty::OnHost`), fora do lock do pool e da main thread; o prazo menor
/// só encurta a fila que espera atrás dela.
const REMOTE_DEADLINES: Deadlines = Deadlines {
    hello: Duration::from_secs(20),
    reply: Duration::from_secs(20),
    query: Duration::from_secs(5),
    write: Duration::from_secs(20),
    reopen: Duration::from_secs(20),
};

/// O que segura uma conexão aberta por um conector remoto (o `ssh` da
/// ponte): vive enquanto a conexão for usada e, ao sair, derruba o que
/// subiu para ela.
pub type Keep = Arc<dyn Send + Sync>;

/// Abre uma conexão com um daemon remoto que não é um caminho local: a
/// ponte por stdio (`remote::bridge`). Cada chamada é uma conexão nova (a
/// de controle, a de cada PTY e a da reabertura).
pub trait Dial: Send + Sync {
    fn dial(&self) -> Result<(UnixStream, Keep), String>;
}

/// Por onde o cliente abre cada conexão com o daemon (R2, bloco 1).
///
/// - `Local`: o daemon desta máquina. Só ele é subido pelo app
///   ([`connect_or_start`], `setsid`), e só o pid dele é real aqui.
/// - `Forwarded`: o socket local de um `-O forward` (`ssh::stream_forward`)
///   até o daemon de um host SSH.
/// - `Bridge`: a ponte por stdio até o daemon de um host SSH.
/// - `Tailnet`: o portão do TYBA de outro aparelho pelo tailnet (T6), pela
///   ponte cifrada de [`crate::tailnet::connect`]. O spawn não leva `argv`
///   nem `env`: quem monta é o portão de lá ([`DaemonClient::spawn_tailnet`]).
///
/// Os remotos nunca sobem nada local: quem põe o daemon de lá de pé é o
/// `_remote ensure` (ou o app de lá, no tailnet), antes do conector existir.
/// Os pids que vêm deles são de outra máquina e não saem do cliente (ver
/// [`DaemonClient::is_remote`]).
#[derive(Clone)]
pub enum Connector {
    Local(PathBuf),
    Forwarded(PathBuf),
    Bridge(Arc<dyn Dial>),
    Tailnet(Arc<dyn Dial>),
}

impl Connector {
    fn is_remote(&self) -> bool {
        !matches!(self, Connector::Local(_))
    }

    fn is_tailnet(&self) -> bool {
        matches!(self, Connector::Tailnet(_))
    }

    fn deadlines(&self) -> Deadlines {
        if self.is_remote() {
            REMOTE_DEADLINES
        } else {
            LOCAL_DEADLINES
        }
    }

    /// Texto que veio do daemon (erro, resposta fora do esperado): no
    /// remoto é do host, e sai daqui redigido.
    fn told(&self, text: String) -> String {
        if self.is_remote() {
            crate::session::redact::redact(&text).into_owned()
        } else {
            text
        }
    }

    /// "`what` <resposta>". No remoto, sem a resposta: o `Debug` dela pode
    /// trazer pid ou `meta` do host (`HelloOk`, `Spawned`, `Ptys`).
    fn unexpected(&self, what: &str, reply: &impl std::fmt::Debug) -> String {
        if self.is_remote() {
            what.trim_end_matches(':').to_string()
        } else {
            format!("{what} {reply:?}")
        }
    }

    /// Uma conexão nova. `limit`: teto do `connect` (a reabertura); sem ele,
    /// o `connect` de sempre.
    fn dial(&self, limit: Option<Duration>) -> Result<(UnixStream, Option<Keep>), String> {
        match self {
            Connector::Local(socket) | Connector::Forwarded(socket) => match limit {
                Some(limit) => super::previous::connect_within(socket, limit),
                None => UnixStream::connect(socket).map_err(|e| e.to_string()),
            }
            .map(|stream| (stream, None)),
            Connector::Bridge(dial) | Connector::Tailnet(dial) => {
                dial.dial().map(|(stream, keep)| (stream, Some(keep)))
            }
        }
    }
}

/// Em cima de quê uma troca inteira do registro entra
/// ([`DaemonClient::registry_replace`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryBase {
    /// O snapshot conhecido: o daemon recusa se o registro mudou desde ele.
    Version(RegistryVersion),
    /// A migração do SQLite do app: só no registro nunca gravado e só no
    /// daemon local.
    Migrate,
}

/// Um processo no daemon remoto ([`DaemonClient::spawn_remote`]): tudo
/// explícito, montado para o servidor. Nada do `CommandBuilder` local (env,
/// pasta, token do pane) passa por aqui.
#[derive(Debug, Clone, Default)]
pub struct RemoteSpawn {
    pub argv: Vec<String>,
    /// O env INTEIRO do processo lá (o do daemon nunca vaza para ele).
    pub env: Vec<(String, String)>,
    /// Pasta no servidor; `None`, a do daemon.
    pub cwd: Option<String>,
    /// O nome da aba, gravado lá para a lista de outro TYBA (decisão 13).
    pub label: Option<String>,
    /// CLI remota (v9 + relay): o daemon de lá põe `TYBA_RELAY_TOKEN` no
    /// env do processo, e o `tyba` dele pergunta a este app.
    pub relay: bool,
}

/// O par que o `PtyPool` recebe, igual ao do spawn enjaulado.
pub type PtyPair = (Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>);

/// A recusa do filtro do portão do tailnet a um id que o par não pode
/// tocar (`tailnet::gate::filter::UNKNOWN_ID`): o pedido não chegou ao
/// daemon de lá. Aqui para o cliente distinguir de "não existe" no daemon.
pub const GATE_UNKNOWN_ID: &str = "sessão fora do alcance do tailnet";

/// Por que um pedido não deu certo — e, no `spawn`, se o app pode subir o
/// processo no lugar do daemon.
#[derive(Debug)]
pub enum Failure {
    /// O daemon disse não (`Reply::Error`, ou o pedido nem saiu): nada foi
    /// criado.
    Refused(String),
    /// Sem resposta, ou falhou depois de criado: o daemon pode ter (ou ter
    /// tido) um processo com este id. Subir de novo no app rodaria duas vezes.
    Uncertain(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(why) | Failure::Uncertain(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Failure {}

/// Como o processo saiu, para o `try_wait`/`wait` do `Child`.
#[derive(Default)]
struct ExitSlot {
    code: Mutex<Option<Option<i32>>>,
    done: Condvar,
}

impl ExitSlot {
    fn set(&self, code: Option<i32>) {
        let mut slot = self.code.lock();
        if slot.is_none() {
            *slot = Some(code);
        }
        self.done.notify_all();
    }

    fn get(&self) -> Option<Option<i32>> {
        *self.code.lock()
    }

    fn wait(&self) -> Option<i32> {
        let mut slot = self.code.lock();
        loop {
            if let Some(code) = *slot {
                return code;
            }
            self.done.wait(&mut slot);
        }
    }
}

#[derive(Default)]
struct State {
    /// A conexão caiu: ninguém mais responde.
    closed: bool,
    /// Quantas vezes a conexão foi reaberta: um pedido só sai pela conexão
    /// em que registrou quem espera a resposta.
    generation: u64,
    /// Quem espera cada resposta e, no `spawn`, o id a matar se a resposta
    /// não vier (a conexão caiu com ele em voo).
    waiters: HashMap<u64, (Sender<Frame<Reply>>, Option<Uuid>)>,
    /// `spawn` que desistiu de esperar: se o `Spawned` vier depois, o PTY
    /// nasceu sem dono e é morto na hora.
    late_kill: HashMap<u64, Uuid>,
    /// Quem quer saber da queda da conexão de controle (o `RemoteLink`).
    on_close: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Este cliente não abre mais conexão nenhuma (reabertura, `attach`):
    /// o link dele foi largado ([`DaemonClient::close_control`]).
    retired: bool,
    /// O mesmo, decidido de fora para vários clientes de uma vez (o host
    /// esquecido: destino mudado ou daemon removido).
    retired_by: Option<Arc<AtomicBool>>,
}

impl State {
    fn retired(&self) -> bool {
        self.retired
            || self
                .retired_by
                .as_ref()
                .is_some_and(|r| r.load(Ordering::SeqCst))
    }
}

/// O erro de quem pede conexão nova a um cliente aposentado.
const RETIRED: &str = "este link com o daemon remoto foi encerrado";

/// O daemon que respondeu o `hello`, opaco: só se compara com outro do
/// mesmo host. No remoto o pid é de outra máquina e nunca sai daqui (nem no
/// `Debug`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DaemonId(u32);

impl DaemonId {
    /// O daemon de um `hello` feito fora do [`DaemonClient`] (a conversa
    /// curta do [`crate::remote::hello_list`]), para comparar com o de um
    /// cliente.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn of_hello(pid: u32) -> Self {
        Self(pid)
    }
}

impl std::fmt::Debug for DaemonId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DaemonId(..)")
    }
}

pub struct DaemonClient {
    connector: Connector,
    out: Arc<Mutex<UnixStream>>,
    /// O que segura a conexão de controle de agora (a ponte); trocado na
    /// reabertura.
    control_keep: Mutex<Option<Keep>>,
    state: Arc<Mutex<State>>,
    next_seq: AtomicU64,
    spawn_timeout: Duration,
    /// Pid do daemon, do `hello`. No remoto é de outra máquina: só serve
    /// para a reabertura saber se o daemon é o mesmo, e nunca sai daqui.
    daemon_pid: u32,
    /// Uma reabertura da conexão de controle de cada vez ([`DaemonClient::reopen`]).
    reopening: Mutex<()>,
    /// Este cliente, para matar os órfãos fora de quem pediu a reabertura.
    me: std::sync::Weak<DaemonClient>,
    /// Quem recebe o estado do agente (`Reply::Agent`) dos PTYs deste
    /// daemon remoto (SSH fase 2, bloco 7). Lido em cada `attach`.
    agent_sink: Mutex<Option<AgentSink>>,
    /// Quem responde à CLI remota (`Reply::RelayAsk`) dos PTYs deste daemon
    /// (fatia 5). Com ele, o `attach` vai com `relay: true`.
    relay_sink: Mutex<Option<RelaySink>>,
    /// Os `rid` em aberto e a conexão de dados por onde cada um volta.
    relay_pending: RelayPending,
}

/// Recebe o `Reply::Agent` de um PTY: o id dele, o evento e se é o estado
/// guardado entregue no `attach` (`replay`). Roda na thread de leitura do
/// PTY: quem recebe não pode demorar.
pub type AgentSink = Arc<dyn Fn(Uuid, super::protocol::AgentEvent, bool) + Send + Sync>;

/// Um pedido do `tyba` de dentro do PTY `id` (CLI remota). O `argv` é do
/// remoto (qualquer descendente do PTY): fora do `Debug`, nunca em log.
pub struct RelayAsk {
    /// O PTY, atestado pelo daemon (o dono do token), nunca o que o remoto
    /// escreve.
    pub id: Uuid,
    pub rid: String,
    pub argv: Vec<String>,
}

impl std::fmt::Debug for RelayAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayAsk")
            .field("id", &self.id)
            .field("args", &self.argv.len())
            .finish()
    }
}

/// Recebe cada [`RelayAsk`] na thread de dados do PTY: NÃO pode bloquear
/// (a saída da aba para atrás dele). A resposta sai por
/// [`DaemonClient::relay_reply`].
pub type RelaySink = Arc<dyn Fn(RelayAsk) + Send + Sync>;

/// Quantos `rid` em aberto o cliente guarda. O daemon já limita (4 em voo
/// por PTY, 32 no daemon); passou disso, o pedido é largado e vence no
/// prazo de lá.
const MAX_RELAY_PENDING: usize = 64;
/// Quanto um `rid` vale aqui: o prazo do daemon (30 s) e folga.
const RELAY_PENDING_TTL: Duration = Duration::from_secs(40);
/// O `seq` do `Detach` na conexão de dados (o `attach` é o 1). Os
/// `RelayReply` vão com `seq` daqui para cima: o `Ok` deles não é o fim.
const DETACH_SEQ: u64 = 2;
/// Escrever a resposta (até 4 MiB) pela conexão de dados.
const RELAY_WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Quanto a resposta espera a vez na conexão de dados (outro escritor nela,
/// travado num SSH lento). Passou disso, a resposta é largada: o daemon
/// encerra o pedido no prazo dele (30 s) e o worker não fica preso.
const RELAY_LOCK_WAIT: Duration = Duration::from_secs(5);

/// A conexão de dados de um PTY, vista de fora da thread dela.
type DataConn = Weak<Mutex<UnixStream>>;

/// rid → (conexão de dados do PTY que o recebeu, quando).
#[derive(Clone, Default)]
struct RelayPending(Arc<Mutex<HashMap<String, (DataConn, Instant)>>>);

impl RelayPending {
    /// Guarda o `rid`; `false` com a lista cheia mesmo depois de tirar os
    /// vencidos e os de conexão que já fechou.
    fn insert(&self, rid: String, data: DataConn, now: Instant) -> bool {
        let mut pending = self.0.lock();
        if pending.len() >= MAX_RELAY_PENDING {
            pending.retain(|_, (d, at)| {
                d.strong_count() > 0 && now.duration_since(*at) < RELAY_PENDING_TTL
            });
        }
        if pending.len() >= MAX_RELAY_PENDING || pending.contains_key(&rid) {
            return false;
        }
        pending.insert(rid, (data, now));
        true
    }

    fn take(&self, rid: &str) -> Option<Arc<Mutex<UnixStream>>> {
        let (data, at) = self.0.lock().remove(rid)?;
        (at.elapsed() < RELAY_PENDING_TTL)
            .then(|| data.upgrade())
            .flatten()
    }
}

/// Escreve a resposta na conexão de dados, esperando a vez no máximo
/// `wait` (nunca um `lock` sem prazo) e a escrita no máximo
/// [`RELAY_WRITE_TIMEOUT`]. O `rid` já saiu da lista: largada aqui, a
/// resposta não sai mais.
///
/// A conexão é a mesma das teclas do pane: o prazo vale só para esta
/// escrita (o anterior volta depois). Escrita que falha pode ter deixado
/// meio quadro no fio, e o próximo `Input` chegaria corrompido: a conexão
/// é fechada (o `attach` vê o fim e o pane reconecta) em vez de seguir
/// escrevendo nela.
fn write_relay_frame(
    data: &Mutex<UnixStream>,
    frame: &Frame<Request>,
    wait: Duration,
) -> Result<(), String> {
    write_relay_frame_with(data, frame, wait, RELAY_WRITE_TIMEOUT)
}

fn write_relay_frame_with(
    data: &Mutex<UnixStream>,
    frame: &Frame<Request>,
    wait: Duration,
    write_timeout: Duration,
) -> Result<(), String> {
    let mut data = data
        .try_lock_for(wait)
        .ok_or("a conexão de dados está ocupada; resposta largada")?;
    let before = data.write_timeout().map_err(|e| e.to_string())?;
    data.set_write_timeout(Some(write_timeout))
        .map_err(|e| e.to_string())?;
    let written = write_frame(&mut *data, frame);
    let restored = data.set_write_timeout(before);
    match (written, restored) {
        (Ok(()), Ok(())) => Ok(()),
        (written, restored) => {
            let _ = data.shutdown(std::net::Shutdown::Both);
            Err(match written {
                Err(e) => format!("a resposta não saiu inteira; conexão fechada: {e}"),
                Ok(()) => format!(
                    "o prazo da conexão não voltou; conexão fechada: {}",
                    restored.err().map(|e| e.to_string()).unwrap_or_default()
                ),
            })
        }
    }
}

/// O que o `attach` precisa para responder à CLI remota.
#[derive(Clone)]
struct RelayHook {
    sink: RelaySink,
    pending: RelayPending,
}

impl std::fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // O pid remoto nunca vai para log.
        let pid = (!self.is_remote()).then_some(self.daemon_pid);
        f.debug_struct("DaemonClient")
            .field("daemon_pid", &pid)
            .field("remote", &self.is_remote())
            .finish()
    }
}

fn seq_of(reply: &Reply) -> Option<u64> {
    match reply {
        Reply::Ok { seq }
        | Reply::Spawned { seq, .. }
        | Reply::Ptys { seq, .. }
        | Reply::Attached { seq, .. }
        | Reply::State { seq, .. }
        | Reply::Error { seq, .. }
        | Reply::SpawnAborted { seq, .. }
        | Reply::Registry { seq, .. }
        | Reply::RegistryChanged { seq, .. } => Some(*seq),
        Reply::HelloOk { .. }
        | Reply::Output { .. }
        | Reply::Exit { .. }
        | Reply::Agent { .. }
        | Reply::RegistryUpdated { .. }
        // CLI remota: vem na conexão de dados, nunca na de controle.
        | Reply::RelayAsk { .. }
        | Reply::Relayed { .. } => None,
    }
}

/// Entrega uma resposta da conexão de controle a quem pediu. Devolve o id de
/// um PTY que nasceu depois de o `spawn` desistir: quem chama o mata.
/// Separado da thread para o teste alimentar quadros sem socket.
fn dispatch(state: &Mutex<State>, frame: Frame<Reply>) -> Option<Uuid> {
    let mut state = state.lock();
    let seq = seq_of(&frame.header)?;
    if let Some((waiter, _)) = state.waiters.remove(&seq) {
        let _ = waiter.send(frame);
        return None;
    }
    let id = state.late_kill.remove(&seq)?;
    matches!(frame.header, Reply::Spawned { .. }).then_some(id)
}

/// A conexão de controle acabou: quem espera resposta recebe erro. O
/// `spawn` em voo pode ter nascido no daemon: vai para o `late_kill`, e a
/// próxima conexão o mata.
fn close(state: &Mutex<State>) {
    let notify = {
        let mut state = state.lock();
        state.closed = true;
        let spawns: Vec<(u64, Uuid)> = state
            .waiters
            .drain()
            .filter_map(|(seq, (_, spawn))| spawn.map(|id| (seq, id)))
            .collect();
        state.late_kill.extend(spawns);
        state.on_close.clone()
    };
    // Fora do lock: quem ouve pode olhar o cliente.
    if let Some(notify) = notify {
        notify();
    }
}

/// Começo do erro de um daemon vivo que fala outra versão do protocolo.
const OTHER_VERSION: &str = "o daemon que está servindo é de outra versão";

/// Por que a conexão com o daemon não abriu.
#[derive(Debug)]
pub enum OpenError {
    /// O outro lado fechou antes do `hello` (EOF, reset). No socket
    /// encaminhado é assim que aparece o servidor que recusa o `-O forward`
    /// (gate do #505), ou o daemon remoto que saiu por ociosidade: quem liga
    /// o remoto refaz o `ensure` ou troca para a ponte.
    Closed(String),
    Failed(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Closed(why) | OpenError::Failed(why) => f.write_str(why),
        }
    }
}

impl From<OpenError> for String {
    fn from(e: OpenError) -> String {
        e.to_string()
    }
}

/// Erro de E/S no `hello`: o lado de lá fechado é [`OpenError::Closed`].
/// No macOS, `setsockopt` num socket cujo outro lado já fechou dá `EINVAL`
/// (como no `remote::hello_list`).
fn io_failure(e: std::io::Error) -> OpenError {
    use std::io::ErrorKind::*;
    let closed = matches!(
        e.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
    ) || e.raw_os_error() == Some(libc::EINVAL);
    if closed {
        OpenError::Closed(e.to_string())
    } else {
        OpenError::Failed(e.to_string())
    }
}

/// Uma conexão com `hello` feito: escrita, leitura, pid do `hello` e o que a
/// segura.
type Opened = (UnixStream, BufReader<UnixStream>, u32, Option<Keep>);

/// Conecta pelo conector e faz o `hello`. Só fala com um daemon do MESMO
/// usuário (peer cred do kernel), como o daemon só aceita o mesmo usuário.
/// No socket encaminhado o peer é o `ssh` local; na ponte, este processo.
fn open(connector: &Connector, limit: Option<Duration>) -> Result<Opened, OpenError> {
    let (stream, keep) = connector
        .dial(limit)
        .map_err(|e| OpenError::Failed(connector.told(e)))?;
    let (out, input, pid) = handshake(connector, stream).map_err(|e| match e {
        OpenError::Closed(why) => OpenError::Closed(connector.told(why)),
        OpenError::Failed(why) => OpenError::Failed(connector.told(why)),
    })?;
    Ok((out, input, pid, keep))
}

/// O `hello` numa conexão já aberta (ver [`open`]).
fn handshake(
    connector: &Connector,
    stream: UnixStream,
) -> Result<(UnixStream, BufReader<UnixStream>, u32), OpenError> {
    let deadlines = connector.deadlines();
    let own_uid = unsafe { libc::getuid() };
    let cred = crate::hook_ipc::peercred::peer_cred(&stream);
    // No remoto, credencial ilegível = o lado de lá já fechou (o `ssh` larga
    // o socket encaminhado quando o servidor recusa o túnel, e no macOS o pid
    // do par passa a dar ENOTCONN): `Closed`, como um EOF no `hello`, para o
    // chamador trocar de caminho; o socket não é lido. O local segue tratando
    // isso como falha.
    if cred.is_none() && connector.is_remote() {
        return Err(OpenError::Closed(
            "o socket do daemon fechou antes da conferência".into(),
        ));
    }
    let trusted =
        cred.is_some_and(|cred| crate::hook_ipc::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err(OpenError::Failed(
            "o socket do daemon não é deste usuário".into(),
        ));
    }
    stream
        .set_write_timeout(Some(deadlines.write))
        .map_err(io_failure)?;
    let mut input = BufReader::new(stream.try_clone().map_err(io_failure)?);
    input
        .get_ref()
        .set_read_timeout(Some(deadlines.hello))
        .map_err(io_failure)?;
    let mut out = stream;
    write_frame(
        &mut out,
        &Frame::new(Request::Hello {
            v: PROTOCOL_VERSION,
        }),
    )
    .map_err(io_failure)?;
    let daemon_pid = match read_frame::<Reply>(&mut input).map_err(io_failure)? {
        Some(Frame {
            header: Reply::HelloOk { v, pid },
            ..
        }) if v == PROTOCOL_VERSION => pid,
        // O daemon só recusa o `hello` por versão.
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => return Err(OpenError::Failed(format!("{OTHER_VERSION}: {message}"))),
        Some(Frame {
            header: Reply::HelloOk { v, .. },
            ..
        }) => return Err(OpenError::Failed(format!("{OTHER_VERSION}: v{v}"))),
        None => return Err(OpenError::Closed("hello sem resposta válida: None".into())),
        Some(other) => {
            return Err(OpenError::Failed(
                connector.unexpected("hello sem resposta válida:", &Some(other)),
            ))
        }
    };
    input.get_ref().set_read_timeout(None).map_err(io_failure)?;
    Ok((out, input, daemon_pid))
}

/// A thread que lê a conexão de controle e entrega cada resposta a quem
/// pediu. Quando a conexão acaba, ninguém mais espera ([`close`]).
fn listen(
    mut input: BufReader<UnixStream>,
    state: Arc<Mutex<State>>,
    out: Arc<Mutex<UnixStream>>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("tyba-daemon-client".into())
        .spawn(move || {
            while let Ok(Some(frame)) = read_frame::<Reply>(&mut WokenRead(&mut input)) {
                if let Some(id) = dispatch(&state, frame) {
                    // Fora desta thread: ela nunca espera o socket de
                    // escrita. A resposta (seq 0) não tem quem espere.
                    let out = Arc::clone(&out);
                    std::thread::spawn(move || {
                        let kill = Frame::new(Request::Kill { seq: 0, id });
                        let _ = write_frame(&mut *out.lock(), &kill);
                    });
                }
            }
            close(&state);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// A conexão de dados de um PTY, já ligada.
/// O motivo que o portão do tailnet manda antes de fechar no "Derrubar" do
/// dono de lá (gate do T7b, C1), num `Reply::Error` de `seq` 0: a queda que
/// vem depois é fim, não rede, e a aba não religa sozinha.
pub const DROPPED_BY_OWNER: &str = "tailnet_dropped_by_owner";

/// O quadro é o aviso de "Derrubar" do dono de lá ([`DROPPED_BY_OWNER`]).
fn dropped_by_owner(reply: &Reply) -> bool {
    matches!(reply, Reply::Error { seq: 0, message } if message == DROPPED_BY_OWNER)
}

struct Attachment {
    output: Receiver<Vec<u8>>,
    exit: Arc<ExitSlot>,
    /// Por onde sai o `Detach` desta conexão (D4).
    data: Arc<Mutex<UnixStream>>,
    /// Bytes do anel que vieram na frente da fila (o primeiro pedaço).
    ring: usize,
    /// Quantos deles um app anterior já tinha recebido.
    seen: usize,
    /// Houve saída que nenhum app recebeu antes do anel (transbordou).
    lost: bool,
    /// A posição absoluta do primeiro byte do anel (`None`: daemon de antes).
    start: Option<u64>,
    /// O corte do ⌘Q: ver [`DaemonMaster::cut`].
    cut: Arc<AtomicBool>,
    /// A conexão remota caiu sem `Exit`: ver [`DaemonMaster::dropped`].
    dropped: Arc<AtomicBool>,
    /// O dono de lá derrubou: ver [`DaemonMaster::held`].
    held: Arc<AtomicBool>,
    wake: Weak<SyncSender<Vec<u8>>>,
    /// O que segura esta conexão (a ponte): com o master e com a thread.
    keep: Option<Keep>,
}

/// O nome de uma sessão lido do daemon de outra máquina (R2, gate do 4a):
/// aquele daemon não passou pelo filtro deste build, então o app confere de
/// novo (`clean_label`) e redige antes de o nome ir à tela.
pub(crate) fn foreign_label(label: Option<String>) -> Option<String> {
    super::protocol::clean_label(label)
        .map(|label| crate::session::redact::redact(&label).into_owned())
}

/// O que [`DaemonClient::observe`] entrega a quem olha.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Seen<'a> {
    /// O anel do PTY (a resposta do `Attach`). `exited`: o processo já
    /// tinha saído (o `Exit` vem logo depois).
    Ring { bytes: &'a [u8], exited: bool },
    /// Saída nova.
    Output(&'a [u8]),
    /// O processo saiu (`None`: sem código).
    Exit(Option<i32>),
    /// Nada chegou em [`OBSERVE_TICK`]: quem olha confere os prazos dele.
    Tick,
}

/// Leitura que espera no `poll` antes de cada `recv`.
///
/// No macOS, o `shutdown` do outro lado de um socket Unix que chega bem
/// quando esta thread está ENTRANDO no `recv` bloqueante perde o aviso: o
/// fim do fluxo fica marcado no socket, mas o `recv` não acorda nunca
/// (medido no 27.3: 60 em 20 mil; com `poll` antes, 0 em 40 mil). É o caso
/// da ponte do tailnet, que avisa a queda por `shutdown` na ponta dela
/// (`tailnet/connect.rs`): a leitura do `observe` dormia para sempre e o
/// laço dele ficava só nos `Tick`. O `poll` confere o estado ao entrar, então
/// vê o fim já marcado.
///
/// Vale para toda thread de leitura deste arquivo (controle, saída do pane,
/// `observe`, avisos do registro). O `poll` espera sem prazo: só serve a
/// leitura que já tirou o `set_read_timeout` do socket, como todas essas
/// fazem antes de abrir a thread.
struct WokenRead<'a>(&'a mut BufReader<UnixStream>);

impl Read for WokenRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::unix::io::AsRawFd;
        if self.0.buffer().is_empty() {
            let mut fd = libc::pollfd {
                fd: self.0.get_ref().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Um sinal no meio (EINTR) repete: seguir dali para o `read`
            // reabriria a janela. Qualquer outro erro, o `read` decide.
            loop {
                // SAFETY: um `pollfd` válido, do socket vivo durante a
                // chamada.
                let ready = unsafe { libc::poll(&mut fd, 1, -1) };
                if ready >= 0
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        }
        self.0.read(buf)
    }
}

/// De quanto em quanto tempo o [`DaemonClient::observe`] parado avisa.
const OBSERVE_TICK: Duration = Duration::from_millis(250);
/// Quanto o [`DaemonClient::observe`] espera o `Ok` do `Detach`.
const OBSERVE_DETACH: Duration = Duration::from_secs(2);

/// A conexão de dados de um PTY: `attach` (o anel volta na resposta e entra
/// na frente da fila) e, depois, a saída dele até o `Exit`. Cada pedaço
/// espera vaga na fila do leitor; o `Exit` (ou a queda da conexão) solta a
/// fila, que é o EOF. O `Ok` do `Detach` também solta a fila, mas sem dar o
/// processo por encerrado: ele segue vivo no daemon.
fn attach(
    connector: &Connector,
    id: Uuid,
    agent_sink: Option<AgentSink>,
    relay: Option<RelayHook>,
) -> Result<Attachment, String> {
    let (mut out, mut input, _, keep) = open(connector, None)?;
    // A decodificação lê bytes do host: o erro dela também é redigido.
    let failed = |e: std::io::Error| connector.told(e.to_string());
    write_frame(
        &mut out,
        &Frame::new(Request::Attach {
            seq: 1,
            id,
            relay: relay.is_some(),
        }),
    )
    .map_err(failed)?;
    input
        .get_ref()
        .set_read_timeout(Some(connector.deadlines().reply))
        .map_err(failed)?;
    let (ring, exited, seen, lost, start) = match read_frame::<Reply>(&mut input).map_err(failed)? {
        Some(Frame {
            header:
                Reply::Attached {
                    exited,
                    seen,
                    lost,
                    start,
                    ..
                },
            body,
        }) => (body, exited, seen, lost, start),
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => return Err(connector.told(message)),
        other => return Err(connector.unexpected("attach sem resposta válida:", &other)),
    };
    input.get_ref().set_read_timeout(None).map_err(failed)?;

    let (data, output) = std::sync::mpsc::sync_channel(OUTPUT_CHUNKS);
    // A única ponta forte é da thread abaixo: a fila fecha (EOF) com ela.
    let data = Arc::new(data);
    let cut = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicBool::new(false));
    let remote = connector.is_remote();
    let exit = Arc::new(ExitSlot::default());
    let ring_len = ring.len();
    let seen = usize::try_from(seen).unwrap_or(usize::MAX).min(ring_len);
    let out = Arc::new(Mutex::new(out));
    if !ring.is_empty() {
        // A fila está vazia: não espera.
        let _ = data.send(ring);
    }
    let attachment = Attachment {
        output,
        exit: Arc::clone(&exit),
        data: Arc::clone(&out),
        ring: ring_len,
        seen,
        lost: lost > 0,
        start,
        cut: Arc::clone(&cut),
        dropped: Arc::clone(&dropped),
        held: Arc::clone(&held),
        wake: Arc::downgrade(&data),
        keep: keep.clone(),
    };
    // Já tinha saído: o daemon não liga ninguém, e não vem `Exit`.
    if let Some(code) = exited {
        exit.set(code);
        return Ok(attachment);
    }
    std::thread::Builder::new()
        .name(format!("tyba-daemon-pty-{id}"))
        .spawn(move || {
            let data_out = Arc::downgrade(&out);
            let _out = out;
            let _keep = keep;
            while let Ok(Some(frame)) = read_frame::<Reply>(&mut WokenRead(&mut input)) {
                // Só o daemon remoto (o portão do tailnet) derruba assim.
                if remote && dropped_by_owner(&frame.header) {
                    held.store(true, Ordering::SeqCst);
                    continue;
                }
                match frame.header {
                    // Depois do corte, o que chega não é do app: volta como
                    // não visto no próximo `attach`. A leitura segue para o
                    // daemon não esperar até o `Detach`.
                    Reply::Output { .. } if cut.load(Ordering::SeqCst) => {}
                    Reply::Output { .. } => {
                        if data.send(frame.body).is_err() {
                            break;
                        }
                    }
                    Reply::Exit { code, .. } => {
                        exit.set(code);
                        break;
                    }
                    // O `Detach` foi atendido: nada mais vem, e o processo
                    // continua vivo — a fila fecha sem `Exit`. O `Ok` de um
                    // `RelayReply` (outro `seq`) não é o fim.
                    Reply::Ok { seq } if seq == DETACH_SEQ => return,
                    // CLI remota (fatia 5): o `tyba` deste PTY pediu. Só o
                    // deste PTY, só a quem se ligou com relay; a resposta
                    // sai por outra thread (`relay_reply`), nunca daqui.
                    Reply::RelayAsk {
                        id: from,
                        rid,
                        argv,
                    } => {
                        // O daemon de lá já confere os tetos do `argv`; um
                        // daemon remoto adulterado não passa deles aqui.
                        let fits = super::protocol::check_relay_argv(&argv).is_ok();
                        if let (true, true, Some(relay)) = (from == id, fits, relay.as_ref()) {
                            if relay
                                .pending
                                .insert(rid.clone(), data_out.clone(), Instant::now())
                            {
                                (relay.sink)(RelayAsk { id, rid, argv });
                            }
                        }
                    }
                    // O estado do agente remoto (v8, SSH fase 2 bloco 7):
                    // só o deste PTY, a quem o ouve. Nunca entra na saída.
                    Reply::Agent {
                        id: from,
                        event,
                        replay,
                    } => {
                        if let (true, Some(sink)) = (from == id, agent_sink.as_ref()) {
                            sink(id, event, replay);
                        }
                    }
                    _ => {}
                }
            }
            // Conexão caiu sem `Exit`. Local: o daemon morreu, e o terminal
            // foi junto (D6). Remoto: o caso comum é o ssh (master, Wi-Fi,
            // notebook dormindo), e o processo segue vivo lá (R2 bloco 5):
            // a fila fecha sem dar o processo por encerrado.
            if exit.get().is_some() {
                // Veio o `Exit` (o `break` acima): saída de verdade.
            } else if remote {
                dropped.store(true, Ordering::SeqCst);
            } else {
                exit.set(None);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(attachment)
}

/// A inscrição nos avisos do registro ([`DaemonClient::registry_watch`]).
/// Solta, a conexão fecha e a thread que a lê acaba.
pub(crate) struct RegistryWatch {
    stream: UnixStream,
    updates: Receiver<RegistryVersion>,
}

impl RegistryWatch {
    /// A versão mais nova avisada: espera a primeira e esvazia a fila — os
    /// avisos acumulados viram uma releitura só (gate da S2b-2a). `None`
    /// quando a conexão acabou.
    pub(crate) fn next(&self) -> Option<RegistryVersion> {
        let mut newest = self.updates.recv().ok()?;
        while let Ok(version) = self.updates.try_recv() {
            newest = version;
        }
        Some(newest)
    }

    /// A ponta da conexão, para o teste derrubá-la.
    #[cfg(test)]
    pub(crate) fn stream(&self) -> UnixStream {
        self.stream.try_clone().unwrap()
    }
}

impl Drop for RegistryWatch {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Um PTY religado depois do ⌘Q (D4): o par, e quanto do começo da saída é
/// o anel (`ring`) e quanto dele um app anterior já tinha visto (`seen`).
pub struct Reattached {
    pub pair: PtyPair,
    pub ring: usize,
    pub seen: usize,
    /// Saída que nenhum app recebeu saiu do anel antes desta volta.
    pub lost: bool,
}

impl DaemonClient {
    /// O daemon local, no caminho `socket`.
    pub fn connect(socket: &Path) -> Result<Arc<DaemonClient>, String> {
        Self::connect_with(socket, SPAWN_TIMEOUT)
    }

    /// `connect` com o teto do `spawn` na mão (o teste do `spawn` atrasado).
    pub(crate) fn connect_with(
        socket: &Path,
        spawn_timeout: Duration,
    ) -> Result<Arc<DaemonClient>, String> {
        Self::connect_via(Connector::Local(socket.to_path_buf()), spawn_timeout)
            .map_err(String::from)
    }

    /// O daemon atrás de `connector`. Nada sobe aqui: no local quem sobe é o
    /// [`connect_or_start`]; no remoto, o `_remote ensure`, antes. O
    /// [`OpenError::Closed`] deixa quem liga o remoto refazer o `ensure` ou
    /// trocar o encaminhamento pela ponte.
    pub fn connect_via(
        connector: Connector,
        spawn_timeout: Duration,
    ) -> Result<Arc<DaemonClient>, OpenError> {
        let (out, input, daemon_pid, keep) = open(&connector, None)?;
        let out = Arc::new(Mutex::new(out));
        let state: Arc<Mutex<State>> = Arc::default();
        listen(input, Arc::clone(&state), Arc::clone(&out)).map_err(OpenError::Failed)?;
        Ok(Arc::new_cyclic(|me| DaemonClient {
            connector,
            out,
            control_keep: Mutex::new(keep),
            state,
            next_seq: AtomicU64::new(1),
            spawn_timeout,
            daemon_pid,
            reopening: Mutex::new(()),
            me: me.clone(),
            agent_sink: Mutex::new(None),
            relay_sink: Mutex::new(None),
            relay_pending: RelayPending::default(),
        }))
    }

    /// Liga quem recebe o estado do agente dos PTYs deste daemon. Só no
    /// remoto (o daemon local não manda `Agent`); vale para os `attach`
    /// daqui em diante.
    pub fn set_agent_sink(&self, sink: AgentSink) {
        if self.is_remote() {
            *self.agent_sink.lock() = Some(sink);
        }
    }

    /// Liga quem responde à CLI remota dos PTYs deste daemon (fatia 5): os
    /// `attach` daqui em diante vão com `relay: true`. Só no remoto (SSH e
    /// tailnet): o daemon local não tem CLI remota.
    pub fn set_relay_sink(&self, sink: RelaySink) {
        if self.is_remote() {
            *self.relay_sink.lock() = Some(sink);
        }
    }

    /// O que o `attach` leva para responder à CLI remota, se houver quem
    /// responda.
    fn relay_hook(&self) -> Option<RelayHook> {
        let sink = self.relay_sink.lock().clone()?;
        Some(RelayHook {
            sink,
            pending: self.relay_pending.clone(),
        })
    }

    /// A resposta a um [`RelayAsk`], pela conexão de dados que o recebeu
    /// (o daemon só aceita o `rid` nela, uma vez). O stdout vai no corpo.
    /// Os tetos são os do protocolo: quem chama corta antes.
    pub fn relay_reply(
        &self,
        rid: &str,
        code: i32,
        stdout: Vec<u8>,
        stderr: String,
    ) -> Result<(), String> {
        super::protocol::check_relay_output(&stdout, &stderr)?;
        let data = self
            .relay_pending
            .take(rid)
            .ok_or("o pedido não está mais em aberto")?;
        static SEQ: AtomicU64 = AtomicU64::new(DETACH_SEQ + 1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed).max(DETACH_SEQ + 1);
        let frame = Frame::with_body(
            Request::RelayReply {
                seq,
                rid: rid.to_string(),
                code,
                stderr,
            },
            stdout,
        );
        write_relay_frame(&data, &frame, RELAY_LOCK_WAIT)
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }

    /// Chama `notify` a cada queda da conexão de controle (EOF ou erro), e
    /// na hora se ela já caiu (R2, bloco 2: o `RemoteLink` detecta a queda
    /// do ssh assim). Pode chamar mais de uma vez pela mesma queda: quem
    /// ouve tem de aguentar.
    pub fn on_close(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        let closed = {
            let mut state = self.state.lock();
            state.on_close = Some(Arc::clone(&notify));
            state.closed
        };
        if closed {
            notify();
        }
    }

    /// Nenhuma conexão nova sai deste cliente enquanto `flag` valer
    /// (reabertura, `attach`); as abertas seguem.
    pub fn refuse_new_connections(&self, flag: Arc<AtomicBool>) {
        self.state.lock().retired_by = Some(flag);
    }

    /// Fecha a conexão de controle e não abre mais nenhuma: o último link do
    /// host foi largado. No forward o `-O cancel` não fecha canal aberto, e
    /// sem isto a conexão seguraria o daemon de lá (que sai por ociosidade).
    ///
    /// Antes de fechar, manda matar os `spawn` que desistiram de esperar
    /// ([`State::late_kill`]): fechada a conexão, o `Spawned` atrasado não
    /// teria mais quem o lesse e o processo ficaria lá sem dono (gate do
    /// 3b-3). O daemon atende cada conexão em ordem, então o `Kill` só é lido
    /// depois do `spawn` em curso. Cada `Kill` espera a resposta: escrito e
    /// não lido, ele morreria com a ponte (o `ssh` dela é morto logo depois
    /// que o cliente cai; gate do 5a). A primeira sem resposta encerra a
    /// tentativa (as outras também esperariam o prazo inteiro). Devolve os
    /// que não foram atendidos: quem abrir o próximo cliente do mesmo daemon
    /// os mata.
    pub fn close_control(&self) -> Vec<Uuid> {
        let pending = {
            let mut state = self.state.lock();
            state.retired = true;
            std::mem::take(&mut state.late_kill)
        };
        let mut unsent = Vec::new();
        for id in pending.into_values() {
            let answered = unsent.is_empty()
                && match self.send(
                    |seq| Request::Kill { seq, id },
                    Vec::new(),
                    self.connector.deadlines().reply,
                    None,
                ) {
                    Ok(_) => true,
                    // O portão do tailnet recusou sem perguntar ao daemon (o
                    // id não chegou a ele): não é "não havia".
                    Err(Failure::Refused(why)) => !self.gate_refused(&why),
                    Err(Failure::Uncertain(_)) => false,
                }
                && !self.is_closed();
            if !answered {
                unsent.push(id);
            }
        }
        let _ = self.out.lock().shutdown(std::net::Shutdown::Both);
        unsent
    }

    /// Mata `ids` neste daemon, sem esperar nem reabrir: os `spawn` sem
    /// dono que um cliente anterior do mesmo daemon não conseguiu matar
    /// ([`DaemonClient::close_control`]). O que falhar se perde.
    pub(crate) fn kill_left_behind(&self, ids: Vec<Uuid>) {
        for id in ids {
            let _ = self.send(
                |seq| Request::Kill { seq, id },
                Vec::new(),
                self.connector.deadlines().reply,
                None,
            );
        }
    }

    /// Quem respondeu o `hello`, só para saber se é o mesmo daemon de antes
    /// (R2: o `hello` anterior do MESMO host). Não abre o pid.
    pub fn daemon_id(&self) -> DaemonId {
        DaemonId(self.daemon_pid)
    }

    /// O daemon mora em outra máquina: os pids dele não valem aqui. O par
    /// devolve `process_id() = None` e `process_group_leader() = None`, e
    /// nada local (prober, cwd, pausa, kill) recebe pid dele.
    pub fn is_remote(&self) -> bool {
        self.connector.is_remote()
    }

    /// O conector é o do tailnet ([`Connector::Tailnet`]).
    pub fn is_tailnet(&self) -> bool {
        self.connector.is_tailnet()
    }

    /// A recusa veio do filtro do portão do tailnet ([`GATE_UNKNOWN_ID`]),
    /// não do daemon: o pedido não chegou a ele, e nada se sabe do id lá.
    fn gate_refused(&self, why: &str) -> bool {
        self.connector.is_tailnet() && why == GATE_UNKNOWN_ID
    }

    /// O pid que o daemon disse, só se ele é desta máquina.
    fn local_pid(&self, pid: Option<u32>) -> Option<u32> {
        if self.is_remote() {
            None
        } else {
            pid
        }
    }

    /// A conexão de controle caiu com o daemon vivo (D6): sem ela nenhuma
    /// aba escreveria nem morreria, e cada PTY ficaria órfão lá. Abre outra
    /// pelo mesmo conector no MESMO daemon (o pid do `hello` confere com o
    /// `hello` anterior deste cliente — no remoto, o do mesmo host, e só
    /// para isso), com teto, e manda matar
    /// numa thread à parte os `spawn` que ficaram sem resposta na velha —
    /// nada de rede com a trava da reabertura presa, nem esperando kill na
    /// thread de quem pediu (que pode segurar o lock do pool).
    fn reopen(&self) -> Result<(), String> {
        {
            let _one = self.reopening.lock();
            {
                let state = self.state.lock();
                if !state.closed {
                    return Ok(());
                }
                if state.retired() {
                    return Err(RETIRED.into());
                }
            }
            // O `hello` tem o teto dele (`HELLO_TIMEOUT`).
            let (out, input, pid, keep) =
                open(&self.connector, Some(self.connector.deadlines().reopen))?;
            if pid != self.daemon_pid {
                return Err("outro daemon serve no socket agora".into());
            }
            *self.out.lock() = out;
            *self.control_keep.lock() = keep;
            {
                let mut state = self.state.lock();
                state.closed = false;
                state.generation += 1;
            }
            if let Err(e) = listen(input, Arc::clone(&self.state), Arc::clone(&self.out)) {
                close(&self.state);
                return Err(e);
            }
        }
        if let Some(me) = self.me.upgrade() {
            let _ = std::thread::Builder::new()
                .name("tyba-daemon-orphans".into())
                .spawn(move || me.kill_orphans());
        }
        Ok(())
    }

    /// Mata os `spawn` sem resposta ([`State::late_kill`]) sem reabrir a
    /// conexão. Cada um só sai da lista depois de o daemon dizer que matou;
    /// o que falhou fica para a próxima reabertura.
    fn kill_orphans(&self) {
        let orphans: Vec<(u64, Uuid)> = self
            .state
            .lock()
            .late_kill
            .iter()
            .map(|(seq, id)| (*seq, *id))
            .collect();
        for (seq, id) in orphans {
            let killed = self.send(
                |s| Request::Kill { seq: s, id },
                Vec::new(),
                self.connector.deadlines().reply,
                None,
            );
            if killed.is_ok() {
                self.state.lock().late_kill.remove(&seq);
            }
        }
    }

    /// Como se a resposta do `spawn` de `id` nunca tivesse chegado (o teste
    /// do `late_kill` de outro módulo).
    #[cfg(test)]
    pub(crate) fn lose_spawn_answer(&self, id: Uuid) {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        self.state.lock().late_kill.insert(seq, id);
    }

    /// Derruba a conexão de controle sem mexer no daemon (o teste da queda).
    #[cfg(test)]
    pub(crate) fn break_control(&self) {
        let _ = self.out.lock().shutdown(std::net::Shutdown::Both);
    }

    /// Manda um pedido e espera a resposta dele. `Reply::Error` vira
    /// `Refused`. Com `late_kill`, um `Spawned` que chegue depois do teto
    /// mata o PTY.
    fn request(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
        late_kill: Option<Uuid>,
    ) -> Result<Reply, Failure> {
        if self.is_closed() {
            self.reopen()
                .map_err(|e| Failure::Refused(format!("a conexão com o daemon caiu ({e})")))?;
        }
        self.send(build, body, timeout, late_kill)
    }

    /// [`DaemonClient::request`] que devolve o quadro inteiro (o `Registry`
    /// traz o layout no corpo).
    fn request_frame(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<Frame<Reply>, Failure> {
        if self.is_closed() {
            self.reopen()
                .map_err(|e| Failure::Refused(format!("a conexão com o daemon caiu ({e})")))?;
        }
        self.send_frame(build, body, timeout, None)
    }

    /// [`DaemonClient::request`] sem reabrir a conexão caída.
    fn send(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
        late_kill: Option<Uuid>,
    ) -> Result<Reply, Failure> {
        self.send_frame(build, body, timeout, late_kill)
            .map(|frame| frame.header)
    }

    fn send_frame(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
        late_kill: Option<Uuid>,
    ) -> Result<Frame<Reply>, Failure> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        let generation = {
            let mut state = self.state.lock();
            if state.closed {
                return Err(Failure::Refused("a conexão com o daemon caiu".into()));
            }
            state.waiters.insert(seq, (tx, late_kill));
            state.generation
        };
        let sent = {
            let mut out = self.out.lock();
            // Só pela conexão em que quem espera foi registrado: se ela caiu
            // (ou outra entrou no lugar) entre o registro e aqui, nada sai.
            {
                let mut state = self.state.lock();
                if state.closed || state.generation != generation {
                    state.waiters.remove(&seq);
                    state.late_kill.remove(&seq);
                    return Err(Failure::Refused("a conexão com o daemon caiu".into()));
                }
            }
            write_frame(&mut *out, &Frame::with_body(build(seq), body))
        };
        if let Err(e) = sent {
            // Meio quadro pode ter saído: não dá para dizer que nada nasceu.
            let mut state = self.state.lock();
            state.waiters.remove(&seq);
            if let Some(id) = late_kill {
                state.late_kill.insert(seq, id);
            }
            return Err(Failure::Uncertain(e.to_string()));
        }
        let answer = match rx.recv_timeout(timeout) {
            Ok(frame) => Ok(frame),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("a conexão com o daemon caiu".to_string())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let mut state = self.state.lock();
                if state.waiters.remove(&seq).is_some() {
                    if let Some(id) = late_kill {
                        state.late_kill.insert(seq, id);
                    }
                    Err("o daemon não respondeu".to_string())
                } else {
                    // A resposta chegou entre o teto e o lock.
                    rx.try_recv()
                        .map_err(|_| "o daemon não respondeu".to_string())
                }
            }
        };
        match answer {
            Ok(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => Err(Failure::Refused(self.connector.told(message))),
            Ok(Frame {
                header: Reply::SpawnAborted { message, .. },
                ..
            }) => Err(Failure::Uncertain(self.connector.told(message))),
            Ok(frame) => Ok(frame),
            Err(why) => Err(Failure::Uncertain(why)),
        }
    }

    /// Sobe `cmd` num PTY do daemon e já liga a saída dele. O id é o da
    /// sessão. O env vai INTEIRO (o do daemon nunca vaza para o processo), e
    /// o `cmd` chega aqui já montado — com a `Sandbox` aplicada pelo app. O
    /// token do pane, se houver, vai também como metadado (D5). `sweep` diz
    /// se o daemon varre a sessão POSIX inteira (sessão do Orbit).
    ///
    /// Só no daemon local: o `cmd` leva o env e a pasta desta máquina
    /// (tokens, chaves, o env do shell do dono). O remoto sobe por
    /// [`Self::spawn_remote`], e aqui é recusado.
    pub fn spawn(
        self: &Arc<Self>,
        id: Uuid,
        cmd: &CommandBuilder,
        size: PtySize,
        sweep: Sweep,
        label: Option<String>,
    ) -> Result<PtyPair, Failure> {
        if self.is_remote() {
            return Err(Failure::Refused(
                "o daemon remoto não recebe o comando montado para esta máquina".into(),
            ));
        }
        let argv = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Failure::Refused("argumento que não é UTF-8".into()))?;
        if argv.is_empty() {
            return Err(Failure::Refused("spawn sem comando".into()));
        }
        // O protocolo leva o env em texto: o par que não é UTF-8 ficaria
        // para trás em silêncio. Recusado, o PTY nasce no app com o env todo.
        if carries_non_utf8(cmd, std::env::vars_os()) {
            return Err(Failure::Refused(
                "variável de ambiente que não é UTF-8".into(),
            ));
        }
        let env = cmd
            .iter_full_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let cwd = match cmd.get_cwd() {
            Some(dir) => Some(
                dir.to_str()
                    .ok_or_else(|| Failure::Refused("pasta que não é UTF-8".into()))?
                    .to_string(),
            ),
            None => None,
        };
        let meta = cmd
            .get_env(PANE_TOKEN_ENV)
            .and_then(|t| t.to_str())
            .map(|t| Opaque(t.to_string()));
        self.spawn_request(id, argv, env, cwd, meta, size, sweep, label, false)
    }

    /// Sobe um processo no daemon REMOTO. Só vai o que está em `remote`:
    /// nada do env, da pasta nem do token deste app (`meta` é sempre
    /// `None`). Quem monta o env do servidor é o bloco 3 (decisão 9).
    pub fn spawn_remote(
        self: &Arc<Self>,
        id: Uuid,
        remote: RemoteSpawn,
        size: PtySize,
        sweep: Sweep,
    ) -> Result<PtyPair, Failure> {
        if !self.is_remote() {
            return Err(Failure::Refused(
                "spawn_remote é só para o daemon remoto".into(),
            ));
        }
        if self.connector.is_tailnet() {
            return Err(Failure::Refused(
                "pelo tailnet o spawn é montado do outro lado (spawn_tailnet)".into(),
            ));
        }
        if remote.argv.is_empty() {
            return Err(Failure::Refused("spawn sem comando".into()));
        }
        let RemoteSpawn {
            argv,
            env,
            cwd,
            label,
            relay,
        } = remote;
        self.spawn_request(id, argv, env, cwd, None, size, sweep, label, relay)
    }

    /// Sessão nova no aparelho do outro lado do tailnet (T6): só o id, o
    /// tamanho e o nome. O `argv`, o `env` e a pasta saem do portão de lá
    /// (shell de login com o guarda-corpo, `tailnet::gate`); o que este lado
    /// mandasse seria recusado. Só no conector `Tailnet`.
    pub fn spawn_tailnet(
        self: &Arc<Self>,
        id: Uuid,
        size: PtySize,
        label: Option<String>,
    ) -> Result<PtyPair, Failure> {
        if !self.connector.is_tailnet() {
            return Err(Failure::Refused(
                "spawn_tailnet é só para o daemon do tailnet".into(),
            ));
        }
        self.spawn_request(
            id,
            Vec::new(),
            Vec::new(),
            None,
            None,
            size,
            Sweep::Never,
            label,
            false,
        )
    }

    /// O `Spawn` e o `attach` que liga a saída.
    #[allow(clippy::too_many_arguments)]
    fn spawn_request(
        self: &Arc<Self>,
        id: Uuid,
        argv: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<String>,
        meta: Option<Opaque>,
        size: PtySize,
        sweep: Sweep,
        label: Option<String>,
        relay: bool,
    ) -> Result<PtyPair, Failure> {
        // Cada PTY abre uma conexão de dados: cliente aposentado não sobe nada.
        if self.state.lock().retired() {
            return Err(Failure::Refused(RETIRED.into()));
        }
        let pid = match self.request(
            |seq| Request::Spawn {
                seq,
                id,
                argv,
                env,
                cwd,
                cols: size.cols,
                rows: size.rows,
                meta,
                sweep,
                label: crate::daemon::protocol::clean_label(label),
                relay,
            },
            Vec::new(),
            self.spawn_timeout,
            Some(id),
        )? {
            Reply::Spawned { pid, .. } => pid,
            other => {
                let _ = self.kill(id);
                return Err(Failure::Uncertain(
                    self.connector
                        .unexpected("spawn: resposta inesperada", &other),
                ));
            }
        };

        // Nasceu: daqui em diante, falhar é matar — e nunca subir de novo.
        let sink = self.agent_sink.lock().clone();
        let attachment = attach(&self.connector, id, sink, self.relay_hook()).map_err(|e| {
            let _ = self.kill(id);
            Failure::Uncertain(format!("attach: {e}"))
        })?;
        Ok(self.pair(id, pid, size, attachment))
    }

    fn pair(self: &Arc<Self>, id: Uuid, pid: Option<u32>, size: PtySize, a: Attachment) -> PtyPair {
        let pid = self.local_pid(pid);
        let master = DaemonMaster {
            client: Arc::clone(self),
            id,
            size: Mutex::new(size),
            output: Mutex::new(Some(a.output)),
            writer_taken: AtomicBool::new(false),
            data: a.data,
            start: a.start,
            lost: a.lost,
            cut: a.cut,
            dropped: a.dropped,
            held: a.held,
            wake: a.wake,
            _keep: a.keep,
        };
        let child = DaemonChild {
            client: Arc::clone(self),
            id,
            pid,
            exit: a.exit,
        };
        (Box::new(master), Box::new(child))
    }

    /// Os PTYs que o daemon segura agora. No remoto, sem `pid` e sem `meta`
    /// (são do host), como no par.
    pub fn list(&self) -> Result<Vec<PtyInfo>, String> {
        match self.request(
            |seq| Request::List { seq },
            Vec::new(),
            self.connector.deadlines().reply,
            None,
        ) {
            Ok(Reply::Ptys { mut ptys, .. }) => {
                if self.is_remote() {
                    for pty in &mut ptys {
                        pty.pid = None;
                        pty.meta = None;
                        pty.label = foreign_label(pty.label.take());
                    }
                }
                Ok(ptys)
            }
            Ok(other) => Err(self
                .connector
                .unexpected("list: resposta inesperada", &other)),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Religa um PTY que seguiu vivo no daemon com o app fechado (D4): mesmo
    /// id, sem spawn. A saída começa pelo anel.
    pub fn reattach(self: &Arc<Self>, info: &PtyInfo) -> Result<Reattached, String> {
        if self.state.lock().retired() {
            return Err(RETIRED.into());
        }
        let sink = self.agent_sink.lock().clone();
        let attachment = attach(&self.connector, info.id, sink, self.relay_hook())?;
        let (ring, seen, lost) = (attachment.ring, attachment.seen, attachment.lost);
        let size = PtySize {
            rows: info.rows,
            cols: info.cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        Ok(Reattached {
            pair: self.pair(info.id, info.pid, size, attachment),
            ring,
            seen,
            lost,
        })
    }

    /// Olha a saída de `id` só para ler (S6b: `tyba capture|wait -S`):
    /// `Observe` (o `Attach` só de leitura, T8: nem a queda conta como visto)
    /// numa conexão própria, o anel e depois a saída nova, até
    /// `see` devolver `false`, o processo sair ou a conexão cair. No fim,
    /// `Detach` com `processed: 0`: nada conta como visto no daemon (a conta
    /// do app que serve fica como estava). Nunca escreve, redimensiona nem
    /// repassa estado de agente. O que chega é cru: quem olha redige.
    pub(crate) fn observe(
        &self,
        id: Uuid,
        see: &mut dyn FnMut(Seen<'_>) -> bool,
    ) -> Result<(), String> {
        let connector = &self.connector;
        let (mut out, mut input, _, keep) = open(connector, None)?;
        let failed = |e: std::io::Error| connector.told(e.to_string());
        write_frame(&mut out, &Frame::new(Request::Observe { seq: 1, id })).map_err(failed)?;
        input
            .get_ref()
            .set_read_timeout(Some(connector.deadlines().reply))
            .map_err(failed)?;
        let (ring, exited) = match read_frame::<Reply>(&mut input).map_err(failed)? {
            Some(Frame {
                header: Reply::Attached { exited, .. },
                body,
            }) => (body, exited),
            Some(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => return Err(connector.told(message)),
            other => return Err(connector.unexpected("attach sem resposta válida:", &other)),
        };
        // Já tinha saído: o daemon não liga ninguém (nada a desligar).
        if let Some(code) = exited {
            if see(Seen::Ring {
                bytes: &ring,
                exited: true,
            }) {
                see(Seen::Exit(code));
            }
            return Ok(());
        }
        input.get_ref().set_read_timeout(None).map_err(failed)?;
        // Fila com teto, como a das abas: quem olha devagar segura a leitura
        // (e o daemon de lá), nunca a memória daqui.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Frame<Reply>>(OUTPUT_CHUNKS);
        let reader = std::thread::Builder::new()
            .name(format!("tyba-daemon-observe-{id}"))
            .spawn(move || {
                let _keep = keep;
                while let Ok(Some(frame)) = read_frame::<Reply>(&mut WokenRead(&mut input)) {
                    if tx.send(frame).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let mut result = Ok(());
        if see(Seen::Ring {
            bytes: &ring,
            exited: false,
        }) {
            loop {
                match rx.recv_timeout(OBSERVE_TICK) {
                    Ok(Frame {
                        header: Reply::Output { .. },
                        body,
                    }) => {
                        if !see(Seen::Output(&body)) {
                            break;
                        }
                    }
                    Ok(Frame {
                        header: Reply::Exit { code, .. },
                        ..
                    }) => {
                        see(Seen::Exit(code));
                        // Saiu: o daemon já desligou todo mundo. A fila sai
                        // antes do `join`: a leitura parada nela acaba.
                        let _ = out.shutdown(std::net::Shutdown::Both);
                        drop(rx);
                        let _ = reader.join();
                        return Ok(());
                    }
                    // `Agent` e o que mais vier: não é saída.
                    Ok(_) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !see(Seen::Tick) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        result = Err("the connection dropped".to_string());
                        break;
                    }
                }
            }
        }
        if result.is_ok() {
            let detach = Frame::new(Request::Detach {
                seq: 2,
                id,
                processed: Some(0),
            });
            if write_frame(&mut out, &detach).is_ok() {
                // O `Ok` do `Detach` vem depois de toda saída já na fila;
                // espera por ele um pouco, para o `Detach` chegar antes de a
                // conexão fechar (a queda contaria o que foi como visto).
                let until = Instant::now() + connector.deadlines().reply.min(OBSERVE_DETACH);
                while let Some(left) = until.checked_duration_since(Instant::now()) {
                    match rx.recv_timeout(left) {
                        Ok(Frame {
                            header: Reply::Ok { .. } | Reply::Exit { .. },
                            ..
                        })
                        | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        }
        let _ = out.shutdown(std::net::Shutdown::Both);
        drop(rx);
        let _ = reader.join();
        result
    }

    /// Mata o grupo inteiro pelo daemon (princípio 9). É o daemon que sabe se
    /// o processo já foi colhido: o app nunca sinaliza o pid sozinho.
    pub(crate) fn kill(&self, id: Uuid) -> Result<(), String> {
        self.request(
            |seq| Request::Kill { seq, id },
            Vec::new(),
            self.connector.deadlines().reply,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// Redimensiona o PTY `id` no daemon. No remoto quem chama está fora do
    /// lock do pool (`PtyPool::resize`).
    pub(crate) fn resize_pty(&self, id: Uuid, cols: u16, rows: u16) -> Result<(), String> {
        self.request(
            |seq| Request::Resize {
                seq,
                id,
                cols,
                rows,
            },
            Vec::new(),
            self.connector.deadlines().reply,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// O nome da aba mudou (v7, decisão 13 do R2): o daemon troca o
    /// `label`. Quem chama já redigiu; aqui só o formato.
    pub(crate) fn set_label(&self, id: Uuid, label: Option<String>) -> Result<(), String> {
        self.request(
            |seq| Request::Label {
                seq,
                id,
                label: crate::daemon::protocol::clean_label(label),
            },
            Vec::new(),
            self.connector.deadlines().reply,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// O registro de sessões (v9, S2b): a versão e o layout, redigido pelo
    /// daemon (padrões) — o app já tinha mandado com a redação completa.
    pub(crate) fn registry_get(&self) -> Result<(RegistryVersion, tyba_registry::Layout), String> {
        self.registry_get_or_fail().map_err(|e| e.to_string())
    }

    /// [`Self::registry_get`] que diz se o daemon respondeu (`Refused`) ou
    /// não (`Uncertain`, ou a conexão caída): a queda não vira releitura.
    pub(crate) fn registry_get_or_fail(
        &self,
    ) -> Result<(RegistryVersion, tyba_registry::Layout), Failure> {
        let frame = self.request_frame(
            |seq| Request::RegistryGet { seq },
            Vec::new(),
            self.connector.deadlines().reply,
        )?;
        match frame.header {
            Reply::Registry { version, .. } => {
                // O erro do `serde_json` cita o valor que não leu: só a posição.
                let layout = serde_json::from_slice(&frame.body).map_err(|e| {
                    Failure::Refused(format!(
                        "registro ilegível (linha {}, coluna {})",
                        e.line(),
                        e.column()
                    ))
                })?;
                Ok((version, layout))
            }
            other => Err(Failure::Refused(
                self.connector
                    .unexpected("registro: resposta inesperada", &other),
            )),
        }
    }

    /// Troca o registro inteiro pelo `layout`, que quem chama já redigiu
    /// (a redação completa do app: literais do Orbit e impressões). A
    /// migração ([`RegistryBase::Migrate`]) só vale no daemon local: pela
    /// ponte ou pelo socket encaminhado de um host, recusada aqui, antes de
    /// sair qualquer byte.
    pub(crate) fn registry_replace(
        &self,
        layout: &tyba_registry::Layout,
        base: RegistryBase,
    ) -> Result<RegistryVersion, Failure> {
        let (expect, migrate) = match base {
            RegistryBase::Version(v) => (Some(v), false),
            RegistryBase::Migrate if self.is_remote() => {
                return Err(Failure::Refused(
                    "a migração do layout só vale no daemon local".into(),
                ))
            }
            RegistryBase::Migrate => (None, true),
        };
        let body = serde_json::to_vec(layout)
            .map_err(|_| Failure::Refused("registro: falha ao serializar".into()))?;
        match self.request(
            |seq| Request::RegistryReplace {
                seq,
                expect,
                migrate,
            },
            body,
            self.connector.deadlines().reply,
            None,
        )? {
            Reply::RegistryChanged { version, .. } => Ok(version),
            other => Err(Failure::Refused(
                self.connector
                    .unexpected("registro: resposta inesperada", &other),
            )),
        }
    }

    /// Uma mutação do registro (S2b-2b) em cima da versão `expect`: se outro
    /// cliente gravou no meio, `Refused` com o `Stale` e nada muda. O texto
    /// da mudança já vem redigido por quem chama (a redação completa do
    /// app).
    pub(crate) fn registry_change(
        &self,
        change: &tyba_registry::Change,
        expect: RegistryVersion,
    ) -> Result<RegistryVersion, Failure> {
        match self.request(
            |seq| Request::RegistryChange {
                seq,
                change: change.clone(),
                expect: Some(expect),
            },
            Vec::new(),
            self.connector.deadlines().reply,
            None,
        )? {
            Reply::RegistryChanged { version, .. } => Ok(version),
            other => Err(Failure::Refused(
                self.connector
                    .unexpected("registro: resposta inesperada", &other),
            )),
        }
    }

    /// Os avisos de mudança do registro (S2b-2), numa conexão própria com o
    /// mesmo daemon: cada `RegistryUpdated` vira uma versão no `Receiver`.
    /// A conexão caída (o daemon saiu, ou derrubou o aviso que não coube)
    /// fecha o `Receiver`: quem ouve reabre e relê com `Get`. Conexão
    /// própria porque um daemon v9 anterior ao `RegistryWatch` fecha a
    /// conexão que o manda — a de controle levaria as abas junto.
    ///
    /// Só o daemon local: pela ponte ou pelo socket encaminhado de um host,
    /// recusado aqui, antes de sair qualquer byte (a mesma regra da
    /// migração).
    pub(crate) fn registry_watch(&self) -> Result<RegistryWatch, String> {
        if self.is_remote() {
            return Err("os avisos do registro só valem no daemon local".into());
        }
        let deadlines = self.connector.deadlines();
        let (mut out, mut input, pid, _keep) = open(&self.connector, Some(deadlines.reopen))?;
        if pid != self.daemon_pid {
            return Err("o daemon do socket não é mais o deste cliente".into());
        }
        let failed = |e: std::io::Error| e.to_string();
        write_frame(&mut out, &Frame::new(Request::RegistryWatch { seq: 1 })).map_err(failed)?;
        input
            .get_ref()
            .set_read_timeout(Some(deadlines.reply))
            .map_err(failed)?;
        match read_frame::<Reply>(&mut input).map_err(failed)? {
            Some(Frame {
                header: Reply::Ok { seq: 1 },
                ..
            }) => {}
            Some(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => return Err(message),
            other => {
                return Err(self
                    .connector
                    .unexpected("registro: resposta inesperada", &other))
            }
        }
        input.get_ref().set_read_timeout(None).map_err(failed)?;
        let (tx, updates) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("tyba-registry-watch".into())
            .spawn(move || {
                while let Ok(Some(frame)) = read_frame::<Reply>(&mut WokenRead(&mut input)) {
                    if let Reply::RegistryUpdated { version } = frame.header {
                        if tx.send(version).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(RegistryWatch {
            stream: out,
            updates,
        })
    }

    /// `ECHO` do termios do PTY `id`, perguntado ao daemon.
    pub(crate) fn line_echo(&self, id: Uuid) -> Option<bool> {
        self.query(id)?.1
    }

    /// Com a conexão caída, "não sei" na hora, sem reabrir (quem reabre é o
    /// próximo pedido). No local roda sob o lock do pool; no remoto, na fila
    /// da aba de host.
    fn query(&self, id: Uuid) -> Option<(Option<u32>, Option<bool>)> {
        match self.send(
            |seq| Request::Query { seq, id },
            Vec::new(),
            self.connector.deadlines().query,
            None,
        ) {
            Ok(Reply::State {
                foreground_group,
                line_echo,
                ..
            }) => Some((foreground_group, line_echo)),
            _ => None,
        }
    }
}

/// O `MasterPty` de um PTY do daemon.
pub struct DaemonMaster {
    client: Arc<DaemonClient>,
    id: Uuid,
    size: Mutex<PtySize>,
    output: Mutex<Option<Receiver<Vec<u8>>>>,
    writer_taken: AtomicBool,
    /// A conexão de dados, para o `Detach`.
    data: Arc<Mutex<UnixStream>>,
    start: Option<u64>,
    /// O `lost` do `Attached` desta ligação.
    lost: bool,
    cut: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
    wake: Weak<SyncSender<Vec<u8>>>,
    /// O que segura a conexão de dados (a ponte), com a thread dela.
    _keep: Option<Keep>,
}

impl DaemonMaster {
    /// A conexão de dados com o daemon REMOTO caiu sem `Exit` (R2 bloco 5):
    /// a saída acabou (EOF), mas o processo não. Vale depois do EOF; no
    /// daemon local é sempre `false` (lá a queda é a saída, D6).
    pub fn dropped(&self) -> bool {
        self.dropped.load(Ordering::SeqCst)
    }

    /// A queda foi o "Derrubar" do dono de lá ([`DROPPED_BY_OWNER`]): a aba
    /// não religa sozinha.
    pub fn held(&self) -> bool {
        self.dropped() && self.held.load(Ordering::SeqCst)
    }

    /// O daemon desta sessão, opaco (para a volta e o kill depois da queda
    /// conferirem que é o mesmo).
    pub fn daemon_id(&self) -> DaemonId {
        self.client.daemon_id()
    }

    /// Antes do que esta ligação recebeu houve saída que nenhum app viu. No
    /// PTY recém-nascido: o `attach` do spawn chegou depois do prazo em que
    /// o daemon segura a leitura, e o começo da saída caiu do anel.
    pub(crate) fn lost_before_attach(&self) -> bool {
        self.lost
    }

    /// O mesmo, para quem fica com a saída depois que o master vai embora
    /// (a thread emissora do pool).
    pub(crate) fn dropped_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.dropped)
    }

    /// ⌘Q com o daemon: a saída para de chegar ao leitor. O que já está na
    /// fila dele segue; depois, EOF sem `Exit`. O que o daemon mandar daqui
    /// até o [`Self::detach`] é jogado fora (volta como não visto).
    pub fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        // Leitor parado na fila vazia: acorda e vê o corte. Fila cheia: ele
        // está lendo e vê o corte ao esvaziá-la.
        if let Some(data) = self.wake.upgrade() {
            let _ = data.try_send(Vec::new());
        }
    }

    /// A posição absoluta do primeiro byte que o leitor recebe (o começo do
    /// anel). `None`: daemon de antes, que não diz.
    pub fn start(&self) -> Option<u64> {
        self.start
    }

    /// ⌘Q com o daemon (D4): para de receber a saída sem matar o processo. O
    /// daemon responde com `Ok` DEPOIS de toda saída que já tinha posto na
    /// fila desta conexão; ali a saída acaba (EOF) sem `Exit`. No próximo
    /// `attach` conta como visto até `processed` (a posição absoluta até onde
    /// o app processou) ou, sem ele, tudo o que o daemon mandou.
    ///
    /// `by`: o ⌘Q não espera além dele (R2 bloco 6). A escrita que não anda
    /// até lá (o `ssh` de um host parado, que não lê mais o socket) desiste;
    /// a conexão fecha com o app, e o daemon conta como visto o que mandou.
    pub fn detach(&self, processed: Option<u64>, by: Instant) -> Result<(), String> {
        let request = Frame::new(Request::Detach {
            seq: DETACH_SEQ,
            id: self.id,
            processed,
        });
        let mut data = self
            .data
            .try_lock_until(by)
            .ok_or_else(|| "a conexão de dados está ocupada".to_string())?;
        // `set_write_timeout` recusa zero: o prazo vencido ainda tenta 1 ms.
        let left = by
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        data.set_write_timeout(Some(left.min(self.client.connector.deadlines().write)))
            .map_err(|e| e.to_string())?;
        write_frame(&mut *data, &request).map_err(|e| e.to_string())
    }

    /// `ECHO` do termios do PTY, perguntado ao daemon (ver
    /// [`crate::pty::PtyPool::line_echo`]).
    pub fn line_echo(&self) -> Option<bool> {
        self.client.line_echo(self.id)
    }

    /// Quem troca o nome da aba (v7), para chamar fora do lock do pool.
    pub fn labeler(&self) -> (Arc<DaemonClient>, Uuid) {
        (Arc::clone(&self.client), self.id)
    }
}

impl MasterPty for DaemonMaster {
    fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
        self.client
            .resize_pty(self.id, size.cols, size.rows)
            .map_err(anyhow::Error::msg)?;
        *self.size.lock() = size;
        Ok(())
    }

    fn get_size(&self) -> Result<PtySize, anyhow::Error> {
        Ok(*self.size.lock())
    }

    /// Uma vez só: a saída é uma fila, não um fd que se duplica.
    fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>, anyhow::Error> {
        let output = self
            .output
            .lock()
            .take()
            .ok_or_else(|| anyhow::anyhow!("a saída deste pty já tem leitor"))?;
        Ok(Box::new(DaemonReader {
            output,
            pending: Vec::new(),
            at: 0,
            cut: Arc::clone(&self.cut),
        }))
    }

    fn take_writer(&self) -> Result<Box<dyn Write + Send>, anyhow::Error> {
        if self.writer_taken.swap(true, Ordering::SeqCst) {
            anyhow::bail!("a entrada deste pty já foi tomada");
        }
        Ok(Box::new(DaemonWriter {
            client: Arc::clone(&self.client),
            id: self.id,
        }))
    }

    /// No remoto, `None` sem perguntar: o grupo de lá não é desta máquina.
    fn process_group_leader(&self) -> Option<libc::pid_t> {
        if self.client.is_remote() {
            return None;
        }
        let group = self.client.query(self.id)?.0?;
        libc::pid_t::try_from(group).ok()
    }

    /// O fd mora no daemon.
    fn as_raw_fd(&self) -> Option<std::os::unix::io::RawFd> {
        None
    }

    fn tty_name(&self) -> Option<std::path::PathBuf> {
        None
    }
}

/// A saída do PTY como `Read`: cada `Output` do daemon é um pedaço; o fim da
/// fila (o `Exit`, ou a conexão caindo) é o EOF. Depois do corte do ⌘Q
/// ([`DaemonMaster::cut`]), a fila vazia também é.
struct DaemonReader {
    output: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    at: usize,
    cut: Arc<AtomicBool>,
}

impl Read for DaemonReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.at >= self.pending.len() {
            let next = if self.cut.load(Ordering::SeqCst) {
                self.output.try_recv().ok()
            } else {
                self.output.recv().ok()
            };
            match next {
                Some(chunk) => {
                    self.pending = chunk;
                    self.at = 0;
                }
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.pending.len() - self.at);
        buf[..n].copy_from_slice(&self.pending[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A entrada do PTY como `Write`: cada `write` vira um `Write` no daemon e
/// espera o "ok" dele (o erro volta a quem escreveu, como num fd).
struct DaemonWriter {
    client: Arc<DaemonClient>,
    id: Uuid,
}

impl Write for DaemonWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(MAX_BODY_BYTES as usize);
        let id = self.id;
        self.client
            .request(
                |seq| Request::Write { seq, id },
                buf[..n].to_vec(),
                self.client.connector.deadlines().reply,
                None,
            )
            .map_err(std::io::Error::other)?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// O `Child` de um PTY do daemon. No local o pid é real (mesma máquina):
/// serve ao prober, ao `leader_pid` e à pausa. No remoto é sempre `None`.
/// Matar, nos dois, só pelo daemon.
pub struct DaemonChild {
    client: Arc<DaemonClient>,
    id: Uuid,
    pid: Option<u32>,
    exit: Arc<ExitSlot>,
}

impl std::fmt::Debug for DaemonChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonChild")
            .field("id", &self.id)
            .field("pid", &self.pid)
            .finish()
    }
}

fn status_of(code: Option<i32>) -> ExitStatus {
    // Sem código (sinal, ou o sistema não contou): falha genérica.
    ExitStatus::with_exit_code(code.map_or(1, |c| c as u32))
}

impl Child for DaemonChild {
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        Ok(self.exit.get().map(status_of))
    }

    fn wait(&mut self) -> std::io::Result<ExitStatus> {
        Ok(status_of(self.exit.wait()))
    }

    fn process_id(&self) -> Option<u32> {
        self.pid
    }
}

impl ChildKiller for DaemonChild {
    fn kill(&mut self) -> std::io::Result<()> {
        self.client.kill(self.id).map_err(std::io::Error::other)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(DaemonKiller {
            client: Arc::clone(&self.client),
            id: self.id,
        })
    }
}

#[derive(Debug)]
struct DaemonKiller {
    client: Arc<DaemonClient>,
    id: Uuid,
}

impl ChildKiller for DaemonKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        self.client.kill(self.id).map_err(std::io::Error::other)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(DaemonKiller {
            client: Arc::clone(&self.client),
            id: self.id,
        })
    }
}

/// O `cmd` leva algum par do env de `base` que não é UTF-8? O env que o app
/// monta é texto; o que não é texto só chega pelo env herdado do processo
/// (`base`), que o `CommandBuilder` copia quando o app não limpa o env.
fn carries_non_utf8(
    cmd: &CommandBuilder,
    base: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> bool {
    base.into_iter().any(|(key, _)| {
        cmd.get_env(&key)
            .is_some_and(|value| key.to_str().is_none() || value.to_str().is_none())
    })
}

/// Liga o app ao daemon LOCAL: conecta no que já serve, ou sobe um
/// (`setsid`, fora do grupo do app) e espera ele publicar o socket. O
/// remoto nunca passa por aqui ([`DaemonClient::connect_via`]).
pub fn connect_or_start(socket: &Path) -> Result<Arc<DaemonClient>, String> {
    connect_or_start_with(socket, start_daemon)
}

/// [`connect_or_start`] com o jeito de subir o daemon na mão (o teste não
/// sobe o próprio binário).
pub(super) fn connect_or_start_with(
    socket: &Path,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<Arc<DaemonClient>, String> {
    match DaemonClient::connect(socket) {
        Ok(client) => return Ok(client),
        // Ele segura a trava: outro daemon não subiria, e esperar só
        // atrasaria o boot. Os PTYs ficam no app. Desde o D6 o nome do
        // socket leva a versão, e o daemon de outra versão mora em outro
        // nome ([`super::previous`]): isto sobra para um nome adulterado.
        Err(e) if e.starts_with(OTHER_VERSION) => return Err(e),
        Err(_) => {}
    }
    start()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match DaemonClient::connect(socket) {
            Ok(client) => return Ok(client),
            Err(e) if std::time::Instant::now() >= deadline => {
                return Err(format!("o daemon não subiu: {e}"))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// `tyba _daemon` em sessão própria: não recebe o SIGHUP nem o `killpg` do
/// grupo do app. A thread colhe o processo se ele sair antes do app (outro
/// daemon já servia), para não sobrar zumbi.
fn start_daemon() -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(super::DAEMON_MODE)
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `setsid` é async-signal-safe, e é a única coisa feita entre o
    // `fork` e o `exec`.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let _ = std::thread::Builder::new()
        .name("tyba-daemon-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gate do T7b, C1: só o aviso do portão, de `seq` 0 e com o motivo
    /// exato, conta como "Derrubar"; qualquer outro erro é erro.
    #[test]
    fn only_the_gate_notice_is_dropped_by_owner() {
        let notice = |seq, message: &str| Reply::Error {
            seq,
            message: message.into(),
        };
        assert!(dropped_by_owner(&notice(0, DROPPED_BY_OWNER)));
        assert!(!dropped_by_owner(&notice(3, DROPPED_BY_OWNER)));
        assert!(!dropped_by_owner(&notice(0, "outro erro")));
        assert!(!dropped_by_owner(&Reply::Ok { seq: 0 }));
    }

    /// O par faz `shutdown` bem quando a leitura começa — a corrida em que o
    /// `recv` puro do macOS perde o fim do fluxo (ver [`WokenRead`]). Cada
    /// volta tem de ver o fim; sem o `poll`, alguma das 2000 fica presa.
    #[test]
    fn woken_read_sees_a_shutdown_that_races_with_the_start_of_the_read() {
        for round in 0..2000 {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut input = BufReader::new(theirs);
                let mut byte = [0u8; 1];
                let _ = tx.send(WokenRead(&mut input).read(&mut byte).ok());
            });
            // Atraso variado, para o `shutdown` cair antes, durante e
            // depois da entrada da outra thread na leitura.
            for _ in 0..(round % 50) * 20 {
                std::hint::spin_loop();
            }
            ours.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Some(0)),
                "volta {round}: a leitura não viu o fim do fluxo"
            );
        }
    }

    fn reader(output: Receiver<Vec<u8>>) -> DaemonReader {
        DaemonReader {
            output,
            pending: Vec::new(),
            at: 0,
            cut: Arc::default(),
        }
    }

    /// Um daemon de outra versão (o do D2, v2) segura a trava e o socket e
    /// recusa o `hello`. O app não sobe outro (ele não conseguiria a trava)
    /// nem espera: desiste na hora, e os PTYs nascem no app.
    #[test]
    fn a_daemon_of_another_version_is_given_up_at_once() {
        let dir = std::env::temp_dir().join(format!(
            "tdv-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let socket = dir.join("daemon.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        std::thread::spawn(move || {
            let _lock = &published;
            for stream in published.listener.incoming() {
                let Ok(stream) = stream else { break };
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                let _ = read_frame::<Request>(&mut input);
                let _ = write_frame(
                    &mut out,
                    &Frame::new(Reply::Error {
                        seq: 0,
                        message: "protocolo do daemon é a versão 2".into(),
                    }),
                );
            }
        });

        let started = std::sync::atomic::AtomicBool::new(false);
        let at = std::time::Instant::now();
        let result = connect_or_start_with(&socket, || {
            started.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert!(result.is_err(), "não fala com o daemon de outra versão");
        assert!(!started.load(Ordering::SeqCst), "nem sobe outro");
        assert!(
            at.elapsed() < Duration::from_secs(1),
            "nem espera: {:?}",
            at.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D6 fatia 2: o env que não é UTF-8 não cabe no protocolo — o spawn é
    /// recusado (o PTY nasce no app) em vez de perder a variável calado.
    #[test]
    fn an_inherited_env_that_is_not_utf8_is_noticed() {
        use std::ffi::{OsStr, OsString};
        use std::os::unix::ffi::OsStrExt;
        let bad = OsStr::from_bytes(b"caf\xe9").to_os_string();
        let base = || {
            vec![
                (OsString::from("PATH"), OsString::from("/bin")),
                (OsString::from("TYBA_FIXTURE_BAD"), bad.clone()),
                (bad.clone(), OsString::from("x")),
            ]
            .into_iter()
        };

        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.env_clear();
        cmd.env("PATH", "/bin");
        assert!(!carries_non_utf8(&cmd, base()), "env limpo, só texto");

        cmd.env("TYBA_FIXTURE_BAD", &bad);
        assert!(carries_non_utf8(&cmd, base()), "valor que não é texto");

        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.env_clear();
        cmd.env(&bad, "x");
        assert!(carries_non_utf8(&cmd, base()), "nome que não é texto");
    }

    /// O que cada conexão do daemon de mentira faz depois do `hello`.
    #[derive(Clone, Copy)]
    enum Script {
        /// Responde o `hello` e fecha.
        DropAfterHello,
        /// Responde tudo com `Ok`, e fecha ao receber um `Spawn`.
        DropOnSpawn,
        /// Responde `list` vazio e cada `Kill` com `Ok` (ou erro, se `false`),
        /// contando os ids mortos.
        AnswerKills(bool),
    }

    const FAKE_PID: u32 = 4242;

    /// Um daemon de mentira: a conexão N segue `scripts[N]` (a última se
    /// repete). Devolve a pasta e os ids que recebeu em `Kill`.
    fn fake_daemon(scripts: Vec<Script>) -> (PathBuf, Receiver<Uuid>) {
        let dir = std::env::temp_dir().join(format!(
            "tdr-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let socket = dir.join("daemon.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        let (killed, kills) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _lock = &published;
            for (n, stream) in published.listener.incoming().enumerate() {
                let Ok(stream) = stream else { break };
                let script = scripts[n.min(scripts.len() - 1)];
                let killed = killed.clone();
                std::thread::spawn(move || serve_fake(stream, script, killed));
            }
        });
        (dir, kills)
    }

    fn serve_fake(stream: UnixStream, script: Script, killed: Sender<Uuid>) {
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let mut out = stream;
        let _ = read_frame::<Request>(&mut input);
        let hello = Frame::new(Reply::HelloOk {
            v: PROTOCOL_VERSION,
            pid: FAKE_PID,
        });
        if write_frame(&mut out, &hello).is_err() {
            return;
        }
        if matches!(script, Script::DropAfterHello) {
            return;
        }
        while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
            let reply = match (script, frame.header) {
                (Script::DropOnSpawn, Request::Spawn { .. }) => return,
                (Script::AnswerKills(ok), Request::Kill { seq, id }) => {
                    let _ = killed.send(id);
                    if ok {
                        Reply::Ok { seq }
                    } else {
                        Reply::Error {
                            seq,
                            message: "não".into(),
                        }
                    }
                }
                (_, Request::List { seq }) => Reply::Ptys {
                    seq,
                    ptys: Vec::new(),
                },
                (_, Request::Kill { seq, .. }) | (_, Request::Write { seq, .. }) => {
                    Reply::Ok { seq }
                }
                _ => continue,
            };
            if write_frame(&mut out, &Frame::new(reply)).is_err() {
                return;
            }
        }
    }

    /// Gate da S2b-2a: a inscrição nos avisos confere o pid do `hello`.
    /// Outro daemon no mesmo socket (o deste cliente saiu e outro subiu no
    /// lugar) nem recebe o pedido: os avisos seriam de outro registro.
    #[test]
    fn the_registry_watch_refuses_another_daemon_on_the_socket() {
        let dir = std::env::temp_dir().join(format!(
            "tdw-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let socket = dir.join("daemon.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        let (asked, watches) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _lock = &published;
            for (n, stream) in published.listener.incoming().enumerate() {
                let Ok(stream) = stream else { break };
                let asked = asked.clone();
                std::thread::spawn(move || {
                    let mut input = BufReader::new(stream.try_clone().unwrap());
                    let mut out = stream;
                    let _ = read_frame::<Request>(&mut input);
                    // A primeira conexão é a do cliente; as outras, de
                    // "outro daemon".
                    let pid = if n == 0 { FAKE_PID } else { FAKE_PID + 1 };
                    let hello = Frame::new(Reply::HelloOk {
                        v: PROTOCOL_VERSION,
                        pid,
                    });
                    if write_frame(&mut out, &hello).is_err() {
                        return;
                    }
                    while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                        if let Request::RegistryWatch { seq } = frame.header {
                            let _ = asked.send(());
                            let _ = write_frame(&mut out, &Frame::new(Reply::Ok { seq }));
                        }
                    }
                });
            }
        });
        let client = DaemonClient::connect(&socket).unwrap();
        let err = client.registry_watch().err().expect("recusada");
        assert!(err.contains("não é mais"), "{err}");
        assert!(watches.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wait_closed(client: &DaemonClient) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !client.is_closed() {
            assert!(std::time::Instant::now() < deadline, "a conexão não caiu");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn late_kills(client: &DaemonClient) -> Vec<Uuid> {
        client.state.lock().late_kill.values().copied().collect()
    }

    fn true_cmd() -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/true");
        cmd.env_clear();
        cmd
    }

    /// Gate da D6 fatia 2: o `spawn` em voo quando a conexão cai pode ter
    /// nascido lá. Ele vai ao `late_kill`, a conexão nova o mata, e ele só
    /// sai da lista depois que o daemon diz que matou.
    #[test]
    fn a_spawn_in_flight_when_the_connection_drops_is_killed_after_reopening() {
        let (dir, kills) = fake_daemon(vec![Script::DropOnSpawn, Script::AnswerKills(true)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        let id = Uuid::new_v4();
        assert!(matches!(
            client.spawn(id, &true_cmd(), PtySize::default(), Sweep::Never, None),
            Err(Failure::Uncertain(_))
        ));
        wait_closed(&client);
        assert_eq!(late_kills(&client), vec![id]);

        client.list().expect("reabre e lista");
        assert_eq!(kills.recv_timeout(Duration::from_secs(5)), Ok(id));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !late_kills(&client).is_empty() {
            assert!(std::time::Instant::now() < deadline, "ficou na lista");
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O kill do órfão que o daemon recusou não tira o órfão da lista.
    #[test]
    fn an_orphan_stays_listed_until_the_daemon_kills_it() {
        let (dir, kills) = fake_daemon(vec![Script::DropOnSpawn, Script::AnswerKills(false)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        let id = Uuid::new_v4();
        let _ = client.spawn(id, &true_cmd(), PtySize::default(), Sweep::Never, None);
        wait_closed(&client);
        client.list().expect("reabre e lista");
        assert_eq!(kills.recv_timeout(Duration::from_secs(5)), Ok(id));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(late_kills(&client), vec![id]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Gate do 3b-3: o `spawn` que desistiu de esperar e o link largado logo
    /// depois. Fechada a conexão, o `Spawned` atrasado não teria quem o
    /// lesse: o `Kill` sai antes, pela mesma conexão.
    #[test]
    fn closing_the_control_kills_the_late_spawns_first() {
        let (dir, kills) = fake_daemon(vec![Script::AnswerKills(true)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        let id = Uuid::new_v4();
        client.state.lock().late_kill.insert(77, id);

        assert!(
            client.close_control().is_empty(),
            "saiu pela conexão aberta"
        );
        assert_eq!(kills.recv_timeout(Duration::from_secs(5)), Ok(id));
        assert!(late_kills(&client).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Com a conexão já caída, o `Kill` não tem por onde sair: volta para
    /// quem abrir o próximo cliente do mesmo daemon.
    #[test]
    fn closing_a_dropped_control_hands_the_late_spawns_back() {
        let (dir, kills) = fake_daemon(vec![Script::DropOnSpawn, Script::AnswerKills(true)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        let id = Uuid::new_v4();
        let _ = client.spawn(id, &true_cmd(), PtySize::default(), Sweep::Never, None);
        wait_closed(&client);

        assert_eq!(client.close_control(), vec![id]);
        assert!(kills.recv_timeout(Duration::from_millis(200)).is_err());

        let next = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        next.kill_left_behind(vec![id]);
        assert_eq!(kills.recv_timeout(Duration::from_secs(5)), Ok(id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Órfão na lista e a conexão nova caindo logo depois do `hello`: a
    /// reabertura não trava (antes o kill do órfão reabria de novo com a
    /// trava presa, na mesma thread).
    #[test]
    fn reopening_with_an_orphan_on_a_connection_that_drops_again_does_not_hang() {
        let (dir, _kills) = fake_daemon(vec![Script::DropOnSpawn, Script::DropAfterHello]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        let _ = client.spawn(
            Uuid::new_v4(),
            &true_cmd(),
            PtySize::default(),
            Sweep::Never,
            None,
        );
        wait_closed(&client);
        let (done, finished) = std::sync::mpsc::channel();
        let asking = Arc::clone(&client);
        std::thread::spawn(move || {
            let _ = asking.kill(Uuid::new_v4());
            let _ = done.send(());
        });
        assert!(
            finished.recv_timeout(Duration::from_secs(10)).is_ok(),
            "a reabertura travou"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A consulta roda com o lock do pool preso: com a conexão caída ela
    /// responde "não sei" na hora e não reabre.
    #[test]
    fn a_query_on_a_dropped_connection_does_not_reopen() {
        let (dir, _kills) = fake_daemon(vec![Script::AnswerKills(true)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        client.break_control();
        wait_closed(&client);
        assert_eq!(client.query(Uuid::new_v4()), None);
        assert!(client.is_closed(), "a consulta reabriu a conexão");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// O que o daemon de mentira recebeu num `Spawn`: `meta`, env e pasta.
    type SpawnSeen = (Option<String>, Vec<(String, String)>, Option<String>);

    /// R2 bloco 1: um daemon de mentira por `socketpair`, como a ponte. Cada
    /// `dial` é um par novo; a ponta de lá responde `hello` (pid de outra
    /// máquina, depois de `hello_delay`), `spawn` (com pid), `attach`,
    /// `query` (com grupo) e `list` (com pid e `meta` do host), e anota o
    /// que cada `spawn` levou. O `Keep` de cada conexão avisa quando é
    /// largado (o `ssh` da ponte sairia ali).
    struct PairDial {
        dials: AtomicU64,
        spawns: Mutex<Sender<SpawnSeen>>,
        dropped: Mutex<Sender<u64>>,
        /// `false`: a ponta de lá fecha antes de responder o `hello`.
        answers: bool,
        /// Latência do SSH, de mentira.
        hello_delay: Duration,
    }

    struct DropFlag(u64, Mutex<Sender<u64>>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            let _ = self.1.lock().send(self.0);
        }
    }

    impl Dial for PairDial {
        fn dial(&self) -> Result<(UnixStream, Keep), String> {
            let n = self.dials.fetch_add(1, Ordering::SeqCst);
            let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            if self.answers {
                let spawns = self.spawns.lock().clone();
                let delay = self.hello_delay;
                std::thread::spawn(move || serve_pair(theirs, spawns, delay));
            } else {
                // Lê o `hello` e fecha sem responder.
                std::thread::spawn(move || {
                    let mut input = BufReader::new(theirs);
                    let _ = read_frame::<Request>(&mut input);
                });
            }
            let flag = DropFlag(n, Mutex::new(self.dropped.lock().clone()));
            Ok((ours, Arc::new(flag)))
        }
    }

    fn serve_pair(stream: UnixStream, spawns: Sender<SpawnSeen>, hello_delay: Duration) {
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let mut out = stream;
        while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
            let reply = match frame.header {
                Request::Hello { .. } => {
                    std::thread::sleep(hello_delay);
                    Reply::HelloOk {
                        v: PROTOCOL_VERSION,
                        pid: FAKE_PID,
                    }
                }
                Request::Spawn {
                    seq,
                    meta,
                    env,
                    cwd,
                    ..
                } => {
                    let _ = spawns.send((meta.map(|m| m.0), env, cwd));
                    Reply::Spawned {
                        seq,
                        pid: Some(FAKE_PID + 1),
                    }
                }
                // Cabeçalho que não decodifica, com o texto do host dentro
                // (o erro do serde o repete).
                Request::Attach { id, .. } if id == Uuid::max() => {
                    let header = format!("{{\"msg\":\"attached\",\"seq\":\"{SYNTHETIC_KEY}\"}}");
                    let mut raw = (header.len() as u32).to_be_bytes().to_vec();
                    raw.extend_from_slice(&0u32.to_be_bytes());
                    raw.extend_from_slice(header.as_bytes());
                    let _ = out.write_all(&raw);
                    continue;
                }
                Request::Attach { seq, id, .. } => Reply::Attached {
                    seq,
                    id,
                    exited: None,
                    seen: 0,
                    lost: if id == LATE_ATTACH_ID { 4096 } else { 0 },
                    start: Some(0),
                },
                Request::Query { seq, .. } => Reply::State {
                    seq,
                    foreground_group: Some(FAKE_PID + 2),
                    line_echo: Some(true),
                },
                Request::List { seq } => Reply::Ptys {
                    seq,
                    ptys: vec![PtyInfo {
                        label: None,
                        id: Uuid::nil(),
                        pid: Some(FAKE_PID + 1),
                        cols: 80,
                        rows: 24,
                        exited: None,
                        meta: Some(Opaque("token-do-host".into())),
                        sweep: Sweep::Never,
                        attached: false,
                    }],
                },
                Request::Kill { seq, .. } | Request::Write { seq, .. } => Reply::Ok { seq },
                // Texto do host com cara de segredo (a chave de exemplo da
                // documentação da AWS).
                Request::Resize { seq, .. } => Reply::Error {
                    seq,
                    message: format!("recusado: {SYNTHETIC_KEY}"),
                },
                _ => continue,
            };
            if write_frame(&mut out, &Frame::new(reply)).is_err() {
                return;
            }
        }
    }

    const SYNTHETIC_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
    /// O PTY cujo `attach` do spawn o [`PairDial`] responde com `lost`.
    const LATE_ATTACH_ID: Uuid = Uuid::from_u128(0x1a7e);

    /// O `attach` do spawn que chega com `lost` (o prazo da espera do daemon
    /// venceu, o começo da saída caiu do anel): o master diz, para o pool
    /// marcar a perda em vez de mostrar a saída sem o começo e sem aviso.
    #[test]
    fn a_spawn_whose_attach_lost_output_says_so() {
        let lost = |id: Uuid| {
            let (dial, _spawns, _dropped) = pair_dial(true);
            let client = DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT).unwrap();
            let remote = RemoteSpawn {
                argv: vec!["/bin/sh".into()],
                ..Default::default()
            };
            let (master, _child) = client
                .spawn_remote(id, remote, PtySize::default(), Sweep::Never)
                .unwrap();
            let master: &dyn MasterPty = &*master;
            master
                .downcast_ref::<DaemonMaster>()
                .unwrap()
                .lost_before_attach()
        };
        assert!(lost(LATE_ATTACH_ID));
        assert!(!lost(Uuid::new_v4()));
    }

    fn pair_dial_with(
        answers: bool,
        hello_delay: Duration,
    ) -> (Arc<PairDial>, Receiver<SpawnSeen>, Receiver<u64>) {
        let (spawns, spawns_rx) = std::sync::mpsc::channel();
        let (dropped, dropped_rx) = std::sync::mpsc::channel();
        let dial = Arc::new(PairDial {
            dials: AtomicU64::new(0),
            spawns: Mutex::new(spawns),
            dropped: Mutex::new(dropped),
            answers,
            hello_delay,
        });
        (dial, spawns_rx, dropped_rx)
    }

    fn pair_dial(answers: bool) -> (Arc<PairDial>, Receiver<SpawnSeen>, Receiver<u64>) {
        pair_dial_with(answers, Duration::ZERO)
    }

    /// Os conectores remotos (SSH na fatia 5, tailnet na 7) ligam a CLI
    /// remota: sem sink o `attach` vai sem relay, com ele vai com relay.
    #[test]
    fn a_remote_connector_takes_a_relay_sink() {
        let sink: RelaySink = Arc::new(|_| {});
        let (dial, _spawns, _dropped) = pair_dial(true);
        let ssh = DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT).unwrap();
        assert!(ssh.relay_hook().is_none(), "sem sink, attach sem relay");
        ssh.set_relay_sink(Arc::clone(&sink));
        assert!(ssh.relay_hook().is_some());
        let (dial, _spawns, _dropped) = pair_dial(true);
        let tailnet = DaemonClient::connect_via(Connector::Tailnet(dial), SPAWN_TIMEOUT).unwrap();
        assert!(tailnet.relay_hook().is_none(), "sem sink, attach sem relay");
        tailnet.set_relay_sink(Arc::clone(&sink));
        assert!(tailnet.relay_hook().is_some());
        // Um `rid` que não está em aberto não sai.
        assert!(ssh.relay_reply("00", 0, Vec::new(), String::new()).is_err());
    }

    /// O `rid` em aberto: uso único, com teto, e o de conexão que fechou
    /// não responde.
    #[test]
    fn relay_pending_is_single_use_and_capped() {
        let pending = RelayPending::default();
        let (a, _b) = UnixStream::pair().unwrap();
        let data = Arc::new(Mutex::new(a));
        let now = Instant::now();
        assert!(pending.insert("r1".into(), Arc::downgrade(&data), now));
        assert!(
            !pending.insert("r1".into(), Arc::downgrade(&data), now),
            "repetido"
        );
        assert!(pending.take("r1").is_some());
        assert!(pending.take("r1").is_none(), "uso único");
        for i in 0..MAX_RELAY_PENDING {
            assert!(pending.insert(format!("k{i}"), Arc::downgrade(&data), now));
        }
        assert!(!pending.insert("cheio".into(), Arc::downgrade(&data), now));
        // A conexão fechou: os dela saem da lista e não respondem.
        drop(data);
        assert!(pending.insert("depois".into(), Weak::new(), now));
        assert!(pending.take("k0").is_none());
    }

    /// A resposta nunca espera a conexão de dados sem prazo (revisão do
    /// ede81d94, M2): com outro escritor preso nela, é largada no prazo.
    #[test]
    fn a_relay_reply_gives_up_on_a_busy_data_connection() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let data = Mutex::new(a);
        let frame = Frame::with_body(
            Request::RelayReply {
                seq: DETACH_SEQ + 1,
                rid: "r1".into(),
                code: 0,
                stderr: String::new(),
            },
            b"ok".to_vec(),
        );
        let held = data.lock();
        let started = Instant::now();
        let busy = write_relay_frame(&data, &frame, Duration::from_millis(50));
        assert!(busy.is_err(), "{busy:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held);
        write_relay_frame(&data, &frame, Duration::from_millis(50)).unwrap();
        b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut first = [0u8; 1];
        b.read_exact(&mut first).unwrap();
    }

    /// A resposta não deixa o prazo de escrita na conexão das teclas, e a
    /// que não sai inteira fecha a conexão em vez de deixar meio quadro no
    /// fio para o próximo `Input` (revisão do 911daf8a).
    #[test]
    fn a_relay_reply_restores_the_timeout_and_closes_on_a_partial_write() {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_write_timeout(None).unwrap();
        let data = Mutex::new(a);
        let frame = |body: Vec<u8>| {
            Frame::with_body(
                Request::RelayReply {
                    seq: DETACH_SEQ + 1,
                    rid: "r1".into(),
                    code: 0,
                    stderr: String::new(),
                },
                body,
            )
        };
        write_relay_frame(&data, &frame(b"ok".to_vec()), Duration::from_millis(50)).unwrap();
        assert_eq!(data.lock().write_timeout().unwrap(), None, "o prazo voltou");

        // Ninguém lê do outro lado: o corpo grande para no meio e estoura o
        // prazo. A conexão fecha: escrever de novo falha, nada corrompido.
        let big = frame(vec![b'x'; 4 * 1024 * 1024]);
        let partial = write_relay_frame_with(
            &data,
            &big,
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        assert!(partial.is_err(), "{partial:?}");
        assert!(data.lock().write_all(b"Input").is_err(), "conexão fechada");
        drop(b);
    }

    /// O par de um daemon remoto nunca entrega pid: nem o do `spawn`, nem o
    /// grupo em primeiro plano (que nem é perguntado). Do lado de lá chega
    /// só o que o `RemoteSpawn` disse: nem o env, nem a pasta, nem o token
    /// deste app. O `spawn` com o `CommandBuilder` local é recusado.
    #[test]
    fn a_remote_pair_has_no_pid_and_sends_only_the_remote_spawn() {
        let (dial, spawns, _dropped) = pair_dial(true);
        let client =
            DaemonClient::connect_via(Connector::Bridge(dial.clone()), SPAWN_TIMEOUT).unwrap();
        assert!(client.is_remote());
        let debug = format!("{client:?}");
        assert!(!debug.contains(&FAKE_PID.to_string()), "{debug}");

        let mut cmd = true_cmd();
        cmd.env(PANE_TOKEN_ENV, "token-sintetico-de-teste");
        cmd.cwd("/pasta/local");
        assert!(matches!(
            client.spawn(Uuid::new_v4(), &cmd, PtySize::default(), Sweep::Never, None),
            Err(Failure::Refused(_))
        ));

        let remote = RemoteSpawn {
            label: None,
            argv: vec!["/bin/sh".into(), "-l".into()],
            env: vec![("HOME".into(), "/home/remoto".into())],
            cwd: None,
            relay: false,
        };
        let (master, child) = client
            .spawn_remote(Uuid::new_v4(), remote, PtySize::default(), Sweep::Never)
            .unwrap();
        assert_eq!(
            spawns.recv_timeout(Duration::from_secs(5)),
            Ok((None, vec![("HOME".into(), "/home/remoto".into())], None))
        );
        assert!(spawns.try_recv().is_err(), "só um spawn chegou lá");
        assert_eq!(child.process_id(), None);
        assert_eq!(master.process_group_leader(), None);
        // Controle + dados do PTY: duas conexões pelo conector.
        assert_eq!(dial.dials.load(Ordering::SeqCst), 2);
        // O erro que o host mandou chega redigido.
        let err = master.resize(PtySize::default()).unwrap_err().to_string();
        assert!(err.starts_with("recusado"), "{err}");
        assert!(!err.contains(SYNTHETIC_KEY), "{err}");
        // A lista do host sai sem pid e sem `meta`.
        let listed = client.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].pid, None);
        assert!(listed[0].meta.is_none());
    }

    /// O `attach` que não decodifica: o erro (que repete o texto do host)
    /// chega redigido.
    #[test]
    fn a_remote_attach_that_does_not_decode_is_redacted() {
        let (dial, _spawns, _dropped) = pair_dial(true);
        let client = DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT).unwrap();
        let err = match client.spawn_remote(
            Uuid::max(),
            RemoteSpawn {
                argv: vec!["/bin/true".into()],
                ..Default::default()
            },
            PtySize::default(),
            Sweep::Never,
        ) {
            Err(Failure::Uncertain(err)) => err,
            other => panic!("{:?}", other.map(|_| ())),
        };
        assert!(err.starts_with("attach"), "{err}");
        assert!(!err.contains(SYNTHETIC_KEY), "{err}");
    }

    /// Um daemon remoto que responde o `attach` e depois para de ler a
    /// conexão de dados (o `ssh` de um host parado).
    struct StallDial;

    impl Dial for StallDial {
        fn dial(&self) -> Result<(UnixStream, Keep), String> {
            let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            std::thread::spawn(move || {
                let mut input = BufReader::new(theirs.try_clone().unwrap());
                let mut out = theirs;
                while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                    let reply = match frame.header {
                        Request::Hello { .. } => Reply::HelloOk {
                            v: PROTOCOL_VERSION,
                            pid: FAKE_PID,
                        },
                        Request::Spawn { seq, .. } => Reply::Spawned { seq, pid: None },
                        Request::Attach { seq, id, .. } => {
                            let _ = write_frame(
                                &mut out,
                                &Frame::new(Reply::Attached {
                                    seq,
                                    id,
                                    exited: None,
                                    seen: 0,
                                    lost: 0,
                                    start: Some(0),
                                }),
                            );
                            // Não lê mais nada: segura a ponta até o teste acabar.
                            std::thread::sleep(Duration::from_secs(60));
                            return;
                        }
                        Request::Kill { seq, .. } => Reply::Ok { seq },
                        _ => continue,
                    };
                    if write_frame(&mut out, &Frame::new(reply)).is_err() {
                        return;
                    }
                }
            });
            Ok((ours, Arc::new(())))
        }
    }

    /// R2 bloco 6: o `Detach` do ⌘Q numa conexão de dados que não anda
    /// (o buffer cheio, o servidor parado) desiste no prazo do ⌘Q — antes,
    /// cada aba de host segurava o fim do app pelo prazo de escrita remoto
    /// inteiro (20 s), uma depois da outra.
    #[test]
    fn the_quit_detach_gives_up_at_the_quit_deadline() {
        let client =
            DaemonClient::connect_via(Connector::Bridge(Arc::new(StallDial)), SPAWN_TIMEOUT)
                .unwrap();
        let (master, _child) = client
            .spawn_remote(
                Uuid::new_v4(),
                RemoteSpawn {
                    argv: vec!["/bin/sh".into()],
                    ..Default::default()
                },
                PtySize::default(),
                Sweep::Never,
            )
            .unwrap();
        let master: &dyn MasterPty = &*master;
        let master = master.downcast_ref::<DaemonMaster>().unwrap();
        // Enche o buffer da conexão de dados: lá ninguém lê.
        {
            let data = master.data.lock();
            data.set_nonblocking(true).unwrap();
            let junk = [0u8; 65536];
            while (&*data).write(&junk).is_ok() {}
            data.set_nonblocking(false).unwrap();
        }
        let started = Instant::now();
        let result = master.detach(Some(0), started + Duration::from_millis(300));
        assert!(result.is_err(), "a escrita não andou");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "o ⌘Q esperou {:?}",
            started.elapsed()
        );
    }

    /// Um daemon v8 que manda o estado do agente (`Agent`) na conexão de
    /// dados logo depois do `Attached`, e saída depois dele.
    struct AgentDial;

    impl Dial for AgentDial {
        fn dial(&self) -> Result<(UnixStream, Keep), String> {
            let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            std::thread::spawn(move || {
                let mut input = BufReader::new(theirs.try_clone().unwrap());
                let mut out = theirs;
                while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                    let frames = match frame.header {
                        Request::Hello { .. } => vec![Frame::new(Reply::HelloOk {
                            v: PROTOCOL_VERSION,
                            pid: FAKE_PID,
                        })],
                        Request::Spawn { seq, .. } => {
                            vec![Frame::new(Reply::Spawned { seq, pid: None })]
                        }
                        Request::Attach { seq, id, .. } => vec![
                            Frame::new(Reply::Attached {
                                seq,
                                id,
                                exited: None,
                                seen: 0,
                                lost: 0,
                                start: Some(0),
                            }),
                            // De outro PTY: nunca chega a este.
                            Frame::new(Reply::Agent {
                                id: Uuid::nil(),
                                event: tyba_ptyd::protocol::AgentEvent {
                                    hook_event_name: "Stop".into(),
                                    notification_type: None,
                                    tool_name: None,
                                    subagent: false,
                                    summary: None,
                                    has_background_tasks: false,
                                    has_session_crons: false,
                                    stop_hook_active: false,
                                },
                                replay: false,
                            }),
                            Frame::new(Reply::Agent {
                                id,
                                event: tyba_ptyd::protocol::AgentEvent {
                                    hook_event_name: "Notification".into(),
                                    notification_type: Some("permission_prompt".into()),
                                    tool_name: None,
                                    subagent: false,
                                    summary: Some("resumo sintético".into()),
                                    has_background_tasks: false,
                                    has_session_crons: false,
                                    stop_hook_active: false,
                                },
                                replay: true,
                            }),
                            Frame::with_body(Reply::Output { id }, b"depois".to_vec()),
                        ],
                        Request::Kill { seq, .. } => vec![Frame::new(Reply::Ok { seq })],
                        _ => continue,
                    };
                    for frame in frames {
                        if write_frame(&mut out, &frame).is_err() {
                            return;
                        }
                    }
                }
            });
            Ok((ours, Arc::new(())))
        }
    }

    /// SSH fase 2, blocos 3 e 7: o `Agent` da conexão de dados vai a quem o
    /// ouve — só o deste PTY, com o `replay` —, nunca entra na saída, e a
    /// saída que vem depois dele chega à aba.
    #[test]
    fn an_agent_frame_goes_to_the_sink_and_never_to_the_output() {
        let client =
            DaemonClient::connect_via(Connector::Bridge(Arc::new(AgentDial)), SPAWN_TIMEOUT)
                .unwrap();
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen_by_sink = Arc::clone(&got);
        client.set_agent_sink(Arc::new(move |id, event, replay| {
            seen_by_sink.lock().push((id, event, replay));
        }));
        let id = Uuid::new_v4();
        let (master, child) = client
            .spawn_remote(
                id,
                RemoteSpawn {
                    argv: vec!["/bin/sh".into()],
                    ..Default::default()
                },
                PtySize::default(),
                Sweep::Never,
            )
            .unwrap();
        let mut reader = master.try_clone_reader().unwrap();
        let mut seen = Vec::new();
        let mut buf = [0u8; 64];
        while !seen.ends_with(b"depois") {
            let n = reader.read(&mut buf).unwrap();
            assert!(n > 0, "a aba caiu: {:?}", String::from_utf8_lossy(&seen));
            seen.extend_from_slice(&buf[..n]);
        }
        assert_eq!(seen, b"depois");
        let mut child = child;
        assert!(matches!(child.try_wait(), Ok(None)), "a aba segue viva");
        let got = got.lock();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, id);
        assert_eq!(got[0].1.hook_event_name, "Notification");
        assert!(got[0].2, "replay");
    }

    /// No local, `spawn_remote` não existe.
    #[test]
    fn spawn_remote_is_refused_by_a_local_daemon() {
        let (dir, _kills) = fake_daemon(vec![Script::AnswerKills(true)]);
        let client = DaemonClient::connect(&dir.join("daemon.sock")).unwrap();
        assert!(matches!(
            client.spawn_remote(
                Uuid::new_v4(),
                RemoteSpawn {
                    argv: vec!["/bin/true".into()],
                    ..Default::default()
                },
                PtySize::default(),
                Sweep::Never
            ),
            Err(Failure::Refused(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Prazos do remoto: um `hello` que leva mais que o teto do local (a
    /// latência do SSH) ainda liga.
    #[test]
    fn a_remote_hello_slower_than_the_local_deadline_still_connects() {
        let slow = HELLO_TIMEOUT + Duration::from_millis(500);
        assert!(REMOTE_DEADLINES.hello > slow);
        let (dial, _spawns, _dropped) = pair_dial_with(true, slow);
        let client = DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT)
            .expect("o hello lento do remoto passa");
        assert!(client.is_remote());
    }

    /// O mesmo daemon de mentira pelo caminho local: o pid e o token vão,
    /// como sempre.
    #[test]
    fn a_local_pair_keeps_its_pid_and_pane_token() {
        let dir = std::env::temp_dir().join(format!(
            "tdl-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let socket = dir.join("daemon.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        let (metas, metas_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _lock = &published;
            for stream in published.listener.incoming() {
                let Ok(stream) = stream else { break };
                let metas = metas.clone();
                std::thread::spawn(move || serve_pair(stream, metas, Duration::ZERO));
            }
        });
        let client = DaemonClient::connect(&socket).unwrap();
        assert!(!client.is_remote());
        let mut cmd = true_cmd();
        cmd.env(PANE_TOKEN_ENV, "token-sintetico-de-teste");
        cmd.cwd("/pasta/local");
        let (master, child) = client
            .spawn(Uuid::new_v4(), &cmd, PtySize::default(), Sweep::Never, None)
            .unwrap();
        let (meta, env, cwd) = metas_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(meta.as_deref(), Some("token-sintetico-de-teste"));
        assert!(env.contains(&(PANE_TOKEN_ENV.into(), "token-sintetico-de-teste".into())));
        assert_eq!(cwd.as_deref(), Some("/pasta/local"));
        // A lista do local segue com pid e `meta`.
        let listed = client.list().unwrap();
        assert_eq!(listed[0].pid, Some(FAKE_PID + 1));
        assert!(listed[0].meta.is_some());
        assert_eq!(child.process_id(), Some(FAKE_PID + 1));
        assert_eq!(
            master.process_group_leader(),
            Some((FAKE_PID + 2) as libc::pid_t)
        );
        // O erro do daemon local chega como sempre chegou.
        let err = master.resize(PtySize::default()).unwrap_err().to_string();
        assert_eq!(err, format!("recusado: {SYNTHETIC_KEY}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reabertura do remoto passa pelo conector (nunca por caminho local),
    /// confere o pid só com o `hello` anterior deste cliente, e larga o que
    /// segurava a conexão de controle velha.
    #[test]
    fn a_remote_client_reopens_through_its_connector() {
        let (dial, _metas, dropped) = pair_dial(true);
        let client =
            DaemonClient::connect_via(Connector::Bridge(dial.clone()), SPAWN_TIMEOUT).unwrap();
        client.break_control();
        wait_closed(&client);
        client.list().expect("reabre pela ponte e lista");
        assert_eq!(dial.dials.load(Ordering::SeqCst), 2);
        assert_eq!(dropped.recv_timeout(Duration::from_secs(5)), Ok(0));
    }

    /// Quem ouve a queda (o `RemoteLink`) é avisado a cada queda da conexão
    /// de controle, e na hora se ela já caiu antes de ouvir.
    #[test]
    fn a_dropped_control_connection_is_told_to_who_listens() {
        let (dial, _metas, _dropped) = pair_dial(true);
        let client = DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT).unwrap();
        let (tx, falls) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        client.on_close(Arc::new(move || {
            let _ = tx.lock().send(());
        }));
        assert!(falls.recv_timeout(Duration::from_millis(100)).is_err());
        client.break_control();
        assert_eq!(falls.recv_timeout(Duration::from_secs(5)), Ok(()));

        let (late_tx, late) = std::sync::mpsc::channel();
        let late_tx = Mutex::new(late_tx);
        client.on_close(Arc::new(move || {
            let _ = late_tx.lock().send(());
        }));
        assert_eq!(late.recv_timeout(Duration::from_secs(1)), Ok(()));
        assert_eq!(format!("{:?}", client.daemon_id()), "DaemonId(..)");
    }

    /// O link largado fecha a conexão de controle e o cliente não abre mais
    /// nenhuma; o host esquecido recusa conexão nova sem fechar a aberta.
    #[test]
    fn a_retired_client_opens_nothing_new() {
        let (dial, _metas, _dropped) = pair_dial(true);
        let client =
            DaemonClient::connect_via(Connector::Bridge(dial.clone()), SPAWN_TIMEOUT).unwrap();
        let forgotten = Arc::new(AtomicBool::new(false));
        client.refuse_new_connections(Arc::clone(&forgotten));
        client.list().expect("antes do esquecimento");
        forgotten.store(true, Ordering::SeqCst);
        client.list().expect("a aberta segue");
        assert!(matches!(
            client.spawn_remote(
                Uuid::new_v4(),
                RemoteSpawn {
                    argv: vec!["true".into()],
                    ..Default::default()
                },
                PtySize::default(),
                Sweep::Never
            ),
            Err(Failure::Refused(_))
        ));
        client.break_control();
        wait_closed(&client);
        assert!(client.list().is_err(), "nem reabre");

        let (dial, _metas, _dropped) = pair_dial(true);
        let client =
            DaemonClient::connect_via(Connector::Bridge(dial.clone()), SPAWN_TIMEOUT).unwrap();
        client.close_control();
        wait_closed(&client);
        let err = client.list().unwrap_err();
        assert!(err.contains(RETIRED), "{err}");
        assert_eq!(dial.dials.load(Ordering::SeqCst), 1, "nenhuma conexão nova");
    }

    /// Fechou antes do `hello` (o encaminhamento recusado, o daemon que saiu
    /// ocioso): `Closed`, para quem liga o remoto refazer o `ensure` ou ir
    /// para a ponte. O que segurava a conexão é largado.
    #[test]
    fn a_connection_closed_before_hello_is_told_apart() {
        let (dial, _metas, dropped) = pair_dial(false);
        match DaemonClient::connect_via(Connector::Bridge(dial), SPAWN_TIMEOUT) {
            Err(OpenError::Closed(_)) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(dropped.recv_timeout(Duration::from_secs(5)), Ok(0));
    }

    #[test]
    fn replies_go_to_who_asked() {
        let state = Mutex::new(State::default());
        let (w1, r1) = std::sync::mpsc::channel();
        let (w2, r2) = std::sync::mpsc::channel();
        state.lock().waiters.insert(1, (w1, None));
        state.lock().waiters.insert(2, (w2, None));

        assert_eq!(
            dispatch(
                &state,
                Frame::new(Reply::Error {
                    seq: 2,
                    message: "não".into(),
                }),
            ),
            None
        );
        assert_eq!(dispatch(&state, Frame::new(Reply::Ok { seq: 1 })), None);
        // Resposta que ninguém espera é descartada, sem travar nada.
        assert_eq!(dispatch(&state, Frame::new(Reply::Ok { seq: 0 })), None);

        assert!(matches!(
            r1.try_recv().unwrap().header,
            Reply::Ok { seq: 1 }
        ));
        assert!(matches!(
            r2.try_recv().unwrap().header,
            Reply::Error { seq: 2, .. }
        ));
        assert!(state.lock().waiters.is_empty());
    }

    #[test]
    fn a_spawn_that_answers_after_the_timeout_is_marked_for_kill() {
        let state = Mutex::new(State::default());
        let id = Uuid::new_v4();
        state.lock().late_kill.insert(5, id);
        state.lock().late_kill.insert(6, Uuid::new_v4());

        assert_eq!(
            dispatch(&state, Frame::new(Reply::Spawned { seq: 5, pid: None })),
            Some(id)
        );
        // Recusado tarde: nada nasceu, nada a matar.
        assert_eq!(
            dispatch(
                &state,
                Frame::new(Reply::Error {
                    seq: 6,
                    message: "não".into(),
                }),
            ),
            None
        );
        assert!(state.lock().late_kill.is_empty());
    }

    #[test]
    fn a_dropped_connection_ends_every_wait() {
        let state = Mutex::new(State::default());
        let (waiter, answer) = std::sync::mpsc::channel();
        state.lock().waiters.insert(9, (waiter, None));

        close(&state);

        assert!(state.lock().closed);
        assert!(answer.recv().is_err());
    }

    #[test]
    fn the_reader_hands_a_big_chunk_over_in_pieces() {
        let (data, output) = std::sync::mpsc::channel();
        data.send(b"abcdef".to_vec()).unwrap();
        drop(data);
        let mut reader = reader(output);
        let mut buf = [0u8; 4];
        assert_eq!(reader.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"abcd");
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"ef");
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn wait_blocks_until_the_exit_arrives() {
        let slot = Arc::new(ExitSlot::default());
        let setter = Arc::clone(&slot);
        let waiting = std::thread::spawn(move || slot.wait());
        std::thread::sleep(Duration::from_millis(50));
        setter.set(Some(2));
        // O primeiro código vale: a queda da conexão depois do `Exit` não apaga.
        setter.set(None);
        assert_eq!(waiting.join().unwrap(), Some(2));
        assert_eq!(setter.get(), Some(Some(2)));
    }
}
