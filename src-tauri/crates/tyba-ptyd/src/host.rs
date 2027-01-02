//! Os PTYs que o daemon segura: abre o processo, lê os bytes, guarda um anel
//! dos mais recentes e repassa a quem está ligado. Nada aqui grava em disco
//! (princípio 10): o anel vive e morre na memória do daemon.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SendError, SyncSender, TrySendError};
use std::sync::Arc;

use parking_lot::Mutex;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use uuid::Uuid;

use super::protocol::{AgentEvent, Frame, Opaque, PtyInfo, Reply, Sweep};
use crate::process_group::kill_process_group;
use crate::session_kill::{self, Leader};

/// Quanto da saída recente fica para quem religar. A tela e o histórico de
/// 1000 linhas do app cabem com folga.
pub const RING_BYTES: usize = 1024 * 1024;
const READ_BUF: usize = 8 * 1024;
const REAP_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// Quanto a leitura de um PTY que encheu o anel espera pelo primeiro
/// `attach` de um app (ver [`wait_first_attach`]). Entre o `Spawned` e a
/// chegada do `Attach` o app abre a conexão de dados (conecta e faz o
/// `hello`, que tem até 2 s no local e até 20 s no remoto, pelo SSH) e manda
/// o pedido. O relógio daqui só começa quando o anel enche, não no `Spawn`:
/// o prazo dá folga a esse caminho, sem garantir que o cobre. Vencido, vale
/// o de antes: o anel transborda e o `attach` informa o `lost`.
const FIRST_ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
const FIRST_ATTACH_POLL: std::time::Duration = std::time::Duration::from_millis(5);
/// De quanto em quanto a entrega a uma fila cheia tenta de novo e confere se
/// o PTY foi morto ([`deliver`]).
const DELIVER_POLL: std::time::Duration = std::time::Duration::from_millis(2);
/// Quanto a fila cheia de um assinante pode ficar sem abrir uma vaga, com o
/// PTY já morto, até ele ser dado como travado ([`deliver`]). Quem lê abre
/// vaga em milissegundos, até atrasado; meio segundo parado (250 voltas de
/// [`DELIVER_POLL`]) é de quem não lê, com folga para uma pausa do leitor
/// sob carga. É também o que um assinante travado soma ao `kill` no macOS,
/// uma décima parte do prazo em que o cliente desiste dele.
const DELIVER_STALL: std::time::Duration = std::time::Duration::from_millis(500);
/// De quanto em quanto o `Exit` tenta de novo as filas cheias
/// ([`send_exit`]).
const EXIT_RETRY: std::time::Duration = std::time::Duration::from_millis(50);
/// Escritas na fila de um PTY. A conexão é uma só para todas as abas: um
/// PTY que não lê a entrada não pode travar a escrita (nem o kill) das outras.
const INPUT_QUEUE: usize = 256;
/// Teto de taxa do `AgentEvent` por PTY (SSH fase 2, bloco 3): até
/// [`AGENT_BURST`] eventos entregues por janela fixa de [`AGENT_WINDOW`]; o
/// resto da janela só troca o último estado, que sai uma vez no fim dela
/// (coalescência: nada de fila, e o estado final chega a quem está ligado).
/// O que o app faz com o evento é status, notificação e Inbox — só o último
/// importa. 8 por segundo cobre a rajada de um turno normal (prompt,
/// ferramentas em paralelo, `Notification`, `Stop`) sem atrasar nada. Um
/// hook descontrolado custa cerca de 8 quadros por segundo contínuos a cada
/// app ligado, com um pico de até uns 16 num intervalo de 1 s que pegue a
/// virada da janela (8 no fim de uma, 8 no começo da seguinte).
pub const AGENT_BURST: u32 = 8;
pub const AGENT_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
/// De quanto em quanto se tenta de novo entregar o último estado a um
/// assinante cuja fila estava cheia.
const AGENT_RETRY: std::time::Duration = std::time::Duration::from_millis(50);
/// Quantos ancestrais a busca da sessão do evento sobe no `/proc` antes de
/// desistir: shell → claude → `sh -c` do hook → hook cabe com folga.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const AGENT_TREE_DEPTH: usize = 64;
/// Teto de taxa do `Relay` por PTY (CLI remota), no estilo do
/// [`AGENT_BURST`]: até [`RELAY_BURST`] pedidos por janela fixa de
/// [`RELAY_WINDOW`]. Acima disso, recusa na hora — sem fila: o `tyba`
/// dentro do PTY é um processo esperando, e um laço dele não pode encher o
/// TYBA de pedidos.
pub const RELAY_BURST: u32 = 8;
pub const RELAY_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
/// `Relay` em voo (perguntado ao TYBA, sem resposta) por PTY.
pub const MAX_RELAY_IN_FLIGHT_PER_PTY: usize = 4;
/// `Relay` em voo no daemon inteiro.
pub const MAX_RELAY_IN_FLIGHT: usize = 32;
/// A recusa de quem pediu além dos tetos.
pub const RELAY_BUSY: &str = "TYBA is busy with other commands from this session; try again";
pub const RELAY_NO_VIEWER: &str = "no TYBA is showing this session";
pub const RELAY_OLD_VIEWER: &str =
    "the TYBA showing this session is too old for the remote CLI (update it)";
pub const RELAY_UNKNOWN: &str = "this session is not linked to a TYBA (reopen it)";
pub const RELAY_TIMEOUT: &str = "TYBA did not answer in time";
pub const RELAY_GONE: &str = "the TYBA showing this session disconnected";
pub const RELAY_ENDED: &str = "the session ended";
/// De quanto em quanto o `Relay` em espera confere se o `_cli` ainda está
/// lá e se o PTY ainda vive: um `_cli` morto (Ctrl-C, `timeout`) ou um PTY
/// que saiu soltam a vaga em voo em vez de segurá-la até o prazo.
const RELAY_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Quem recebe a saída: a fila de saída de uma conexão, com teto em quadros
/// (cheia, `send` espera e `try_send` devolve `Full`) e em bytes à espera
/// (passou, a conexão cai: `cut` a derruba e o quadro é recusado como se a
/// fila tivesse fechado). Só o teto de quadros deixaria uma conexão que não
/// lê acumular 1024 anéis de 1 MiB ou snapshots de 4 MiB.
#[derive(Clone)]
pub struct Outbox {
    tx: SyncSender<Frame<Reply>>,
    queued: Arc<AtomicUsize>,
    max_bytes: usize,
    cut: Arc<dyn Fn() + Send + Sync>,
}

/// O que um quadro conta na fila: o corpo e uma folga pelo cabeçalho.
pub fn queued_bytes(frame: &Frame<Reply>) -> usize {
    frame.body.len() + 256
}

// `send`/`try_send` devolvem o quadro no erro, como os do `SyncSender`.
#[allow(clippy::result_large_err)]
impl Outbox {
    /// `queued` é o contador de bytes à espera: quem tira da fila desconta
    /// ([`queued_bytes`]).
    pub fn new(
        tx: SyncSender<Frame<Reply>>,
        queued: Arc<AtomicUsize>,
        max_bytes: usize,
        cut: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Outbox {
            tx,
            queued,
            max_bytes,
            cut,
        }
    }

    /// Reserva os bytes do quadro; passou do teto, derruba a conexão.
    fn reserve(&self, cost: usize) -> bool {
        let before = self.queued.fetch_add(cost, Ordering::SeqCst);
        if before.saturating_add(cost) > self.max_bytes {
            self.queued.fetch_sub(cost, Ordering::SeqCst);
            (self.cut)();
            return false;
        }
        true
    }

    pub fn send(&self, frame: Frame<Reply>) -> Result<(), SendError<Frame<Reply>>> {
        let cost = queued_bytes(&frame);
        if !self.reserve(cost) {
            return Err(SendError(frame));
        }
        self.tx.send(frame).inspect_err(|_| {
            self.queued.fetch_sub(cost, Ordering::SeqCst);
        })
    }

    /// Derruba a conexão (quem não dá conta da fila: o aviso do registro
    /// que não coube, S2b-2).
    pub fn cut(&self) {
        (self.cut)();
    }

    pub fn try_send(&self, frame: Frame<Reply>) -> Result<(), TrySendError<Frame<Reply>>> {
        let cost = queued_bytes(&frame);
        if !self.reserve(cost) {
            return Err(TrySendError::Disconnected(frame));
        }
        self.tx.try_send(frame).inspect_err(|_| {
            self.queued.fetch_sub(cost, Ordering::SeqCst);
        })
    }
}

struct Output {
    ring: VecDeque<u8>,
    /// O anel já descartou bytes do começo: o primeiro pedaço pode ser meia
    /// sequência de escape.
    trimmed: bool,
    subscribers: HashMap<u64, Subscriber>,
    exited: Option<Option<i32>>,
    /// Bytes que o PTY já escreveu desde que nasceu: a posição do fim do anel.
    written: u64,
    /// Um app já se ligou (o `Observe` não conta): daí em diante o anel pode
    /// transbordar com o app fechado. Antes, a leitura espera por ele
    /// ([`wait_first_attach`]).
    app_attached_once: bool,
    /// Até onde (em `written`) a saída já foi entregue a quem desligou (D4):
    /// o app que volta reprocessa isso sem gravar nem avisar de novo.
    seen: u64,
    /// O estado do agente (v8), sob o mesmo lock que os assinantes: o
    /// `attach` lê o último e se liga sem perder nem repetir um evento.
    agent: AgentState,
}

/// O último `AgentEvent` deste PTY e o teto de taxa dele. Sem fila: só o
/// último (decisão 7).
#[derive(Default)]
struct AgentState {
    last: Option<AgentEvent>,
    /// Começo da janela de [`AGENT_WINDOW`] e quantos saíram nela.
    window: Option<std::time::Instant>,
    sent: u32,
    /// O `last` foi coalescido: ainda não saiu para quem está ligado.
    undelivered: bool,
    /// Já há quem o entregue no fim da janela.
    flushing: bool,
    /// Já há quem tente de novo os assinantes com `agent_due`.
    retrying: bool,
}

/// Quem está ligado: a fila e até onde (em `written`) ela já recebeu. O lock
/// do `delivered` cobre cada tentativa de envio: quem desliga lê a posição
/// exata do último pedaço que entrou na fila.
struct Subscriber {
    outbox: Outbox,
    delivered: Arc<Mutex<Delivery>>,
    /// A fila estava cheia quando o último estado do agente saiu: ele é
    /// devido a esta conexão (com o `replay` que teria). Sem bloquear o PTY,
    /// [`retry_agent`] tenta de novo até a fila ter vaga.
    agent_due: Option<bool>,
    /// Ligado pelo `Observe` (só leitura): ao sair, não mexe no
    /// [`Output::seen`], nem no `Detach` nem na queda (T8).
    observe: bool,
    /// Ligado com `Attach { relay: true }`: responde à CLI remota. O
    /// `Observe` nunca.
    relay: bool,
    /// A ordem do `attach` no daemon: o `Relay` vai ao maior.
    order: u64,
}

/// Até onde a fila recebeu e se ela ainda recebe. Fechada pelo
/// [`unsubscribe`] sob o mesmo lock em que lê `pos`: o `pump` que pegou o
/// assinante antes do desligamento e só chega ao envio depois não põe mais
/// nada na fila — senão o pedaço iria ao app sem contar como visto, e o
/// próximo app o reprocessaria (bloco duplicado).
struct Delivery {
    pos: u64,
    open: bool,
    /// Dado como travado depois do kill ([`DELIVER_STALL`]): daí em diante
    /// todo `Output` é descartado para ele, sem esperar e sem buraco no meio.
    stalled: bool,
}

/// Um assinante que ainda não recebeu o pedaço em curso.
struct Pending {
    conn: u64,
    outbox: Outbox,
    delivered: Arc<Mutex<Delivery>>,
    frame: Option<Frame<Reply>>,
    /// Desde quando a fila está cheia com o PTY já morto.
    full_since: Option<std::time::Instant>,
}

/// Entrega o pedaço que acaba em `end` a cada assinante cuja fila ainda
/// recebe, esperando vaga. Devolve as conexões cuja fila caiu: quem chama
/// desliga esses assinantes.
///
/// PTY vivo: contrapressão, a entrega espera a vaga de cada um e nada se
/// perde. PTY morto (`killed`): quem lê segue recebendo tudo; a fila que
/// fica [`DELIVER_STALL`] sem abrir uma vaga é de quem não lê, e esse
/// assinante passa a ter todo `Output` descartado (o pedaço em curso e os
/// seguintes, na hora). Sem isso, no macOS, o `wait` do [`kill_tree`] (que
/// só volta com a saída pendente do terminal lida) ficaria preso atrás de um
/// assinante que não lê.
///
/// A espera é em voltas de [`DELIVER_POLL`] sobre todos os pendentes, e não
/// num `send` que bloqueia um por vez: enxerga o `killed`, e o prazo de
/// vários travados corre junto em vez de se somar.
fn deliver(
    id: Uuid,
    chunk: &[u8],
    end: u64,
    subscribers: Vec<(u64, Outbox, Arc<Mutex<Delivery>>)>,
    killed: &AtomicBool,
) -> Vec<u64> {
    let mut pending: Vec<Pending> = subscribers
        .into_iter()
        .map(|(conn, outbox, delivered)| Pending {
            conn,
            outbox,
            delivered,
            frame: Some(Frame::with_body(Reply::Output { id }, chunk.to_vec())),
            full_since: None,
        })
        .collect();
    let mut gone = Vec::new();
    loop {
        let killed = killed.load(Ordering::SeqCst);
        pending.retain_mut(|sub| {
            let mut delivery = sub.delivered.lock();
            let Some(frame) = sub.frame.take() else {
                return false;
            };
            if !delivery.open || delivery.stalled {
                return false;
            }
            match sub.outbox.try_send(frame) {
                Ok(()) => {
                    delivery.pos = end;
                    false
                }
                Err(TrySendError::Disconnected(_)) => {
                    gone.push(sub.conn);
                    false
                }
                Err(TrySendError::Full(back)) => {
                    if killed {
                        let since = *sub.full_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= DELIVER_STALL {
                            delivery.stalled = true;
                            return false;
                        }
                    }
                    sub.frame = Some(back);
                    true
                }
            }
        });
        if pending.is_empty() {
            return gone;
        }
        std::thread::sleep(DELIVER_POLL);
    }
}

/// Fecha a entrega e diz até onde ela foi: daqui em diante nada mais entra.
fn close_delivery(delivery: &Mutex<Delivery>) -> u64 {
    let mut delivery = delivery.lock();
    delivery.open = false;
    delivery.pos
}

/// O filho e se ele já foi colhido, sob o MESMO lock: depois da colheita o
/// pid pode ser de outro processo, e matar por ele mataria um estranho.
struct ChildSlot {
    child: Box<dyn Child + Send + Sync>,
    reaped: bool,
}

struct Pty {
    master: Mutex<Box<dyn MasterPty + Send>>,
    /// A fila de entrada; quem escreve no PTY é a thread de [`feed`].
    input: SyncSender<Vec<u8>>,
    child: Mutex<ChildSlot>,
    pid: Option<u32>,
    size: Mutex<(u16, u16)>,
    output: Mutex<Output>,
    /// O metadado do app (D5): só em memória, só de volta pelo `list`.
    meta: Option<Opaque>,
    sweep: Sweep,
    /// O nome da aba no app (decisão 13 do R2), já conferido; o `Label`
    /// troca.
    label: Mutex<Option<String>>,
    /// `Some` no shell reserva à espera ([`crate::protocol::RESERVE_ENV`]): o
    /// pid do app que o criou. O primeiro `Label` (a entrega) o solta.
    reserve: Mutex<Option<u32>>,
    /// A sessão POSIX que o líder abriu, quando o `sweep` pede varredura.
    /// Enquanto o líder não é colhido (`ChildSlot::reaped`), o número dele —
    /// que é o SID — não volta para processo nenhum. Por isso, com `sid`, a
    /// saída natural NÃO colhe: o líder segue zumbi até o kill, que ainda
    /// varre a sessão (como o app faz sem daemon).
    sid: Option<u32>,
    /// Quando o líder nasceu (`/proc/<pid>/stat`, campo 22), lido no spawn:
    /// a busca da sessão de um `AgentEvent` só aceita o líder com este mesmo
    /// começo, nunca um pid reciclado. `None` fora do Linux ou sem leitura —
    /// e aí nenhum evento é deste PTY.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    started: Option<u64>,
    /// O token da CLI remota (só com `Spawn { relay: true }`): só em
    /// memória, nunca no `PtyInfo`, no `meta`, no `List` nem em log.
    relay: Option<RelayGate>,
    /// O kill começou. Fora do lock do filho: no macOS o `wait` do
    /// [`kill_tree`] só volta depois de a saída pendente do terminal ser
    /// lida, e quem lê ([`wait_first_attach`]) não pode esperar esse lock.
    killed: AtomicBool,
}

/// O token de um PTY com relay e a janela do teto de taxa dele.
struct RelayGate {
    token: [u8; crate::relay::TOKEN_BYTES],
    /// Começo da janela de [`RELAY_WINDOW`] e quantos entraram nela.
    rate: Mutex<(Option<std::time::Instant>, u32)>,
}

impl RelayGate {
    /// Conta um pedido na janela; `false` acima de [`RELAY_BURST`].
    fn admit(&self, now: std::time::Instant) -> bool {
        let mut rate = self.rate.lock();
        match rate.0 {
            Some(start) if now.duration_since(start) < RELAY_WINDOW => {}
            _ => *rate = (Some(now), 0),
        }
        if rate.1 >= RELAY_BURST {
            return false;
        }
        rate.1 += 1;
        true
    }
}

/// O que o TYBA respondeu a um `Relay`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayAnswer {
    pub code: i32,
    pub stderr: String,
    pub stdout: Vec<u8>,
}

type RelayResult = Result<RelayAnswer, String>;

/// Um `RelayAsk` sem resposta: de qual PTY, a qual conexão foi e quem
/// espera (o `Relay` na conexão do `_cli`).
struct PendingRelay {
    pty: Uuid,
    conn: u64,
    done: SyncSender<RelayResult>,
}

impl Pty {
    fn exit_sweep(&self) -> Option<u32> {
        self.sid.filter(|_| self.sweep == Sweep::OnKillAndExit)
    }
}

pub struct Host {
    ptys: Mutex<HashMap<Uuid, Arc<Pty>>>,
    /// Os `RelayAsk` em voo (`rid` → quem espera). Lock depois do da saída
    /// de um PTY, nunca antes.
    relays: Mutex<HashMap<String, PendingRelay>>,
    /// A ordem dos `attach`: o `Relay` vai a quem se ligou por último.
    attach_order: AtomicU64,
    /// O pid de cada conexão que fez o `hello`: a última de um app que sai
    /// leva junto o shell reserva dele ([`Host::drop_connection`]).
    peers: Mutex<HashMap<u64, u32>>,
    /// [`FIRST_ATTACH_WAIT`]; só os testes trocam.
    first_attach_wait: std::time::Duration,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            ptys: Mutex::default(),
            relays: Mutex::default(),
            attach_order: AtomicU64::default(),
            peers: Mutex::default(),
            first_attach_wait: FIRST_ATTACH_WAIT,
        }
    }
}

/// Por que um `spawn` não deu certo.
#[derive(Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// Nada foi criado: quem pediu pode subir o processo em outro lugar.
    Refused(String),
    /// O daemon tem (ou teve, e já matou) um processo com este id: subir de
    /// novo rodaria o comando duas vezes.
    Aborted(String),
}

pub struct SpawnSpec {
    pub id: Uuid,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub meta: Option<Opaque>,
    pub sweep: Sweep,
    pub label: Option<String>,
    /// CLI remota: gera o token e o põe em `TYBA_RELAY_TOKEN` no filho.
    pub relay: bool,
    /// O pid de quem pediu (o do kernel): dono do shell reserva até a entrega.
    pub creator: u32,
}

pub(crate) fn not_found(id: Uuid) -> String {
    format!("pty {id} não existe")
}

impl Host {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(&self, spec: SpawnSpec) -> Result<Option<u32>, SpawnError> {
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(SpawnError::Refused("spawn sem comando".into()));
        };
        // Outro processo segura este id: não é recusa limpa — quem pediu não
        // pode subir o mesmo comando em outro lugar achando que nada existe.
        if self.ptys.lock().contains_key(&spec.id) {
            return Err(SpawnError::Aborted(format!("pty {} já existe", spec.id)));
        }
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        // O env é o que o app mandou, inteiro. O do daemon não vaza. O
        // `TYBA_RELAY_TOKEN` só vem daqui: um herdado (de uma sessão de fora)
        // não passa.
        cmd.env_clear();
        for (k, v) in &spec.env {
            if k != crate::relay::TOKEN_ENV {
                cmd.env(k, v);
            }
        }
        let reserve = spec
            .env
            .iter()
            .any(|(k, _)| k == crate::protocol::RESERVE_ENV)
            .then_some(spec.creator);
        let relay = if spec.relay {
            let token = crate::relay::new_token()
                .map_err(|e| SpawnError::Refused(format!("token da CLI remota: {e}")))?;
            cmd.env(crate::relay::TOKEN_ENV, crate::relay::hex(&token));
            Some(token)
        } else {
            None
        };
        if let Some(cwd) = &spec.cwd {
            cmd.cwd(cwd);
        }
        let size = PtySize {
            rows: spec.rows,
            cols: spec.cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = portable_pty::native_pty_system()
            .openpty(size)
            .map_err(|e| SpawnError::Refused(e.to_string()))?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| SpawnError::Refused(e.to_string()))?;
        drop(pair.slave);
        self.adopt(
            spec.id,
            pair.master,
            child,
            spec.cols,
            spec.rows,
            spec.meta,
            spec.sweep,
            crate::protocol::clean_label(spec.label),
            reserve,
            relay,
        )
    }

    /// O processo já existe daqui em diante: toda falha mata o grupo inteiro
    /// (e colhe) ANTES de responder, e a resposta é `Aborted` — nunca uma
    /// recusa que deixaria o app subir o mesmo comando de novo.
    #[allow(clippy::too_many_arguments)]
    fn adopt(
        &self,
        id: Uuid,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        cols: u16,
        rows: u16,
        meta: Option<Opaque>,
        sweep: Sweep,
        label: Option<String>,
        reserve: Option<u32>,
        relay: Option<[u8; crate::relay::TOKEN_BYTES]>,
    ) -> Result<Option<u32>, SpawnError> {
        let pid = child.process_id();
        let sid = pid
            .filter(|_| sweep != Sweep::Never)
            .and_then(session_kill::session_of_leader);
        let mut slot = ChildSlot {
            child,
            reaped: false,
        };
        let handles = master.try_clone_reader().and_then(|reader| {
            let writer = master.take_writer()?;
            Ok((reader, writer))
        });
        let (reader, writer) = match handles {
            Ok(handles) => handles,
            Err(e) => {
                abort(pid, &mut slot);
                return Err(SpawnError::Aborted(e.to_string()));
            }
        };
        let (input, queue) = std::sync::mpsc::sync_channel::<Vec<u8>>(INPUT_QUEUE);
        let pty = Arc::new(Pty {
            master: Mutex::new(master),
            input,
            child: Mutex::new(slot),
            pid,
            size: Mutex::new((cols, rows)),
            output: Mutex::new(Output {
                ring: VecDeque::new(),
                trimmed: false,
                subscribers: HashMap::new(),
                exited: None,
                written: 0,
                app_attached_once: false,
                seen: 0,
                agent: AgentState::default(),
            }),
            meta,
            sweep,
            label: Mutex::new(label),
            reserve: Mutex::new(reserve),
            sid,
            started: pid.and_then(leader_started),
            relay: relay.map(|token| RelayGate {
                token,
                rate: Mutex::new((None, 0)),
            }),
            killed: AtomicBool::new(false),
        });
        {
            let mut ptys = self.ptys.lock();
            if ptys.contains_key(&id) {
                drop(ptys);
                abort(pid, &mut pty.child.lock());
                return Err(SpawnError::Aborted(format!("pty {id} já existe")));
            }
            ptys.insert(id, Arc::clone(&pty));
        }
        let pumped = Arc::clone(&pty);
        let first_attach_wait = self.first_attach_wait;
        let spawned = std::thread::Builder::new()
            .name(format!("daemon-in-{id}"))
            .spawn(move || feed(writer, queue))
            .and_then(|_| {
                std::thread::Builder::new()
                    .name(format!("daemon-pty-{id}"))
                    .spawn(move || pump(id, &pumped, reader, first_attach_wait))
            });
        if let Err(e) = spawned {
            self.ptys.lock().remove(&id);
            abort(pid, &mut pty.child.lock());
            return Err(SpawnError::Aborted(format!("thread do pty: {e}")));
        }
        if pty.exit_sweep().is_some() {
            watch_leader_exit(id, pty);
        }
        Ok(pid)
    }

    fn get(&self, id: Uuid) -> Result<Arc<Pty>, String> {
        self.ptys
            .lock()
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found(id))
    }

    /// Põe na fila e volta logo: quem trava é a thread de entrada do PTY,
    /// nunca a conexão.
    pub fn write(&self, id: Uuid, data: &[u8]) -> Result<(), String> {
        let pty = self.get(id)?;
        pty.input.try_send(data.to_vec()).map_err(|e| match e {
            TrySendError::Full(_) => format!("pty {id} não está lendo a entrada"),
            TrySendError::Disconnected(_) => format!("pty {id} fechou a entrada"),
        })
    }

    /// Troca o nome da aba (v7). Fora do formato, apaga: o nome velho já não
    /// é o da aba. O shell reserva que ganha nome virou sessão.
    pub fn set_label(&self, id: Uuid, label: Option<String>) -> Result<(), String> {
        // Sob a trava da tabela: ou a entrega vem antes de
        // [`Self::kill_reserves_left_by`], ou não acha mais o PTY.
        let ptys = self.ptys.lock();
        let pty = ptys.get(&id).ok_or_else(|| not_found(id))?;
        *pty.label.lock() = crate::protocol::clean_label(label);
        *pty.reserve.lock() = None;
        Ok(())
    }

    /// `false`: `id` é um shell reserva ainda não entregue, e `peer` não é o
    /// app que o criou. Para `peer`, ele não existe.
    pub fn reachable(&self, id: Uuid, peer: u32) -> bool {
        self.ptys
            .lock()
            .get(&id)
            .is_none_or(|pty| pty.reserve.lock().is_none_or(|creator| creator == peer))
    }

    /// A conexão `conn` é do processo `pid`.
    pub fn connected(&self, conn: u64, pid: u32) {
        self.peers.lock().insert(conn, pid);
    }

    pub fn resize(&self, id: Uuid, cols: u16, rows: u16) -> Result<(), String> {
        let pty = self.get(id)?;
        pty.master
            .lock()
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
        *pty.size.lock() = (cols, rows);
        Ok(())
    }

    /// Mata o grupo inteiro (princípio 9) e esquece o PTY. Quem estava ligado
    /// ainda recebe o `Exit` quando a leitura fechar.
    pub fn kill(&self, id: Uuid) -> Result<(), String> {
        let pty = self.ptys.lock().remove(&id).ok_or_else(|| not_found(id))?;
        kill_tree(&pty);
        self.fail_relays_with(RELAY_ENDED, |p| p.pty == id);
        Ok(())
    }

    /// Todos, para o "Encerrar todas as sessões".
    pub fn kill_all(&self) {
        let all: Vec<_> = self.ptys.lock().drain().map(|(_, pty)| pty).collect();
        for pty in all {
            kill_tree(&pty);
        }
        self.fail_relays_with(RELAY_ENDED, |_| true);
    }

    /// O shell reserva à espera fica de fora, vivo ou morto: ainda não é
    /// sessão de ninguém.
    pub fn list(&self) -> Vec<PtyInfo> {
        let mut out: Vec<PtyInfo> = self
            .ptys
            .lock()
            .iter()
            .filter(|(_, pty)| pty.reserve.lock().is_none())
            .map(|(id, pty)| {
                let (cols, rows) = *pty.size.lock();
                let output = pty.output.lock();
                PtyInfo {
                    id: *id,
                    pid: pty.pid,
                    cols,
                    rows,
                    exited: output.exited,
                    meta: pty.meta.clone(),
                    sweep: pty.sweep,
                    attached: !output.subscribers.is_empty(),
                    label: pty.label.lock().clone(),
                }
            })
            .collect();
        out.sort_by_key(|info| info.id);
        out
    }

    /// Liga `outbox` à saída de `id`. A resposta `Attached` (com o anel) entra
    /// na fila ANTES de qualquer `Output` novo: as duas coisas acontecem sob o
    /// mesmo lock que a leitura usa para repassar. `observe`: só leitura
    /// (ver [`Subscriber::observe`]).
    pub fn attach(
        &self,
        id: Uuid,
        seq: u64,
        conn: u64,
        outbox: &Outbox,
        observe: bool,
    ) -> Result<(), String> {
        self.subscribe(id, seq, conn, outbox, observe, false)
    }

    /// O `attach` de quem responde à CLI remota (`Attach { relay: true }`).
    pub fn attach_relay(
        &self,
        id: Uuid,
        seq: u64,
        conn: u64,
        outbox: &Outbox,
    ) -> Result<(), String> {
        self.subscribe(id, seq, conn, outbox, false, true)
    }

    fn subscribe(
        &self,
        id: Uuid,
        seq: u64,
        conn: u64,
        outbox: &Outbox,
        observe: bool,
        relay: bool,
    ) -> Result<(), String> {
        let pty = self.get(id)?;
        let mut output = pty.output.lock();
        let ring = ring_from_line_start(&output.ring, output.trimmed);
        let seen = seen_in(&output, ring.len());
        let lost = lost_before(&output, ring.len());
        let start = output.written.saturating_sub(ring.len() as u64);
        let reply = Frame::with_body(
            Reply::Attached {
                seq,
                id,
                exited: output.exited,
                seen,
                lost,
                start: Some(start),
            },
            ring,
        );
        // `try_send`: esperar aqui seguraria o lock da saída, e com ele a
        // leitura deste PTY para todo mundo, por causa de um cliente lento.
        outbox
            .try_send(reply)
            .map_err(|_| "conexão lenta ou fechada".to_string())?;
        if output.exited.is_none() {
            // O último estado do agente (decisão 7), logo depois do anel,
            // como `replay`. Com um coalescido pendente, não: o fim da
            // janela o entrega a todos, este incluído (senão chegaria duas
            // vezes).
            let mut agent_due = None;
            if !output.agent.undelivered {
                if let Some(event) = output.agent.last.clone() {
                    let frame = Frame::new(Reply::Agent {
                        id,
                        event,
                        replay: true,
                    });
                    if let Err(TrySendError::Full(_)) = outbox.try_send(frame) {
                        agent_due = Some(true);
                    }
                }
            }
            let delivered = Arc::new(Mutex::new(Delivery {
                pos: output.written,
                open: true,
                stalled: false,
            }));
            output.app_attached_once |= !observe;
            output.subscribers.insert(
                conn,
                Subscriber {
                    outbox: outbox.clone(),
                    delivered,
                    agent_due,
                    observe,
                    relay: relay && !observe,
                    order: self.attach_order.fetch_add(1, Ordering::SeqCst),
                },
            );
            if agent_due.is_some() {
                ensure_agent_retry(&mut output, id, &pty);
            }
        }
        Ok(())
    }

    /// Desliga `conn` da saída de `id`. Conta como visto (ver
    /// [`Output::seen`]) até onde o app disse que processou (`processed`, o
    /// ⌘Q) ou, sem isso, o que já foi para a fila dela.
    pub fn detach(&self, id: Uuid, conn: u64, processed: Option<u64>) {
        if let Ok(pty) = self.get(id) {
            unsubscribe(&pty, conn, processed);
        }
        self.fail_relays(|p| p.conn == conn && p.pty == id);
    }

    /// A conexão caiu: sai de todo PTY em que estava ligada. O que a fila
    /// dela levou conta como visto, como no `detach` — um app que caiu pode
    /// não ter processado o fim (D6). A ligação do `Observe` não conta (T8).
    pub fn drop_connection(&self, conn: u64) {
        let all: Vec<_> = self.ptys.lock().values().cloned().collect();
        for pty in all {
            unsubscribe(&pty, conn, None);
        }
        // Depois de desligar: um `Relay` que escolheu esta conexão já pôs o
        // `rid` no mapa (sob o lock da saída) e falha aqui; um que vem
        // depois não a acha mais.
        self.fail_relays(|p| p.conn == conn);
        self.kill_reserves_left_by(conn);
    }

    /// Era a última conexão do app: o shell reserva dele não vai ser entregue
    /// a ninguém, e morre aqui.
    fn kill_reserves_left_by(&self, conn: u64) {
        let gone = {
            let mut peers = self.peers.lock();
            let Some(pid) = peers.remove(&conn) else {
                return;
            };
            if peers.values().any(|p| *p == pid) {
                return;
            }
            pid
        };
        // Conferida e tirada da tabela sob a mesma trava: a que acabou de ser
        // entregue não entra.
        let left: Vec<(Uuid, Arc<Pty>)> = {
            let mut ptys = self.ptys.lock();
            let ids: Vec<Uuid> = ptys
                .iter()
                .filter(|(_, pty)| *pty.reserve.lock() == Some(gone))
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| Some((id, ptys.remove(&id)?)))
                .collect()
        };
        for (id, pty) in left {
            kill_tree(&pty);
            self.fail_relays_with(RELAY_ENDED, |p| p.pty == id);
        }
    }

    /// Grupo em primeiro plano do terminal e se o terminal ecoa a linha.
    pub fn query(&self, id: Uuid) -> Result<(Option<u32>, Option<bool>), String> {
        let pty = self.get(id)?;
        let master = pty.master.lock();
        let foreground = master
            .process_group_leader()
            .and_then(|g| u32::try_from(g).ok());
        let echo = master.as_raw_fd().and_then(|fd| {
            let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: o fd é o master deste pty, vivo enquanto o lock acima
            // segura o `MasterPty`.
            if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
                return None;
            }
            let termios = unsafe { termios.assume_init() };
            Some(termios.c_lflag & libc::ECHO != 0)
        });
        Ok((foreground, echo))
    }

    pub fn is_empty(&self) -> bool {
        self.ptys.lock().is_empty()
    }

    /// Falha na hora os `RelayAsk` em voo que `which` escolhe (o app que
    /// os recebeu se desligou).
    fn fail_relays(&self, which: impl Fn(&PendingRelay) -> bool) {
        self.fail_relays_with(RELAY_GONE, which);
    }

    fn fail_relays_with(&self, message: &str, which: impl Fn(&PendingRelay) -> bool) {
        let mut relays = self.relays.lock();
        let gone: Vec<String> = relays
            .iter()
            .filter(|(_, p)| which(p))
            .map(|(rid, _)| rid.clone())
            .collect();
        for rid in gone {
            if let Some(p) = relays.remove(&rid) {
                let _ = p.done.try_send(Err(message.into()));
            }
        }
    }

    /// O PTY dono de `token`: compara com todos, em tempo constante.
    fn relay_owner(&self, token: &str) -> Option<(Uuid, Arc<Pty>)> {
        let token = crate::relay::parse_token(token)?;
        let mut found = None;
        for (id, pty) in self.ptys.lock().iter() {
            if let Some(gate) = &pty.relay {
                if crate::relay::ct_eq(&gate.token, &token) && found.is_none() {
                    found = Some((*id, Arc::clone(pty)));
                }
            }
        }
        found
    }

    /// Um `Relay` do `tyba` dentro de um PTY (`peer`: o pid do kernel).
    /// Pergunta ao app que se ligou por último com `relay` e espera a
    /// resposta até [`crate::relay::RELAY_DEADLINE`]. `Err` é a mensagem
    /// para o `_cli` (nunca com o token nem o `argv`). `caller_alive`: o
    /// `_cli` ainda espera (o socket dele não fechou); conferido a cada
    /// [`RELAY_POLL`], com o PTY vivo, para soltar a vaga em voo cedo.
    pub fn relay(
        &self,
        peer: Option<u32>,
        token: &str,
        argv: Vec<String>,
        caller_alive: &dyn Fn() -> bool,
    ) -> Result<RelayAnswer, String> {
        self.relay_within(
            peer,
            token,
            argv,
            crate::relay::RELAY_DEADLINE,
            caller_alive,
        )
    }

    fn relay_within(
        &self,
        peer: Option<u32>,
        token: &str,
        argv: Vec<String>,
        deadline: std::time::Duration,
        caller_alive: &dyn Fn() -> bool,
    ) -> Result<RelayAnswer, String> {
        crate::protocol::check_relay_argv(&argv)?;
        let (id, pty) = self.relay_owner(token).ok_or(RELAY_UNKNOWN)?;
        // Defesa em profundidade (Linux): o processo que conectou é da
        // árvore deste PTY. Fora do Linux, só o token.
        #[cfg(target_os = "linux")]
        {
            let peer = peer.ok_or(RELAY_UNKNOWN)?;
            let leaders: HashMap<u32, (Uuid, u64)> = pty
                .pid
                .zip(pty.started)
                .map(|(pid, started)| (pid, (id, started)))
                .into_iter()
                .collect();
            if owner_of(peer, &leaders, proc_stat) != Some(id) {
                return Err(RELAY_UNKNOWN.into());
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = peer;
        let gate = pty.relay.as_ref().ok_or(RELAY_UNKNOWN)?;
        if !gate.admit(std::time::Instant::now()) {
            return Err(RELAY_BUSY.into());
        }
        let rid = crate::relay::new_rid().map_err(|_| RELAY_BUSY.to_string())?;
        let (done, wait) = std::sync::mpsc::sync_channel::<RelayResult>(1);
        {
            // Sob o lock da saída: quem se desliga sai dos assinantes sob
            // ele, e só depois falha os `rid` dele ([`Host::drop_connection`]).
            let output = pty.output.lock();
            if output.exited.is_some() {
                return Err(RELAY_NO_VIEWER.into());
            }
            let Some((conn, outbox)) = output
                .subscribers
                .iter()
                .filter(|(_, s)| s.relay)
                .max_by_key(|(_, s)| s.order)
                .map(|(conn, s)| (*conn, s.outbox.clone()))
            else {
                let old = output.subscribers.values().any(|s| !s.observe);
                return Err(if old {
                    RELAY_OLD_VIEWER
                } else {
                    RELAY_NO_VIEWER
                }
                .into());
            };
            {
                let mut relays = self.relays.lock();
                if relays.len() >= MAX_RELAY_IN_FLIGHT
                    || relays.values().filter(|p| p.pty == id).count()
                        >= MAX_RELAY_IN_FLIGHT_PER_PTY
                {
                    return Err(RELAY_BUSY.into());
                }
                relays.insert(
                    rid.clone(),
                    PendingRelay {
                        pty: id,
                        conn,
                        done,
                    },
                );
            }
            let ask = Frame::new(Reply::RelayAsk {
                id,
                rid: rid.clone(),
                argv,
            });
            if let Err(e) = outbox.try_send(ask) {
                self.relays.lock().remove(&rid);
                return Err(match e {
                    TrySendError::Full(_) => RELAY_BUSY,
                    TrySendError::Disconnected(_) => RELAY_NO_VIEWER,
                }
                .into());
            }
        }
        let until = std::time::Instant::now() + deadline;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let ended = match wait.recv_timeout(left.min(RELAY_POLL)) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => RELAY_GONE,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if left.is_zero() => RELAY_TIMEOUT,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if pty.output.lock().exited.is_some() {
                        RELAY_ENDED
                    } else if !caller_alive() {
                        // Ninguém lê a resposta: só solta a vaga.
                        RELAY_GONE
                    } else {
                        continue;
                    }
                }
            };
            self.relays.lock().remove(&rid);
            // Uma resposta que chegou junto com a decisão vale.
            return wait.try_recv().unwrap_or_else(|_| Err(ended.into()));
        }
    }

    /// `Relay` em voo agora (para os testes e o diagnóstico).
    pub fn relays_in_flight(&self) -> usize {
        self.relays.lock().len()
    }

    /// A resposta do app (`RelayReply`) na conexão `conn`: só o `rid` que
    /// foi a ela, uma vez.
    pub fn relay_reply(&self, conn: u64, rid: &str, answer: RelayAnswer) -> Result<(), String> {
        crate::protocol::check_relay_output(&answer.stdout, &answer.stderr)?;
        let mut relays = self.relays.lock();
        if relays.get(rid).is_none_or(|p| p.conn != conn) {
            return Err("rid desconhecido".into());
        }
        let pending = relays.remove(rid).expect("conferido acima");
        drop(relays);
        let _ = pending.done.try_send(Ok(answer));
        Ok(())
    }

    /// Um `AgentEvent` do processo `peer` (o pid do kernel, `SO_PEERCRED`).
    /// A sessão é a do PTY vivo cujo líder é ancestral de `peer` — nunca o
    /// que o pedido diz. Sem um, recusa.
    #[cfg(target_os = "linux")]
    pub fn agent_event(&self, peer: Option<u32>, event: AgentEvent) -> Result<(), String> {
        event.check()?;
        let peer = peer.ok_or("sem o pid de quem conectou")?;
        let leaders: HashMap<u32, (Uuid, u64)> = self
            .ptys
            .lock()
            .iter()
            .filter_map(|(id, pty)| Some((pty.pid?, (*id, pty.started?))))
            .collect();
        let owner = owner_of(peer, &leaders, proc_stat)
            .ok_or("o processo não é de nenhum PTY deste daemon")?;
        let pty = self.get(owner)?;
        if pty.output.lock().exited.is_some() {
            return Err(format!("pty {owner} já saiu"));
        }
        publish_agent(owner, &pty, event);
        Ok(())
    }

    /// Fora do Linux não há `/proc` para achar a sessão pela árvore de
    /// processos (decisão 5): o daemon local do macOS não recebe hook por
    /// aqui.
    #[cfg(not(target_os = "linux"))]
    pub fn agent_event(&self, _peer: Option<u32>, _event: AgentEvent) -> Result<(), String> {
        Err("agent_event só no Linux: a sessão sai da árvore de processos no /proc".into())
    }
}

/// Guarda `event` como o último estado do PTY e o entrega a quem está
/// ligado, dentro do teto de taxa: acima dele, só o último sai, uma vez, no
/// fim da janela.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn publish_agent(id: Uuid, pty: &Arc<Pty>, event: AgentEvent) {
    let now = std::time::Instant::now();
    let mut output = pty.output.lock();
    let agent = &mut output.agent;
    agent.last = Some(event.clone());
    let start = match agent.window {
        Some(start) if now.duration_since(start) < AGENT_WINDOW => start,
        _ => {
            agent.window = Some(now);
            agent.sent = 0;
            now
        }
    };
    if agent.sent < AGENT_BURST {
        agent.sent += 1;
        agent.undelivered = false;
        fan_out_agent(&mut output, id, pty, event);
        return;
    }
    agent.undelivered = true;
    if agent.flushing {
        return;
    }
    agent.flushing = true;
    let wait = (start + AGENT_WINDOW).saturating_duration_since(now);
    let held = Arc::clone(pty);
    let spawned = std::thread::Builder::new()
        .name(format!("daemon-agent-{id}"))
        .spawn(move || {
            std::thread::sleep(wait);
            let mut output = held.output.lock();
            let agent = &mut output.agent;
            agent.flushing = false;
            if !agent.undelivered {
                return;
            }
            agent.undelivered = false;
            agent.window = Some(std::time::Instant::now());
            agent.sent = 1;
            if let Some(event) = agent.last.clone() {
                fan_out_agent(&mut output, id, &held, event);
            }
        });
    if spawned.is_err() {
        output.agent.flushing = false;
    }
}

/// Sob o lock da saída, sem esperar (`try_send`): um app lento não segura o
/// PTY. Fila cheia marca o assinante (`agent_due`), e o último estado chega
/// a ele quando houver vaga ([`retry_agent`]).
fn fan_out_agent(output: &mut Output, id: Uuid, pty: &Arc<Pty>, event: AgentEvent) {
    let mut due = false;
    for subscriber in output.subscribers.values_mut() {
        let frame = Frame::new(Reply::Agent {
            id,
            event: event.clone(),
            replay: false,
        });
        subscriber.agent_due = match subscriber.outbox.try_send(frame) {
            Err(TrySendError::Full(_)) => {
                due = true;
                Some(false)
            }
            // Entregue, ou a conexão caiu (o `pump` a desliga).
            _ => None,
        };
    }
    if due {
        ensure_agent_retry(output, id, pty);
    }
}

/// Uma thread por PTY, no máximo, tentando de novo os assinantes devidos.
fn ensure_agent_retry(output: &mut Output, id: Uuid, pty: &Arc<Pty>) {
    if output.agent.retrying {
        return;
    }
    output.agent.retrying = true;
    let held = Arc::clone(pty);
    let spawned = std::thread::Builder::new()
        .name(format!("daemon-agent-retry-{id}"))
        .spawn(move || retry_agent(id, &held));
    if spawned.is_err() {
        output.agent.retrying = false;
    }
}

/// Entrega o último estado a cada assinante com `agent_due`, a cada
/// [`AGENT_RETRY`], até não sobrar nenhum (ou ninguém mais ligado). Com um
/// coalescido pendente, espera: o fim da janela o manda a todos.
fn retry_agent(id: Uuid, pty: &Pty) {
    loop {
        std::thread::sleep(AGENT_RETRY);
        let mut output = pty.output.lock();
        if output.agent.undelivered {
            continue;
        }
        let event = output.agent.last.clone();
        let mut pending = false;
        for subscriber in output.subscribers.values_mut() {
            let (Some(replay), Some(event)) = (subscriber.agent_due, event.clone()) else {
                subscriber.agent_due = None;
                continue;
            };
            let frame = Frame::new(Reply::Agent { id, event, replay });
            if let Err(TrySendError::Full(_)) = subscriber.outbox.try_send(frame) {
                pending = true;
            } else {
                subscriber.agent_due = None;
            }
        }
        if !pending {
            output.agent.retrying = false;
            return;
        }
    }
}

/// `ppid` e começo (campo 22, em ticks desde o boot) de `/proc/<pid>/stat`.
/// O nome do processo (entre parênteses) pode ter espaço, `)` e bytes que
/// não são UTF-8: lido em bytes, e os campos contam a partir do ÚLTIMO `)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_stat(stat: &[u8]) -> Option<(u32, u64)> {
    let after = stat.iter().rposition(|b| *b == b')')? + 1;
    let rest = std::str::from_utf8(&stat[after..]).ok()?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ppid = fields.get(1)?.parse().ok()?;
    let started = fields.get(19)?.parse().ok()?;
    Some((ppid, started))
}

#[cfg(target_os = "linux")]
fn proc_stat(pid: u32) -> Option<(u32, u64)> {
    parse_stat(&std::fs::read(format!("/proc/{pid}/stat")).ok()?)
}

#[cfg(target_os = "linux")]
fn leader_started(pid: u32) -> Option<u64> {
    proc_stat(pid).map(|(_, started)| started)
}

#[cfg(not(target_os = "linux"))]
fn leader_started(_pid: u32) -> Option<u64> {
    None
}

/// Sobe de `peer` pelos pais até o líder de um PTY de `leaders` (pid →
/// id e começo). Recusa (`None`) ao chegar no init, passar de
/// [`AGENT_TREE_DEPTH`] ou ver um pid reciclado: o líder com outro começo
/// que o do spawn, ou um "pai" que nasceu depois do filho (o pai de verdade
/// morreu e o número voltou entre uma leitura e outra). `stat` é o
/// `/proc/<pid>/stat` (o teste passa uma árvore de mentira).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn owner_of(
    peer: u32,
    leaders: &HashMap<u32, (Uuid, u64)>,
    stat: impl Fn(u32) -> Option<(u32, u64)>,
) -> Option<Uuid> {
    let mut pid = peer;
    let mut child_started: Option<u64> = None;
    for _ in 0..AGENT_TREE_DEPTH {
        if pid <= 1 {
            return None;
        }
        let (ppid, started) = stat(pid)?;
        if child_started.is_some_and(|child| started > child) {
            return None;
        }
        if let Some(&(id, leader_started)) = leaders.get(&pid) {
            return (leader_started == started).then_some(id);
        }
        child_started = Some(started);
        pid = ppid;
    }
    None
}

/// Quantos bytes do começo de um anel de `len` bytes (o fim do que o PTY
/// escreveu) já tinham sido entregues a alguém.
fn seen_in(output: &Output, len: usize) -> u64 {
    let start = output.written.saturating_sub(len as u64);
    output.seen.saturating_sub(start).min(len as u64)
}

/// Quantos bytes, antes de um anel de `len` bytes (o fim do que o PTY
/// escreveu), nenhum app recebeu: o que transbordou do anel com o app
/// fechado, e o pedaço de linha que [`ring_from_line_start`] tirou.
fn lost_before(output: &Output, len: usize) -> u64 {
    let start = output.written.saturating_sub(len as u64);
    start.saturating_sub(output.seen)
}

/// Fora do lock da saída ao fechar a entrega: o `pump` que falha no envio
/// pega esse lock para desligar o assinante. `processed` nunca
/// passa do que foi entregue nem recua o visto de um app anterior.
fn unsubscribe(pty: &Pty, conn: u64, processed: Option<u64>) {
    let Some(subscriber) = pty.output.lock().subscribers.remove(&conn) else {
        return;
    };
    let delivered = close_delivery(&subscriber.delivered);
    if subscriber.observe {
        return;
    }
    let upto = processed.map_or(delivered, |p| p.min(delivered));
    let mut output = pty.output.lock();
    output.seen = output.seen.max(upto);
}

/// Mata o grupo de um filho que nunca chegou a ter leitura e o colhe: sem a
/// thread de leitura, ninguém mais faria o `wait`.
fn abort(pid: Option<u32>, slot: &mut ChildSlot) {
    if slot.reaped {
        return;
    }
    if let Some(pid) = pid {
        let _ = kill_process_group(pid);
    }
    let _ = slot.child.kill();
    let _ = slot.child.wait();
    slot.reaped = true;
}

fn kill_tree(pty: &Pty) {
    pty.killed.store(true, Ordering::SeqCst);
    // O lock segura a colheita: enquanto ele está preso aqui e `reaped` é
    // falso, o processo é no mínimo um zumbi e o pid ainda é dele.
    let mut slot = pty.child.lock();
    if slot.reaped {
        return;
    }
    // Sessão do Orbit: cada job do shell tem grupo próprio e escaparia do
    // `killpg` do líder logo abaixo (princípio 9).
    if let Some(sid) = pty.sid {
        session_kill::kill_session(sid);
    }
    if let Some(pid) = pty.pid {
        let _ = kill_process_group(pid);
    }
    // Colhe aqui, já com o grupo morto: o `reap` não colhe o líder de sessão
    // com `sid` que saiu sozinho, então ninguém mais faria o `wait`.
    let _ = slot.child.kill();
    let _ = slot.child.wait();
    slot.reaped = true;
}

/// Varre a sessão `sid` se o líder já saiu e segue sem colher. Quem chama
/// segura o lock do filho e viu `reaped` falso. `false` enquanto o líder
/// vive: aí ninguém colhe, senão o SID voltaria antes da varredura.
fn sweep_if_exited(pid: u32, sid: u32) -> bool {
    match session_kill::leader_state(pid) {
        Leader::Running => false,
        Leader::ExitedUnreaped => {
            session_kill::kill_session(sid);
            true
        }
        Leader::Gone => true,
    }
}

/// O vigia da saída do líder do nó Terminal, sem depender do EOF: no Linux o
/// job que herdou o slave segura o PTY aberto e o EOF nunca vem. Espera o
/// líder sair (sem colher) e varre; com os jobs mortos o slave fecha e o
/// `pump` segue pelo caminho normal.
fn watch_leader_exit(id: Uuid, pty: Arc<Pty>) {
    let (Some(pid), Some(sid)) = (pty.pid, pty.exit_sweep()) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name(format!("daemon-leader-{id}"))
        .spawn(move || {
            if session_kill::wait_leader_exit(pid) {
                let slot = pty.child.lock();
                if !slot.reaped {
                    sweep_if_exited(pid, sid);
                }
            }
        });
}

/// Escreve no PTY o que chega na fila, na ordem. Acaba quando o PTY é
/// esquecido (a fila cai) ou a escrita falha (o processo fechou o terminal).
fn feed(mut writer: Box<dyn Write + Send>, queue: std::sync::mpsc::Receiver<Vec<u8>>) {
    for data in queue {
        if writer
            .write_all(&data)
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

/// O anel a partir do começo de uma linha quando ele já perdeu o início:
/// religar no meio de uma sequência de escape pintaria lixo no topo.
fn ring_from_line_start(ring: &VecDeque<u8>, trimmed: bool) -> Vec<u8> {
    let (a, b) = ring.as_slices();
    let mut bytes = Vec::with_capacity(ring.len());
    bytes.extend_from_slice(a);
    bytes.extend_from_slice(b);
    if trimmed {
        if let Some(nl) = bytes.iter().position(|b| *b == b'\n') {
            bytes.drain(..=nl);
        }
    }
    bytes
}

fn push_ring(output: &mut Output, chunk: &[u8]) {
    output.written += chunk.len() as u64;
    output.ring.extend(chunk);
    let excess = output.ring.len().saturating_sub(RING_BYTES);
    if excess > 0 {
        output.ring.drain(..excess);
        output.trimmed = true;
    }
}

/// Lê o PTY até fechar e entrega cada pedaço a quem está ligado
/// ([`deliver`]). Com o PTY vivo a entrega ESPERA vaga na fila de cada um —
/// nada se perde, e quem não dá conta segura a leitura deste PTY (o processo
/// para de escrever, como num terminal comum). Com o PTY morto pelo kill,
/// quem está lendo ainda recebe tudo até o fim, e quem não lê tem o resto da
/// saída descartado: não há mais processo a segurar, e a leitura precisa
/// chegar ao fim. O `Exit` nunca se descarta. O app tem uma conexão por PTY,
/// então a espera de uma aba nunca segura a saída de outra. Fila que fechou
/// (conexão caiu) desliga o assinante.
///
/// A espera acontece FORA do lock da saída: `attach`, `list` e o resto
/// seguem andando enquanto um assinante lento segura este PTY. Quem se liga
/// depois do recorte recebe o pedaço pelo anel, e não de novo aqui.
///
/// Antes do primeiro `attach` quem guarda a saída é o anel. Se ele enche
/// nessa janela (o `Spawn` e o `Attach` do app são dois pedidos, em duas
/// conexões), a leitura espera o app em vez de descartar o começo da saída.
fn pump(
    id: Uuid,
    pty: &Pty,
    mut reader: Box<dyn Read + Send>,
    first_attach_wait: std::time::Duration,
) {
    let mut buf = [0u8; READ_BUF];
    let mut unattached = true;
    loop {
        if unattached {
            let (attached, full) = {
                let output = pty.output.lock();
                let full = output.written + READ_BUF as u64 > RING_BYTES as u64;
                (output.app_attached_once, full)
            };
            if attached || full {
                unattached = false;
            }
            if full && !attached {
                wait_first_attach(pty, first_attach_wait);
            }
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (end, subscribers) = {
            let mut output = pty.output.lock();
            push_ring(&mut output, &buf[..n]);
            let subscribers: Vec<(u64, Outbox, Arc<Mutex<Delivery>>)> = output
                .subscribers
                .iter()
                .map(|(conn, sub)| (*conn, sub.outbox.clone(), Arc::clone(&sub.delivered)))
                .collect();
            (output.written, subscribers)
        };
        for conn in deliver(id, &buf[..n], end, subscribers, &pty.killed) {
            pty.output.lock().subscribers.remove(&conn);
        }
    }
    let code = reap(pty);
    let subscribers: Vec<Outbox> = {
        let mut output = pty.output.lock();
        output.exited = Some(code);
        output
            .subscribers
            .drain()
            .map(|(_, sub)| sub.outbox)
            .collect()
    };
    send_exit(id, code, subscribers);
}

/// Manda o `Exit` a cada fila, em voltas: quem tem vaga recebe na primeira,
/// e cada fila cheia recebe assim que abre vaga, sem esperar atrás de outra.
/// O `Exit` não se descarta: o de quem não lê fica tentando até a vaga ou a
/// queda da conexão. Isso segura só a thread do `pump`, que não tem mais o
/// que ler — e, com ela, o `Arc<Pty>` (o fd do master e o anel) e o fd de
/// leitura.
fn send_exit(id: Uuid, code: Option<i32>, mut pending: Vec<Outbox>) {
    loop {
        pending.retain(|outbox| {
            let exit = Frame::new(Reply::Exit { id, code });
            matches!(outbox.try_send(exit), Err(TrySendError::Full(_)))
        });
        if pending.is_empty() {
            return;
        }
        std::thread::sleep(EXIT_RETRY);
    }
}

/// Espera o primeiro `attach` de um app, até `limit`. `false` se ele não
/// veio: o PTY foi morto (o app que não consegue se ligar mata) ou o prazo
/// venceu (o app caiu entre o `Spawn` e o `Attach`) — aí a leitura segue e o
/// anel transborda, como com o app fechado. Enquanto espera, o processo para
/// de escrever quando o buffer do terminal enche, como com um leitor lento;
/// nada é colhido nem morto aqui.
fn wait_first_attach(pty: &Pty, limit: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if pty.output.lock().app_attached_once {
            return true;
        }
        if pty.killed.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(FIRST_ATTACH_POLL);
    }
}

/// Colhe o filho sem segurar o lock enquanto espera: `kill` continua podendo
/// entrar (um processo que fechou o terminal e seguiu vivo). A colheita e o
/// `reaped` acontecem juntos, sob o lock.
///
/// Sessão com `sid` (nó do Orbit): lê o código sem colher e deixa o líder
/// zumbi, para o kill de depois (■/Fechar) ainda varrer o SID — que, sem a
/// colheita, não volta para processo nenhum. Quem colhe é o `kill_tree`.
fn reap(pty: &Pty) -> Option<i32> {
    loop {
        {
            let mut slot = pty.child.lock();
            let leader = match (pty.pid, pty.sid) {
                (Some(pid), Some(sid)) if !slot.reaped => Some((pid, sid)),
                _ => None,
            };
            let status = match leader.map(|(pid, sid)| (pid, sid, session_kill::leader_state(pid)))
            {
                Some((_, _, Leader::Running)) => Ok(None),
                Some((pid, sid, Leader::ExitedUnreaped)) => {
                    // Nó Terminal: varre já no `exit`.
                    if pty.exit_sweep().is_some() {
                        session_kill::kill_session(sid);
                    }
                    return session_kill::unreaped_exit_code(pid);
                }
                // Sem sessão a varrer, já colhido pelo `kill_tree` (o status
                // fica guardado) ou o líder não é mais filho: colhe/lê aqui.
                Some((_, _, Leader::Gone)) | None => slot.child.try_wait(),
            };
            match status {
                Ok(Some(status)) => {
                    slot.reaped = true;
                    return Some(status.exit_code() as i32);
                }
                Ok(None) => {}
                Err(_) => {
                    slot.reaped = true;
                    return None;
                }
            }
        }
        std::thread::sleep(REAP_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fila de `cap` quadros sem teto de bytes (o teto tem teste próprio).
    fn channel(cap: usize) -> (Outbox, std::sync::mpsc::Receiver<Frame<Reply>>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(cap);
        let outbox = Outbox::new(tx, Arc::default(), usize::MAX, Arc::new(|| {}));
        (outbox, rx)
    }

    /// Passar do teto de bytes à espera derruba a conexão e recusa o
    /// quadro; o que sai da fila libera espaço.
    #[test]
    fn the_outbox_cuts_the_connection_past_its_byte_cap() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1024);
        let queued = Arc::new(AtomicUsize::new(0));
        let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cutter = Arc::clone(&cut);
        let outbox = Outbox::new(
            tx,
            Arc::clone(&queued),
            4096,
            Arc::new(move || cutter.store(true, Ordering::SeqCst)),
        );
        let id = Uuid::new_v4();
        let chunk = || Frame::with_body(Reply::Output { id }, vec![0u8; 1500]);
        outbox.send(chunk()).unwrap();
        outbox.try_send(chunk()).unwrap();
        assert!(!cut.load(Ordering::SeqCst));
        assert!(matches!(
            outbox.try_send(chunk()),
            Err(TrySendError::Disconnected(_))
        ));
        assert!(cut.load(Ordering::SeqCst));
        assert!(outbox.send(chunk()).is_err());
        // Quem escreve no socket desconta o que tirou.
        let frame = rx.recv().unwrap();
        queued.fetch_sub(queued_bytes(&frame), Ordering::SeqCst);
        cut.store(false, Ordering::SeqCst);
        outbox.send(chunk()).unwrap();
        assert!(!cut.load(Ordering::SeqCst));
    }

    /// Um master que não consegue duplicar o fd de leitura (o `EMFILE` real).
    struct NoReader(Box<dyn MasterPty + Send>);

    impl MasterPty for NoReader {
        fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
            self.0.resize(size)
        }
        fn get_size(&self) -> Result<PtySize, anyhow::Error> {
            self.0.get_size()
        }
        fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>, anyhow::Error> {
            anyhow::bail!("Too many open files")
        }
        fn take_writer(&self) -> Result<Box<dyn Write + Send>, anyhow::Error> {
            self.0.take_writer()
        }
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            self.0.process_group_leader()
        }
        fn as_raw_fd(&self) -> Option<std::os::unix::io::RawFd> {
            self.0.as_raw_fd()
        }
        fn tty_name(&self) -> Option<std::path::PathBuf> {
            self.0.tty_name()
        }
    }

    #[test]
    fn a_failure_after_the_process_exists_kills_its_group_and_is_not_a_refusal() {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "sleep 300 & sleep 300"]);
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let pid = child.process_id().unwrap() as libc::pid_t;
        let group = unsafe { libc::getpgid(pid) };
        assert!(group > 0);

        let host = Host::new();
        let id = Uuid::new_v4();
        let result = host.adopt(
            id,
            Box::new(NoReader(pair.master)),
            child,
            80,
            24,
            None,
            Sweep::Never,
            None,
            None,
            None,
        );

        assert!(matches!(result, Err(SpawnError::Aborted(_))), "{result:?}");
        assert!(host.is_empty(), "o PTY não ficou na tabela");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { libc::killpg(group, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "o grupo {group} sobreviveu à falha"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn delivery(pos: u64) -> Arc<Mutex<Delivery>> {
        Arc::new(Mutex::new(Delivery {
            pos,
            open: true,
            stalled: false,
        }))
    }

    /// O [`deliver`] de um pedaço a um assinante só: `false` se a fila caiu.
    fn deliver_one(
        delivery: &Arc<Mutex<Delivery>>,
        outbox: &Outbox,
        chunk: &[u8],
        end: u64,
        killed: bool,
    ) -> bool {
        let subscribers = vec![(1, outbox.clone(), Arc::clone(delivery))];
        deliver(
            Uuid::new_v4(),
            chunk,
            end,
            subscribers,
            &AtomicBool::new(killed),
        )
        .is_empty()
    }

    /// D6 fatia 3: o `pump` pegou o assinante antes do `detach` e só chega
    /// ao envio depois. O pedaço não pode ir à fila: o `detach` já disse até
    /// onde ela foi, e o que entrasse agora voltaria como não visto.
    #[test]
    fn a_chunk_late_for_a_closed_delivery_does_not_reach_the_queue() {
        let (outbox, queue) = channel(4);
        let delivery = delivery(3);
        assert!(deliver_one(&delivery, &outbox, b"um", 5, false));
        assert_eq!(close_delivery(&delivery), 5);
        assert!(deliver_one(&delivery, &outbox, b"dois", 9, false));
        assert_eq!(
            queue.try_iter().count(),
            1,
            "só o pedaço de antes do detach"
        );
        assert_eq!(delivery.lock().pos, 5);
    }

    #[test]
    fn a_queue_that_fell_drops_the_subscriber() {
        let (outbox, queue) = channel(4);
        drop(queue);
        let delivery = delivery(0);
        assert!(!deliver_one(&delivery, &outbox, b"x", 1, false));
        assert_eq!(delivery.lock().pos, 0);
    }

    /// Sem kill, a fila cheia segura a entrega (contrapressão): o pedaço
    /// espera a vaga e chega, nada é descartado.
    #[test]
    fn a_full_queue_holds_the_delivery_until_there_is_room() {
        let (outbox, queue) = channel(1);
        let id = Uuid::new_v4();
        outbox
            .send(Frame::with_body(Reply::Output { id }, b"um".to_vec()))
            .unwrap();
        let delivery = delivery(2);
        let sender = {
            let delivery = Arc::clone(&delivery);
            std::thread::spawn(move || deliver_one(&delivery, &outbox, b"dois", 6, false))
        };
        let wait = std::time::Duration::from_secs(20);
        assert_eq!(queue.recv_timeout(wait).unwrap().body, b"um");
        assert_eq!(queue.recv_timeout(wait).unwrap().body, b"dois");
        assert!(sender.join().unwrap());
        assert_eq!(delivery.lock().pos, 6);
    }

    /// Com o PTY morto, a fila cheia que não anda só segura a leitura por
    /// [`DELIVER_STALL`]: o pedaço é descartado (não conta como entregue) e
    /// o assinante segue ligado. Daí em diante ele não recebe mais `Output`,
    /// nem com vaga na fila — senão ficaria um buraco na saída — e o
    /// descarte é na hora.
    #[test]
    fn a_queue_stuck_after_the_kill_gets_no_more_output() {
        let (outbox, queue) = channel(1);
        let id = Uuid::new_v4();
        outbox
            .send(Frame::with_body(Reply::Output { id }, b"um".to_vec()))
            .unwrap();
        let delivery = delivery(2);
        let waiting = std::time::Instant::now();
        assert!(deliver_one(&delivery, &outbox, b"dois", 6, true));
        assert!(
            waiting.elapsed() >= DELIVER_STALL,
            "desistiu da fila cheia sem esperar por ela"
        );
        assert_eq!(delivery.lock().pos, 2);
        assert_eq!(queue.try_iter().count(), 1, "só o que já estava na fila");
        // A fila esvaziou: o pedaço seguinte teria vaga.
        assert!(deliver_one(&delivery, &outbox, b"tres", 10, true));
        assert_eq!(queue.try_iter().count(), 0, "pedaço depois do descarte");
        assert_eq!(delivery.lock().pos, 2);
        // O `Exit` não é `Output`: chega.
        send_exit(id, Some(0), vec![outbox]);
        assert!(matches!(
            queue.try_recv().map(|frame| frame.header),
            Ok(Reply::Exit { .. })
        ));
    }

    /// Com o PTY morto e a fila cheia, quem está lendo ainda recebe: o
    /// pedaço espera a vaga em vez de ser descartado.
    #[test]
    fn a_full_queue_that_moves_after_the_kill_gets_the_chunk() {
        let (outbox, queue) = channel(1);
        let id = Uuid::new_v4();
        outbox
            .send(Frame::with_body(Reply::Output { id }, b"um".to_vec()))
            .unwrap();
        let delivery = delivery(2);
        // O leitor não espera nada: tira o que houver. A fila está cheia
        // quando a entrega começa ou ele já abriu a vaga; nos dois casos o
        // pedaço tem de chegar.
        let reader = std::thread::spawn(move || {
            let wait = std::time::Duration::from_secs(20);
            let first = queue.recv_timeout(wait).map(|frame| frame.body);
            let second = queue.recv_timeout(wait).map(|frame| frame.body);
            (first, second)
        });
        assert!(deliver_one(&delivery, &outbox, b"dois", 6, true));
        let (first, second) = reader.join().unwrap();
        assert_eq!(first.unwrap(), b"um");
        assert_eq!(second.unwrap(), b"dois");
        assert_eq!(delivery.lock().pos, 6);
    }

    /// O `Exit` de quem não lê não segura o de quem só estava com a fila
    /// cheia naquele instante: o travado vem primeiro na lista e, mesmo
    /// assim, o outro recebe o `Exit` assim que abre vaga.
    #[test]
    fn a_stuck_subscriber_does_not_hold_the_exit_of_another() {
        let id = Uuid::new_v4();
        let filler = || Frame::new(Reply::Ok { seq: 0 });
        let (stuck_outbox, stuck) = channel(1);
        stuck_outbox.send(filler()).unwrap();
        let (busy_outbox, busy) = channel(1);
        busy_outbox.send(filler()).unwrap();
        // O último da lista, com vaga: o `Exit` dele prova que a primeira
        // volta já passou pelos outros dois, ambos de fila cheia.
        let (free_outbox, free) = channel(1);
        let sending = std::thread::spawn(move || {
            send_exit(id, Some(0), vec![stuck_outbox, busy_outbox, free_outbox])
        });
        let wait = std::time::Duration::from_secs(20);
        let next = |queue: &Queue| queue.recv_timeout(wait).map(|frame| frame.header);
        assert!(matches!(next(&free), Ok(Reply::Exit { .. })));
        assert!(matches!(next(&busy), Ok(Reply::Ok { .. })));
        let exit = next(&busy);
        // O do travado não se descarta: espera a vaga.
        assert!(matches!(next(&stuck), Ok(Reply::Ok { .. })));
        let late = next(&stuck);
        sending.join().unwrap();
        assert!(matches!(exit, Ok(Reply::Exit { .. })), "{exit:?}");
        assert!(matches!(late, Ok(Reply::Exit { .. })), "{late:?}");
    }

    #[test]
    fn the_ring_keeps_only_the_most_recent_bytes() {
        let mut output = Output {
            ring: VecDeque::new(),
            trimmed: false,
            subscribers: HashMap::new(),
            exited: None,
            written: 0,
            app_attached_once: false,
            seen: 0,
            agent: AgentState::default(),
        };
        push_ring(&mut output, &vec![b'a'; RING_BYTES]);
        assert!(!output.trimmed);
        push_ring(&mut output, b"xyz");
        assert_eq!(output.ring.len(), RING_BYTES);
        assert!(output.trimmed);
        assert_eq!(
            output
                .ring
                .iter()
                .rev()
                .take(3)
                .copied()
                .collect::<Vec<_>>(),
            b"zyx"
        );
    }

    #[test]
    fn the_stat_line_is_read_after_the_last_parenthesis() {
        // pid (comm) state ppid ... starttime (campo 22). O nome pode ter
        // espaço e `)`.
        let tail = "S 41 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 2 3";
        let stat = |comm: &[u8]| {
            let mut line = b"43 (".to_vec();
            line.extend_from_slice(comm);
            line.extend_from_slice(b") ");
            line.extend_from_slice(tail.as_bytes());
            line
        };
        assert_eq!(parse_stat(&stat(b"sh")), Some((41, 987654)));
        assert_eq!(parse_stat(&stat(b"a) b (c)")), Some((41, 987654)));
        // Nome que não é UTF-8 (o `comm` é só bytes).
        assert_eq!(parse_stat(&stat(b"x\xff\xfe)y")), Some((41, 987654)));
        assert_eq!(parse_stat(b"43 (sh) S 41"), None);
        assert_eq!(parse_stat(b"lixo"), None);
    }

    /// A árvore: 1 → 10 (daemon) → 20 (líder A, começo 100) → 30 (claude)
    /// → 40 (hook); 10 → 50 (líder B) → 60; 1 → 70 (de fora).
    fn tree(pid: u32) -> Option<(u32, u64)> {
        match pid {
            10 => Some((1, 50)),
            20 => Some((10, 100)),
            30 => Some((20, 110)),
            40 => Some((30, 120)),
            50 => Some((10, 200)),
            60 => Some((50, 210)),
            70 => Some((1, 300)),
            // 80 nasceu antes do "pai" 30: o pai de verdade morreu e o 30
            // é outro processo com o número de volta.
            80 => Some((30, 105)),
            _ => None,
        }
    }

    #[test]
    fn the_event_belongs_to_the_pty_whose_leader_is_an_ancestor() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let leaders: HashMap<u32, (Uuid, u64)> = [(20, (a, 100)), (50, (b, 200))].into();
        assert_eq!(owner_of(40, &leaders, tree), Some(a));
        assert_eq!(owner_of(20, &leaders, tree), Some(a), "o próprio líder");
        assert_eq!(owner_of(60, &leaders, tree), Some(b));
        assert_eq!(owner_of(70, &leaders, tree), None, "de fora");
        assert_eq!(owner_of(10, &leaders, tree), None, "o daemon não é sessão");
        assert_eq!(owner_of(99, &leaders, tree), None, "sem /proc");
        assert_eq!(owner_of(80, &leaders, tree), None, "pai reciclado");
        // O líder com outro começo é outro processo no mesmo número.
        let recycled: HashMap<u32, (Uuid, u64)> = [(20, (a, 99))].into();
        assert_eq!(owner_of(40, &recycled, tree), None);
        // Um ciclo (lixo no /proc) não prende a busca.
        let cycle = |pid: u32| Some((pid, 5));
        assert_eq!(owner_of(40, &leaders, cycle), None);
    }

    fn sleeping_pty() -> (Host, Uuid, Arc<Pty>) {
        let host = Host::new();
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            env: Vec::new(),
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
            creator: 7,
        })
        .unwrap();
        let pty = host.get(id).unwrap();
        (host, id, pty)
    }

    /// O shell reserva não existe para ninguém além do app 7, que o criou, até
    /// ganhar nome: com ou sem assinante, vivo ou morto.
    #[test]
    fn a_reserve_exists_only_to_its_app_until_the_first_label() {
        let host = Host::new();
        let id = spawn_reserve(&host, "read line; exit 3");
        let hidden = |when: &str| {
            assert!(host.list().is_empty(), "{when}");
            assert!(host.reachable(id, 7) && !host.reachable(id, 8), "{when}");
        };
        hidden("sem assinante");
        let (outbox, queue) = channel(64);
        host.attach(id, 1, 1, &outbox, false).unwrap();
        hidden("com assinante");
        host.detach(id, 1, None);
        hidden("o assinante saiu");
        host.attach(id, 2, 1, &outbox, false).unwrap();
        host.write(id, b"\n").unwrap();
        while !matches!(
            queue
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .header,
            Reply::Exit { .. }
        ) {}
        hidden("morto");
        host.set_label(id, Some("api".into())).unwrap();
        assert_eq!(host.list()[0].label.as_deref(), Some("api"), "entregue");
        assert!(host.reachable(id, 8));
        host.kill(id).unwrap();
    }

    /// A última conexão do app caiu: a reserva dele morre ali. A entregue e a
    /// de outro app ficam.
    #[test]
    fn a_reserve_dies_with_the_last_connection_of_its_app() {
        let host = Host::new();
        for (conn, pid) in [(1, 7), (2, 7), (3, 8)] {
            host.connected(conn, pid);
        }
        let waiting = spawn_reserve(&host, "sleep 30");
        let handed = spawn_reserve(&host, "sleep 30");
        host.set_label(handed, None).unwrap();
        let pid = host.get(waiting).unwrap().pid.unwrap() as libc::pid_t;
        let alive = || unsafe { libc::kill(pid, 0) == 0 };
        host.drop_connection(3);
        host.drop_connection(1);
        assert!(alive(), "ainda há a conexão 2");
        host.drop_connection(2);
        assert!(!alive(), "morto e colhido");
        assert!(host.get(waiting).is_err());
        assert_eq!(host.list().len(), 1, "a entregue segue");
        host.kill(handed).unwrap();
    }

    fn spawn_reserve(host: &Host, script: &str) -> Uuid {
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![(crate::protocol::RESERVE_ENV.into(), "/x/fifo".into())],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: Some("shell reserva".into()),
            relay: false,
            creator: 7,
        })
        .unwrap();
        id
    }

    /// O `seen` do `Attached` de uma ligação nova (que sai sem contar nada).
    fn seen_on_attach(host: &Host, id: Uuid, conn: u64) -> u64 {
        let (outbox, queue) = channel(64);
        host.attach(id, 0, conn, &outbox, false).unwrap();
        let seen = match queue.recv().unwrap().header {
            Reply::Attached { seen, .. } => seen,
            other => panic!("{other:?}"),
        };
        host.detach(id, conn, Some(0));
        seen
    }

    /// T8 (adiado da S6b): a ligação do `Observe` que cai sem `Detach` não
    /// conta como visto o que foi para a fila dela; a do `Attach` conta (D6).
    #[test]
    fn an_observe_that_drops_does_not_count_as_seen() {
        let host = Host::new();
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "sleep 0.3; printf observed-out; sleep 30".into(),
            ],
            env: Vec::new(),
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
            creator: 7,
        })
        .unwrap();
        let (outbox, queue) = channel(64);
        host.attach(id, 1, 1, &outbox, true).unwrap();
        let mut got = Vec::new();
        while !String::from_utf8_lossy(&got).contains("observed-out") {
            let frame = queue
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            if matches!(frame.header, Reply::Attached { .. } | Reply::Output { .. }) {
                got.extend(frame.body);
            }
        }
        host.drop_connection(1);
        assert_eq!(seen_on_attach(&host, id, 2), 0, "a queda do observe");
        // E o `Detach` dele, nem com `processed` acima do entregue.
        host.attach(id, 3, 3, &outbox, true).unwrap();
        host.detach(id, 3, None);
        assert_eq!(seen_on_attach(&host, id, 4), 0, "o detach do observe");
        // A aba (`Attach`) que cai segue contando o que levou.
        let (tab, _q) = channel(64);
        host.attach(id, 5, 5, &tab, false).unwrap();
        host.drop_connection(5);
        assert!(seen_on_attach(&host, id, 6) > 0, "a queda da aba conta");
        host.kill(id).unwrap();
    }

    /// Um PTY que escreve `bytes` vezes `a` e sai, sem ninguém ligado.
    fn flooding_pty(bytes: usize) -> (Host, Uuid, Arc<Pty>) {
        flooding_pty_within(bytes, FIRST_ATTACH_WAIT)
    }

    /// O [`flooding_pty`] com outro prazo de espera pelo primeiro `attach`.
    fn flooding_pty_within(
        bytes: usize,
        first_attach_wait: std::time::Duration,
    ) -> (Host, Uuid, Arc<Pty>) {
        let host = Host {
            first_attach_wait,
            ..Host::default()
        };
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("head -c {bytes} /dev/zero | tr '\\0' a"),
            ],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
            creator: 7,
        })
        .unwrap();
        let pty = host.get(id).unwrap();
        (host, id, pty)
    }

    /// Espera o anel encher (daí a leitura espera o app) e diz quanto o PTY
    /// escreveu até ali. Só volta no limiar: uma pausa do processo antes
    /// dele não passa por anel cheio.
    fn written_at_full_ring(pty: &Pty) -> u64 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let written = pty.output.lock().written;
            if written + READ_BUF as u64 > RING_BYTES as u64 {
                return written;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "o anel não encheu: {written}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Lê a ligação de um app até o `Exit`: o `lost` e o `start` do
    /// `Attached`, os bytes recebidos (anel e saída) e o código de saída.
    fn drained(queue: &Queue) -> (u64, Option<u64>, usize, Option<i32>) {
        let mut attached = None;
        let mut count = 0;
        loop {
            let frame = queue
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("a saída chega ao fim");
            match frame.header {
                Reply::Attached {
                    lost,
                    start,
                    exited,
                    ..
                } => {
                    attached = Some((lost, start));
                    count += frame.body.len();
                    if let Some(code) = exited {
                        let (lost, start) = attached.unwrap();
                        return (lost, start, count, code);
                    }
                }
                Reply::Output { .. } => count += frame.body.len(),
                Reply::Exit { code, .. } => {
                    let (lost, start) = attached.expect("o `Attached` vem primeiro");
                    return (lost, start, count, code);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// Um PTY que escreve sem parar até ser morto.
    fn endless_pty() -> (Host, Uuid, Arc<Pty>) {
        shell_pty("yes aaaaaaaa")
    }

    fn shell_pty(script: &str) -> (Host, Uuid, Arc<Pty>) {
        let host = Host::new();
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
            creator: 7,
        })
        .unwrap();
        let pty = host.get(id).unwrap();
        (host, id, pty)
    }

    /// O `kill` com `stuck` assinantes que não leem: a fila de cada um (uma
    /// vaga, já com o `Attached`) está cheia desde o primeiro pedaço, então
    /// a leitura do PTY para na entrega. No macOS o `wait` do líder só volta
    /// com a saída pendente lida: sem a leitura soltar a entrega depois do
    /// `killed`, o `kill` ficaria preso (e, com ele, a conexão de controle
    /// do app). Devolve quanto o `kill` levou.
    fn kill_with_subscribers_that_never_read(stuck: u64) -> std::time::Duration {
        let (host, id, pty) = endless_pty();
        let stuck: Vec<Queue> = (0..stuck)
            .map(|conn| {
                let (outbox, queue) = channel(1);
                host.attach(id, conn, conn, &outbox, false).unwrap();
                queue
            })
            .collect();
        let (live_outbox, live) = channel(64);
        host.attach(id, 100, 100, &live_outbox, false).unwrap();
        // Com saída escrita, a leitura já está (ou vai estar, no primeiro
        // pedaço) parada na fila cheia.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while pty.output.lock().written == 0 {
            assert!(std::time::Instant::now() < deadline, "o PTY não escreveu");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Quem lê a própria fila, como a conexão de um app saudável.
        let exit = std::thread::spawn(move || loop {
            match live.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(frame) => {
                    if let Reply::Exit { .. } = frame.header {
                        return true;
                    }
                }
                Err(_) => return false,
            }
        });
        let host = Arc::new(host);
        let (done, killed) = std::sync::mpsc::channel();
        let killer = Arc::clone(&host);
        let killing = std::time::Instant::now();
        std::thread::spawn(move || {
            let _ = done.send((killer.kill(id), killing.elapsed()));
        });
        // O cliente desiste do `Kill` em 5 s (`REPLY_TIMEOUT`).
        let outcome = killed.recv_timeout(std::time::Duration::from_secs(5));
        if outcome.is_err() {
            // Solta a leitura (as filas caem) para o `kill` preso acabar.
            drop(stuck);
            panic!("o kill ficou preso atrás de quem não lê");
        }
        let (result, took) = outcome.unwrap();
        result.unwrap();
        assert!(pty.child.lock().reaped, "o filho foi colhido");
        assert!(exit.join().unwrap(), "o `Exit` chega a quem está lendo");
        // O `Exit` de quem não lia espera a vaga, não se perde.
        for queue in stuck {
            let mut last = None;
            while let Ok(frame) = queue.recv_timeout(std::time::Duration::from_secs(20)) {
                let exit = matches!(frame.header, Reply::Exit { .. });
                last = Some(frame.header);
                if exit {
                    break;
                }
            }
            assert!(matches!(last, Some(Reply::Exit { .. })), "{last:?}");
        }
        took
    }

    #[test]
    fn a_kill_returns_with_a_subscriber_that_never_reads() {
        kill_with_subscribers_that_never_read(1);
    }

    /// O prazo de vários travados corre junto: oito, um depois do outro,
    /// somariam 4 s.
    #[test]
    fn a_kill_does_not_add_up_the_stall_of_each_stuck_subscriber() {
        let took = kill_with_subscribers_that_never_read(8);
        assert!(took < 4 * DELIVER_STALL, "o kill levou {took:?}");
    }

    /// O `kill` com um assinante atrasado, mas lendo: a fila dele está cheia
    /// na hora do kill e mesmo assim ele recebe a saída inteira, até o último
    /// byte que o daemon leu, sem buraco. O processo conta (`seq`), então a
    /// posição de cada byte se confere pelo conteúdo.
    #[test]
    fn a_kill_keeps_the_whole_output_for_a_slow_reader() {
        let (host, id, pty) = shell_pty("seq 1 2000000000");
        let (outbox, queue) = channel(16);
        host.attach(id, 1, 1, &outbox, false).unwrap();
        let (reading, read_some) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut frames = 0;
            loop {
                let frame = queue
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .expect("a saída chega ao fim");
                match frame.header {
                    Reply::Attached { .. } | Reply::Output { .. } => got.extend(frame.body),
                    Reply::Exit { .. } => return got,
                    other => panic!("{other:?}"),
                }
                frames += 1;
                // A leitura do PTY é muito mais rápida que isto: a esta
                // altura a fila já encheu e a entrega espera vaga.
                if frames == 50 {
                    let _ = reading.send(());
                }
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
        });
        read_some
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("o leitor andou");
        host.kill(id).unwrap();
        let got = reader.join().unwrap();
        // O `Exit` só sai depois do EOF: `written` já é o total lido.
        let written = pty.output.lock().written;
        assert_eq!(got.len() as u64, written, "faltou saída no leitor lento");
        let text: Vec<u8> = got.into_iter().filter(|b| *b != b'\r').collect();
        let mut expected = Vec::with_capacity(text.len() + 16);
        let mut n = 1u64;
        while expected.len() < text.len() {
            expected.extend(format!("{n}\n").bytes());
            n += 1;
        }
        expected.truncate(text.len());
        let hole = text.iter().zip(&expected).position(|(a, b)| a != b);
        assert_eq!(hole, None, "buraco na saída do leitor lento");
    }

    /// O `Spawn` e o `Attach` do app são dois pedidos: o que o processo
    /// escreve entre um e outro não pode cair do anel antes de o app chegar.
    #[test]
    fn a_flood_before_the_first_attach_waits_for_it_instead_of_overflowing_the_ring() {
        const FLOOD: usize = 3 * RING_BYTES;
        let (host, id, pty) = flooding_pty(FLOOD);
        let written = written_at_full_ring(&pty);
        assert!(written <= RING_BYTES as u64, "leu {written} sem app");

        let (outbox, queue) = channel(64);
        host.attach(id, 1, 1, &outbox, false).unwrap();
        assert_eq!(drained(&queue), (0, Some(0), FLOOD, Some(0)));
    }

    /// A espera pelo app não segura o kill: ele volta logo (no macOS o
    /// `wait` dele só volta com a saída pendente lida, e quem lê é quem
    /// espera), a leitura fecha e o PTY é dado por encerrado sem esperar o
    /// prazo.
    #[test]
    fn a_kill_ends_the_wait_for_the_first_attach() {
        let (host, id, pty) = flooding_pty(8 * RING_BYTES);
        let written = written_at_full_ring(&pty);
        assert!(written <= RING_BYTES as u64, "leu {written} sem app");
        let killing = std::time::Instant::now();
        host.kill(id).unwrap();
        let took = killing.elapsed();
        assert!(
            took < std::time::Duration::from_secs(5),
            "o kill esperou a leitura: {took:?}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pty.output.lock().exited.is_none() {
            assert!(std::time::Instant::now() < deadline, "a leitura não fechou");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Sem app (ele caiu entre o `Spawn` e o `Attach`), a espera desiste no
    /// prazo; o `Observe` não é o app.
    #[test]
    fn the_wait_for_the_first_attach_gives_up_and_ignores_an_observe() {
        let (host, id, pty) = sleeping_pty();
        let short = std::time::Duration::from_millis(50);
        assert!(!wait_first_attach(&pty, short));
        let (outbox, _queue) = channel(64);
        host.attach(id, 1, 1, &outbox, true).unwrap();
        assert!(!wait_first_attach(&pty, short));
        host.attach(id, 2, 2, &outbox, false).unwrap();
        assert!(wait_first_attach(&pty, short));
        host.kill(id).unwrap();
    }

    /// Prazo vencido sem app: a leitura segue até o fim e o anel transborda,
    /// como com o app fechado. A espera é uma só: de novo a cada leitura, o
    /// resto da saída (ao menos 256 leituras) levaria mais de 50 s.
    #[test]
    fn a_flood_past_the_first_attach_deadline_overflows_the_ring_and_waits_no_more() {
        const FLOOD: usize = 3 * RING_BYTES;
        const WAIT: std::time::Duration = std::time::Duration::from_millis(200);
        let spawning = std::time::Instant::now();
        let (host, id, pty) = flooding_pty_within(FLOOD, WAIT);
        let deadline = spawning + std::time::Duration::from_secs(20);
        while pty.output.lock().exited.is_none() {
            assert!(std::time::Instant::now() < deadline, "a leitura não seguiu");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(spawning.elapsed() >= WAIT, "a leitura não esperou o app");
        assert_eq!(pty.output.lock().written, FLOOD as u64);

        let (outbox, queue) = channel(64);
        host.attach(id, 1, 1, &outbox, false).unwrap();
        let (lost, start, count, code) = drained(&queue);
        assert!(count <= RING_BYTES, "o anel guardou {count}");
        assert_eq!(lost, (FLOOD - count) as u64);
        assert_eq!(start, Some(lost));
        assert_eq!(code, Some(0));
    }

    /// O `Observe` que se liga com a leitura à espera não é o app: ela segue
    /// parada. O `Attach` do app a solta e recebe a saída desde o primeiro
    /// byte.
    #[test]
    fn an_observe_does_not_end_the_wait_for_the_first_attach_and_the_app_does() {
        const FLOOD: usize = 3 * RING_BYTES;
        // Prazo longo: o que solta a leitura aqui é o app, nunca o relógio.
        let (host, id, pty) = flooding_pty_within(FLOOD, std::time::Duration::from_secs(120));
        let written = written_at_full_ring(&pty);
        assert!(written <= RING_BYTES as u64, "leu {written} sem app");

        let (observer, observed) = channel(64);
        host.attach(id, 1, 1, &observer, true).unwrap();
        match observed.recv().unwrap().header {
            Reply::Attached { .. } => {}
            other => panic!("{other:?}"),
        }
        // Dezenas de voltas do `FIRST_ATTACH_POLL`: uma espera que o
        // `Observe` tivesse encerrado já teria lido mais.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(pty.output.lock().written, written);
        assert!(observed.try_recv().is_err(), "o `Observe` soltou a leitura");
        // Sai antes de o app chegar: a fila dele, sem leitor, seguraria a
        // leitura.
        host.detach(id, 1, None);

        let (outbox, queue) = channel(64);
        host.attach(id, 2, 2, &outbox, false).unwrap();
        assert_eq!(drained(&queue), (0, Some(0), FLOOD, Some(0)));
    }

    fn agent(n: u32) -> AgentEvent {
        AgentEvent {
            hook_event_name: "PreToolUse".into(),
            notification_type: None,
            tool_name: Some("Bash".into()),
            subagent: false,
            summary: Some(format!("n{n}")),
            has_background_tasks: false,
            has_session_crons: false,
            stop_hook_active: false,
        }
    }

    type Queue = std::sync::mpsc::Receiver<Frame<Reply>>;

    /// Liga uma fila de `cap` quadros e tira o `Attached` dela.
    fn attached(host: &Host, id: Uuid, conn: u64, cap: usize) -> (Outbox, Queue) {
        let (outbox, queue) = channel(cap);
        host.attach(id, conn, conn, &outbox, false).unwrap();
        assert!(matches!(
            queue.recv().unwrap().header,
            Reply::Attached { .. }
        ));
        (outbox, queue)
    }

    /// Os `Agent` que chegam até a fila ficar quieta por `wait`: resumo e
    /// `replay`.
    fn agents_in(queue: &Queue, id: Uuid, wait: std::time::Duration) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        while let Ok(frame) = queue.recv_timeout(wait) {
            match frame.header {
                Reply::Agent {
                    id: got,
                    event,
                    replay,
                } => {
                    assert_eq!(got, id);
                    out.push((event.summary.unwrap(), replay));
                }
                Reply::Output { .. } => {}
                other => panic!("{other:?}"),
            }
        }
        out
    }

    fn live(names: &[&str]) -> Vec<(String, bool)> {
        names.iter().map(|n| (n.to_string(), false)).collect()
    }

    /// O teto de taxa: [`AGENT_BURST`] saem na hora, o resto só troca o
    /// último, que sai uma vez no fim da janela; quem se liga depois recebe
    /// o último no `attach`, como `replay`.
    #[test]
    fn a_burst_is_capped_and_the_last_state_comes_at_the_end_of_the_window() {
        let (host, id, pty) = sleeping_pty();
        let (_outbox, queue) = attached(&host, id, 7, 64);
        let started = std::time::Instant::now();
        for n in 0..20 {
            publish_agent(id, &pty, agent(n));
        }
        let now = agents_in(&queue, id, std::time::Duration::from_millis(200));
        let expected: Vec<(String, bool)> =
            (0..AGENT_BURST).map(|n| (format!("n{n}"), false)).collect();
        assert_eq!(now, expected, "só o teto sai na hora, ao vivo");
        let later = agents_in(&queue, id, std::time::Duration::from_millis(1500));
        assert_eq!(later, live(&["n19"]), "o último, uma vez");
        assert!(started.elapsed() >= AGENT_WINDOW);

        let (_late, late_queue) = attached(&host, id, 8, 8);
        assert_eq!(
            agents_in(&late_queue, id, std::time::Duration::from_millis(100)),
            vec![("n19".to_string(), true)],
            "o guardado, como replay"
        );
        host.kill(id).unwrap();
    }

    /// Fila cheia na hora do evento: o PTY não espera, e o último estado
    /// chega quando a fila esvazia.
    #[test]
    fn a_full_queue_gets_the_last_state_once_it_drains() {
        let (host, id, pty) = sleeping_pty();
        let (outbox, queue) = attached(&host, id, 9, 1);
        outbox
            .try_send(Frame::new(Reply::Ok { seq: 0 }))
            .expect("enche a fila");
        // Se o envio esperasse vaga, estas chamadas travariam o teste: a
        // fila só esvazia lá embaixo.
        publish_agent(id, &pty, agent(1));
        publish_agent(id, &pty, agent(2));
        std::thread::sleep(std::time::Duration::from_millis(200));
        // Esvazia: o que estava lá e, depois, o último estado.
        assert!(matches!(queue.recv().unwrap().header, Reply::Ok { .. }));
        assert_eq!(
            agents_in(&queue, id, std::time::Duration::from_millis(500)),
            live(&["n2"])
        );
        host.kill(id).unwrap();
    }

    /// Com um coalescido pendente, o `attach` não manda o guardado: o fim da
    /// janela entrega uma vez só, a todos (ao vivo).
    #[test]
    fn an_attach_during_a_pending_flush_gets_it_once_from_the_flush() {
        let (host, id, pty) = sleeping_pty();
        for n in 0..=AGENT_BURST {
            publish_agent(id, &pty, agent(n));
        }
        let (_outbox, queue) = attached(&host, id, 3, 8);
        let got = agents_in(&queue, id, std::time::Duration::from_millis(1500));
        assert_eq!(got, live(&[&format!("n{AGENT_BURST}")]));
        host.kill(id).unwrap();
    }

    /// Sem pendente, o `attach` manda o guardado com `replay`, e o evento
    /// seguinte chega ao vivo.
    #[test]
    fn an_attach_replays_the_stored_state_and_then_goes_live() {
        let (host, id, pty) = sleeping_pty();
        publish_agent(id, &pty, agent(1));
        let (_outbox, queue) = attached(&host, id, 4, 8);
        publish_agent(id, &pty, agent(2));
        assert_eq!(
            agents_in(&queue, id, std::time::Duration::from_millis(200)),
            vec![("n1".to_string(), true), ("n2".to_string(), false)]
        );
        host.kill(id).unwrap();
    }

    /// Um PTY com relay rodando `script`, um app ligado com relay e um
    /// `Relay` em voo (numa thread, com `alive` dizendo se o `_cli` vive):
    /// devolve o host, o id e o fim do pedido.
    fn pending_relay(
        script: &str,
        alive: Arc<std::sync::atomic::AtomicBool>,
    ) -> (
        Arc<Host>,
        Uuid,
        Queue,
        std::thread::JoinHandle<Result<RelayAnswer, String>>,
    ) {
        let host = Arc::new(Host::new());
        let id = Uuid::new_v4();
        host.spawn(SpawnSpec {
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: Vec::new(),
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: true,
            creator: 7,
        })
        .unwrap();
        let pty = host.get(id).unwrap();
        let token = crate::relay::hex(&pty.relay.as_ref().unwrap().token);
        // O próprio líder: no Linux, a árvore dele é a do PTY.
        let peer = pty.pid;
        let (outbox, queue) = channel(64);
        host.attach_relay(id, 1, 1, &outbox).unwrap();
        let asking = Arc::clone(&host);
        let waiting = std::thread::spawn(move || {
            let alive = move || alive.load(Ordering::SeqCst);
            asking.relay_within(
                peer,
                &token,
                vec!["pane".into()],
                std::time::Duration::from_secs(30),
                &alive,
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match queue.recv_timeout(left).expect("RelayAsk").header {
                Reply::RelayAsk { .. } => break,
                _ => continue,
            }
        }
        assert_eq!(host.relays_in_flight(), 1);
        std::mem::forget(outbox);
        (host, id, queue, waiting)
    }

    /// Termina em bem menos que o prazo de 30 s, sem vaga presa.
    fn ends_fast(
        host: &Host,
        waiting: std::thread::JoinHandle<Result<RelayAnswer, String>>,
    ) -> String {
        let started = std::time::Instant::now();
        let result = waiting.join().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(host.relays_in_flight(), 0, "a vaga foi solta");
        result.unwrap_err()
    }

    /// L2: o PTY morto com um `Relay` em voo solta a vaga na hora.
    #[test]
    fn killing_the_pty_frees_its_relay_slot() {
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (host, id, _queue, waiting) = pending_relay("sleep 30", alive);
        host.kill(id).unwrap();
        assert_eq!(ends_fast(&host, waiting), RELAY_ENDED);
    }

    /// L2: o PTY que sai sozinho também.
    #[test]
    fn a_pty_that_exits_frees_its_relay_slot() {
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (host, _id, _queue, waiting) = pending_relay("sleep 1", alive);
        assert_eq!(ends_fast(&host, waiting), RELAY_ENDED);
    }

    /// L2: o `_cli` que morre (Ctrl-C, `timeout`) solta a vaga.
    #[test]
    fn a_caller_that_hangs_up_frees_its_relay_slot() {
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (host, id, _queue, waiting) = pending_relay("sleep 30", Arc::clone(&alive));
        alive.store(false, Ordering::SeqCst);
        assert_eq!(ends_fast(&host, waiting), RELAY_GONE);
        host.kill(id).unwrap();
    }

    #[test]
    fn a_trimmed_ring_restarts_at_a_line_start() {
        let ring: VecDeque<u8> = b"[31mmeio\nlinha inteira\n".iter().copied().collect();
        assert_eq!(ring_from_line_start(&ring, true), b"linha inteira\n");
        assert_eq!(
            ring_from_line_start(&ring, false),
            b"[31mmeio\nlinha inteira\n"
        );
    }
}
