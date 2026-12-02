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
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use portable_pty::{Child, ChildKiller, CommandBuilder, ExitStatus, MasterPty, PtySize};
use uuid::Uuid;

use super::protocol::{
    read_frame, write_frame, Frame, Opaque, PtyInfo, Reply, Request, Sweep, MAX_BODY_BYTES,
    PROTOCOL_VERSION,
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

/// O par que o `PtyPool` recebe, igual ao do spawn enjaulado.
pub type PtyPair = (Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>);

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
}

pub struct DaemonClient {
    socket: PathBuf,
    out: Arc<Mutex<UnixStream>>,
    state: Arc<Mutex<State>>,
    next_seq: AtomicU64,
    spawn_timeout: Duration,
    /// Pid do daemon, do `hello`.
    pub daemon_pid: u32,
    /// Uma reabertura da conexão de controle de cada vez ([`DaemonClient::reopen`]).
    reopening: Mutex<()>,
    /// Este cliente, para matar os órfãos fora de quem pediu a reabertura.
    me: std::sync::Weak<DaemonClient>,
}

impl std::fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonClient")
            .field("daemon_pid", &self.daemon_pid)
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
        | Reply::SpawnAborted { seq, .. } => Some(*seq),
        Reply::HelloOk { .. } | Reply::Output { .. } | Reply::Exit { .. } => None,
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
    let mut state = state.lock();
    state.closed = true;
    let spawns: Vec<(u64, Uuid)> = state
        .waiters
        .drain()
        .filter_map(|(seq, (_, spawn))| spawn.map(|id| (seq, id)))
        .collect();
    state.late_kill.extend(spawns);
}

/// Começo do erro de um daemon vivo que fala outra versão do protocolo.
const OTHER_VERSION: &str = "o daemon que está servindo é de outra versão";

/// Conecta e faz o `hello`. Só fala com um daemon do MESMO usuário (peer
/// cred do kernel), como o daemon só aceita o mesmo usuário.
fn open(socket: &Path) -> Result<(UnixStream, BufReader<UnixStream>, u32), String> {
    handshake(UnixStream::connect(socket).map_err(|e| e.to_string())?)
}

/// O `hello` numa conexão já aberta (ver [`open`]).
fn handshake(stream: UnixStream) -> Result<(UnixStream, BufReader<UnixStream>, u32), String> {
    let own_uid = unsafe { libc::getuid() };
    let trusted = crate::hook_ipc::peercred::peer_cred(&stream)
        .is_some_and(|cred| crate::hook_ipc::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err("o socket do daemon não é deste usuário".into());
    }
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let mut input = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    input
        .get_ref()
        .set_read_timeout(Some(HELLO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let mut out = stream;
    write_frame(
        &mut out,
        &Frame::new(Request::Hello {
            v: PROTOCOL_VERSION,
        }),
    )
    .map_err(|e| e.to_string())?;
    let daemon_pid = match read_frame::<Reply>(&mut input).map_err(|e| e.to_string())? {
        Some(Frame {
            header: Reply::HelloOk { v, pid },
            ..
        }) if v == PROTOCOL_VERSION => pid,
        // O daemon só recusa o `hello` por versão.
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => return Err(format!("{OTHER_VERSION}: {message}")),
        Some(Frame {
            header: Reply::HelloOk { v, .. },
            ..
        }) => return Err(format!("{OTHER_VERSION}: v{v}")),
        other => return Err(format!("hello sem resposta válida: {other:?}")),
    };
    input
        .get_ref()
        .set_read_timeout(None)
        .map_err(|e| e.to_string())?;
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
            while let Ok(Some(frame)) = read_frame::<Reply>(&mut input) {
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
    wake: Weak<SyncSender<Vec<u8>>>,
}

/// A conexão de dados de um PTY: `attach` (o anel volta na resposta e entra
/// na frente da fila) e, depois, a saída dele até o `Exit`. Cada pedaço
/// espera vaga na fila do leitor; o `Exit` (ou a queda da conexão) solta a
/// fila, que é o EOF. O `Ok` do `Detach` também solta a fila, mas sem dar o
/// processo por encerrado: ele segue vivo no daemon.
fn attach(socket: &Path, id: Uuid) -> Result<Attachment, String> {
    let (mut out, mut input, _) = open(socket)?;
    write_frame(&mut out, &Frame::new(Request::Attach { seq: 1, id }))
        .map_err(|e| e.to_string())?;
    input
        .get_ref()
        .set_read_timeout(Some(REPLY_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let (ring, exited, seen, lost, start) =
        match read_frame::<Reply>(&mut input).map_err(|e| e.to_string())? {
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
            }) => return Err(message),
            other => return Err(format!("attach sem resposta válida: {other:?}")),
        };
    input
        .get_ref()
        .set_read_timeout(None)
        .map_err(|e| e.to_string())?;

    let (data, output) = std::sync::mpsc::sync_channel(OUTPUT_CHUNKS);
    // A única ponta forte é da thread abaixo: a fila fecha (EOF) com ela.
    let data = Arc::new(data);
    let cut = Arc::new(AtomicBool::new(false));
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
        wake: Arc::downgrade(&data),
    };
    // Já tinha saído: o daemon não liga ninguém, e não vem `Exit`.
    if let Some(code) = exited {
        exit.set(code);
        return Ok(attachment);
    }
    std::thread::Builder::new()
        .name(format!("tyba-daemon-pty-{id}"))
        .spawn(move || {
            let _out = out;
            while let Ok(Some(frame)) = read_frame::<Reply>(&mut input) {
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
                    // continua vivo — a fila fecha sem `Exit`.
                    Reply::Ok { .. } => return,
                    _ => {}
                }
            }
            // Conexão caiu sem `Exit` (o daemon morreu): o terminal foi junto.
            exit.set(None);
        })
        .map_err(|e| e.to_string())?;
    Ok(attachment)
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
    pub fn connect(socket: &Path) -> Result<Arc<DaemonClient>, String> {
        Self::connect_with(socket, SPAWN_TIMEOUT)
    }

    /// `connect` com o teto do `spawn` na mão (o teste do `spawn` atrasado).
    pub(crate) fn connect_with(
        socket: &Path,
        spawn_timeout: Duration,
    ) -> Result<Arc<DaemonClient>, String> {
        let (out, input, daemon_pid) = open(socket)?;
        let out = Arc::new(Mutex::new(out));
        let state: Arc<Mutex<State>> = Arc::default();
        listen(input, Arc::clone(&state), Arc::clone(&out))?;
        Ok(Arc::new_cyclic(|me| DaemonClient {
            socket: socket.to_path_buf(),
            out,
            state,
            next_seq: AtomicU64::new(1),
            spawn_timeout,
            daemon_pid,
            reopening: Mutex::new(()),
            me: me.clone(),
        }))
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }

    /// A conexão de controle caiu com o daemon vivo (D6): sem ela nenhuma
    /// aba escreveria nem morreria, e cada PTY ficaria órfão lá. Abre outra
    /// no MESMO daemon (o pid do `hello` confere), com teto, e manda matar
    /// numa thread à parte os `spawn` que ficaram sem resposta na velha —
    /// nada de rede com a trava da reabertura presa, nem esperando kill na
    /// thread de quem pediu (que pode segurar o lock do pool).
    fn reopen(&self) -> Result<(), String> {
        {
            let _one = self.reopening.lock();
            if !self.state.lock().closed {
                return Ok(());
            }
            // O `hello` tem o teto dele (`HELLO_TIMEOUT`).
            let stream = super::previous::connect_within(&self.socket, REOPEN_TIMEOUT)?;
            let (out, input, pid) = handshake(stream)?;
            if pid != self.daemon_pid {
                return Err("outro daemon serve no socket agora".into());
            }
            *self.out.lock() = out;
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
                REPLY_TIMEOUT,
                None,
            );
            if killed.is_ok() {
                self.state.lock().late_kill.remove(&seq);
            }
        }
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

    /// [`DaemonClient::request`] sem reabrir a conexão caída.
    fn send(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
        late_kill: Option<Uuid>,
    ) -> Result<Reply, Failure> {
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
            }) => Err(Failure::Refused(message)),
            Ok(Frame {
                header: Reply::SpawnAborted { message, .. },
                ..
            }) => Err(Failure::Uncertain(message)),
            Ok(frame) => Ok(frame.header),
            Err(why) => Err(Failure::Uncertain(why)),
        }
    }

    /// Sobe `cmd` num PTY do daemon e já liga a saída dele. O id é o da
    /// sessão. O env vai INTEIRO (o do daemon nunca vaza para o processo), e
    /// o `cmd` chega aqui já montado — com a `Sandbox` aplicada pelo app. O
    /// token do pane, se houver, vai também como metadado (D5). `sweep` diz
    /// se o daemon varre a sessão POSIX inteira (sessão do Orbit).
    pub fn spawn(
        self: &Arc<Self>,
        id: Uuid,
        cmd: &CommandBuilder,
        size: PtySize,
        sweep: Sweep,
    ) -> Result<PtyPair, Failure> {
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
            },
            Vec::new(),
            self.spawn_timeout,
            Some(id),
        )? {
            Reply::Spawned { pid, .. } => pid,
            other => {
                let _ = self.kill(id);
                return Err(Failure::Uncertain(format!(
                    "spawn: resposta inesperada {other:?}"
                )));
            }
        };

        // Nasceu: daqui em diante, falhar é matar — e nunca subir de novo.
        let attachment = attach(&self.socket, id).map_err(|e| {
            let _ = self.kill(id);
            Failure::Uncertain(format!("attach: {e}"))
        })?;
        Ok(self.pair(id, pid, size, attachment))
    }

    fn pair(self: &Arc<Self>, id: Uuid, pid: Option<u32>, size: PtySize, a: Attachment) -> PtyPair {
        let master = DaemonMaster {
            client: Arc::clone(self),
            id,
            size: Mutex::new(size),
            output: Mutex::new(Some(a.output)),
            writer_taken: AtomicBool::new(false),
            data: a.data,
            start: a.start,
            cut: a.cut,
            wake: a.wake,
        };
        let child = DaemonChild {
            client: Arc::clone(self),
            id,
            pid,
            exit: a.exit,
        };
        (Box::new(master), Box::new(child))
    }

    /// Os PTYs que o daemon segura agora.
    pub fn list(&self) -> Result<Vec<PtyInfo>, String> {
        match self.request(|seq| Request::List { seq }, Vec::new(), REPLY_TIMEOUT, None) {
            Ok(Reply::Ptys { ptys, .. }) => Ok(ptys),
            Ok(other) => Err(format!("list: resposta inesperada {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Religa um PTY que seguiu vivo no daemon com o app fechado (D4): mesmo
    /// id, sem spawn. A saída começa pelo anel.
    pub fn reattach(self: &Arc<Self>, info: &PtyInfo) -> Result<Reattached, String> {
        let attachment = attach(&self.socket, info.id)?;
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

    /// Mata o grupo inteiro pelo daemon (princípio 9). É o daemon que sabe se
    /// o processo já foi colhido: o app nunca sinaliza o pid sozinho.
    pub(crate) fn kill(&self, id: Uuid) -> Result<(), String> {
        self.request(
            |seq| Request::Kill { seq, id },
            Vec::new(),
            REPLY_TIMEOUT,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// Roda sob o lock do pool: com a conexão caída, "não sei" na hora, sem
    /// reabrir (quem reabre é o próximo pedido de fora do lock).
    fn query(&self, id: Uuid) -> Option<(Option<u32>, Option<bool>)> {
        match self.send(
            |seq| Request::Query { seq, id },
            Vec::new(),
            QUERY_TIMEOUT,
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
    cut: Arc<AtomicBool>,
    wake: Weak<SyncSender<Vec<u8>>>,
}

impl DaemonMaster {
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
    pub fn detach(&self, processed: Option<u64>) -> Result<(), String> {
        let request = Frame::new(Request::Detach {
            seq: 2,
            id: self.id,
            processed,
        });
        write_frame(&mut *self.data.lock(), &request).map_err(|e| e.to_string())
    }

    /// `ECHO` do termios do PTY, perguntado ao daemon (ver
    /// [`crate::pty::PtyPool::line_echo`]).
    pub fn line_echo(&self) -> Option<bool> {
        self.client.query(self.id)?.1
    }
}

impl MasterPty for DaemonMaster {
    fn resize(&self, size: PtySize) -> Result<(), anyhow::Error> {
        self.client
            .request(
                |seq| Request::Resize {
                    seq,
                    id: self.id,
                    cols: size.cols,
                    rows: size.rows,
                },
                Vec::new(),
                REPLY_TIMEOUT,
                None,
            )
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

    fn process_group_leader(&self) -> Option<libc::pid_t> {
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
                REPLY_TIMEOUT,
                None,
            )
            .map_err(std::io::Error::other)?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// O `Child` de um PTY do daemon. O pid é real (mesma máquina): serve ao
/// prober, ao `leader_pid` e à pausa. Matar, porém, só pelo daemon.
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

/// Liga o app ao daemon: conecta no que já serve, ou sobe um (`setsid`, fora
/// do grupo do app) e espera ele publicar o socket.
pub fn connect_or_start(socket: &Path) -> Result<Arc<DaemonClient>, String> {
    connect_or_start_with(socket, start_daemon)
}

/// [`connect_or_start`] com o jeito de subir o daemon na mão (o teste não
/// sobe o próprio binário).
fn connect_or_start_with(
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

/// A chave do D2: só no TYBA Dev e só com `TYBA_DAEMON=1`.
pub fn enabled() -> bool {
    crate::profile::IS_DEV && std::env::var("TYBA_DAEMON").as_deref() == Ok("1")
}

#[cfg(test)]
mod tests {
    use super::*;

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
            client.spawn(id, &true_cmd(), PtySize::default(), Sweep::Never),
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
        let _ = client.spawn(id, &true_cmd(), PtySize::default(), Sweep::Never);
        wait_closed(&client);
        client.list().expect("reabre e lista");
        assert_eq!(kills.recv_timeout(Duration::from_secs(5)), Ok(id));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(late_kills(&client), vec![id]);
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
