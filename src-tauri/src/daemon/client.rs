//! O lado do app: os PTYs do daemon vistos pelas traits `MasterPty`/`Child`
//! do `portable-pty` — a mesma costura do spawn enjaulado do Windows. O
//! `PtyPool` recebe o par `(master, child)` e segue igual: lê, escreve,
//! redimensiona, consulta o grupo em primeiro plano e mata, tudo pelo socket.
//!
//! Uma conexão só para todas as abas. Uma thread lê o socket e entrega cada
//! quadro: resposta vai para quem pediu (pelo `seq`), saída vai para a fila
//! do PTY (pelo id). A fila é sem teto de propósito: a thread que lê nunca
//! pode esperar por uma aba, senão a resposta que outra aba espera fica presa
//! atrás dela (e a escrita da própria aba, que espera resposta, fecharia o
//! ciclo).

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use portable_pty::{Child, ChildKiller, CommandBuilder, ExitStatus, MasterPty, PtySize};
use uuid::Uuid;

use super::protocol::{
    read_frame, write_frame, Frame, Reply, Request, MAX_BODY_BYTES, PROTOCOL_VERSION,
};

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

/// O par que o `PtyPool` recebe, igual ao do spawn enjaulado.
pub type PtyPair = (Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>);

/// O que a thread leitora sabe de um PTY ligado.
struct Route {
    data: Sender<Vec<u8>>,
    exit: Arc<ExitSlot>,
}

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
    waiters: HashMap<u64, Sender<Frame<Reply>>>,
    routes: HashMap<Uuid, Route>,
}

impl State {
    fn finish(&mut self, id: Uuid, code: Option<i32>) {
        if let Some(route) = self.routes.remove(&id) {
            // Soltar `data` é o EOF de quem lê o PTY.
            route.exit.set(code);
        }
    }
}

pub struct DaemonClient {
    out: Mutex<UnixStream>,
    state: Arc<Mutex<State>>,
    next_seq: AtomicU64,
    /// Pid do daemon, do `hello`.
    pub daemon_pid: u32,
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
        | Reply::Error { seq, .. } => Some(*seq),
        Reply::HelloOk { .. } | Reply::Output { .. } | Reply::Exit { .. } => None,
    }
}

/// Entrega um quadro do daemon. Separado da thread para o teste alimentar
/// quadros sem socket.
fn dispatch(state: &Mutex<State>, frame: Frame<Reply>) {
    let mut state = state.lock();
    match frame.header {
        Reply::Output { id } => {
            if let Some(route) = state.routes.get(&id) {
                let _ = route.data.send(frame.body);
            }
        }
        Reply::Exit { id, code } => state.finish(id, code),
        Reply::Attached { seq, id, exited } => {
            // O anel entra na fila ANTES de qualquer `Output` deste PTY: o
            // daemon enfileira os dois nessa ordem e esta thread é uma só.
            if let Some(route) = state.routes.get(&id) {
                if !frame.body.is_empty() {
                    let _ = route.data.send(frame.body);
                }
            }
            // Já tinha saído: o daemon não liga ninguém, e não vem `Exit`.
            if let Some(code) = exited {
                state.finish(id, code);
            }
            if let Some(waiter) = state.waiters.remove(&seq) {
                let _ = waiter.send(Frame::new(Reply::Attached { seq, id, exited }));
            }
        }
        header => {
            if let Some(waiter) = seq_of(&header).and_then(|seq| state.waiters.remove(&seq)) {
                let _ = waiter.send(Frame::with_body(header, frame.body));
            }
        }
    }
}

/// A conexão acabou: quem espera resposta recebe erro, e todo PTY ligado vê
/// EOF e sai sem código (sem o daemon, o processo morre com o terminal).
fn close(state: &Mutex<State>) {
    let mut state = state.lock();
    state.closed = true;
    state.waiters.clear();
    for (_, route) in state.routes.drain() {
        route.exit.set(None);
    }
}

impl DaemonClient {
    /// Conecta e faz o `hello`. Só fala com um daemon do MESMO usuário (peer
    /// cred do kernel), como o daemon só aceita o mesmo usuário.
    pub fn connect(socket: &Path) -> Result<Arc<DaemonClient>, String> {
        let stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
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
            Some(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => return Err(message),
            other => return Err(format!("hello sem resposta válida: {other:?}")),
        };
        input
            .get_ref()
            .set_read_timeout(None)
            .map_err(|e| e.to_string())?;

        let state: Arc<Mutex<State>> = Arc::default();
        let reader_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("tyba-daemon-client".into())
            .spawn(move || {
                while let Ok(Some(frame)) = read_frame::<Reply>(&mut input) {
                    dispatch(&reader_state, frame);
                }
                close(&reader_state);
            })
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(DaemonClient {
            out: Mutex::new(out),
            state,
            next_seq: AtomicU64::new(1),
            daemon_pid,
        }))
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().closed
    }

    /// Manda um pedido e espera a resposta dele. `Reply::Error` vira `Err`.
    fn request(
        &self,
        build: impl FnOnce(u64) -> Request,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<Reply, String> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut state = self.state.lock();
            if state.closed {
                return Err("a conexão com o daemon caiu".into());
            }
            state.waiters.insert(seq, tx);
        }
        let sent = write_frame(&mut *self.out.lock(), &Frame::with_body(build(seq), body));
        if let Err(e) = sent {
            self.state.lock().waiters.remove(&seq);
            return Err(e.to_string());
        }
        match rx.recv_timeout(timeout) {
            Ok(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => Err(message),
            Ok(frame) => Ok(frame.header),
            Err(_) => {
                self.state.lock().waiters.remove(&seq);
                Err("o daemon não respondeu".into())
            }
        }
    }

    /// Sobe `cmd` num PTY do daemon e já liga a saída dele. O id é o da
    /// sessão. O env vai INTEIRO (o do daemon nunca vaza para o processo), e
    /// o `cmd` chega aqui já montado — com a `Sandbox` aplicada pelo app.
    pub fn spawn(
        self: &Arc<Self>,
        id: Uuid,
        cmd: &CommandBuilder,
        size: PtySize,
    ) -> Result<PtyPair, String> {
        let argv = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or("argumento que não é UTF-8")?;
        if argv.is_empty() {
            return Err("spawn sem comando".into());
        }
        let env = cmd
            .iter_full_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let cwd = match cmd.get_cwd() {
            Some(dir) => Some(dir.to_str().ok_or("pasta que não é UTF-8")?.to_string()),
            None => None,
        };
        let pid = match self.request(
            |seq| Request::Spawn {
                seq,
                id,
                argv,
                env,
                cwd,
                cols: size.cols,
                rows: size.rows,
            },
            Vec::new(),
            SPAWN_TIMEOUT,
        )? {
            Reply::Spawned { pid, .. } => pid,
            other => return Err(format!("spawn: resposta inesperada {other:?}")),
        };

        // A rota existe antes do `attach`: o anel chega junto com a resposta.
        let (data, output) = std::sync::mpsc::channel();
        let exit = Arc::new(ExitSlot::default());
        self.state.lock().routes.insert(
            id,
            Route {
                data,
                exit: Arc::clone(&exit),
            },
        );
        let attached = self.request(|seq| Request::Attach { seq, id }, Vec::new(), REPLY_TIMEOUT);
        if let Err(e) = attached {
            self.state.lock().routes.remove(&id);
            let _ = self.kill(id);
            return Err(e);
        }

        let master = DaemonMaster {
            client: Arc::clone(self),
            id,
            size: Mutex::new(size),
            output: Mutex::new(Some(output)),
            writer_taken: AtomicBool::new(false),
        };
        let child = DaemonChild {
            client: Arc::clone(self),
            id,
            pid,
            exit,
        };
        Ok((Box::new(master), Box::new(child)))
    }

    /// Mata o grupo inteiro pelo daemon (princípio 9). É o daemon que sabe se
    /// o processo já foi colhido: o app nunca sinaliza o pid sozinho.
    fn kill(&self, id: Uuid) -> Result<(), String> {
        self.request(|seq| Request::Kill { seq, id }, Vec::new(), REPLY_TIMEOUT)
            .map(|_| ())
    }

    fn query(&self, id: Uuid) -> Option<(Option<u32>, Option<bool>)> {
        match self.request(|seq| Request::Query { seq, id }, Vec::new(), QUERY_TIMEOUT) {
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
}

impl DaemonMaster {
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
/// fila (o `Exit`, ou a conexão caindo) é o EOF.
struct DaemonReader {
    output: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    at: usize,
}

impl Read for DaemonReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.at >= self.pending.len() {
            match self.output.recv() {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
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

/// Liga o app ao daemon: conecta no que já serve, ou sobe um (`setsid`, fora
/// do grupo do app) e espera ele publicar o socket.
pub fn connect_or_start(socket: &Path) -> Result<Arc<DaemonClient>, String> {
    if let Ok(client) = DaemonClient::connect(socket) {
        return Ok(client);
    }
    start_daemon()?;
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

    fn routed(state: &Mutex<State>, id: Uuid) -> (Receiver<Vec<u8>>, Arc<ExitSlot>) {
        let (data, output) = std::sync::mpsc::channel();
        let exit = Arc::new(ExitSlot::default());
        state.lock().routes.insert(
            id,
            Route {
                data,
                exit: Arc::clone(&exit),
            },
        );
        (output, exit)
    }

    fn reader(output: Receiver<Vec<u8>>) -> DaemonReader {
        DaemonReader {
            output,
            pending: Vec::new(),
            at: 0,
        }
    }

    #[test]
    fn the_ring_comes_before_new_output_and_exit_is_eof() {
        let state = Mutex::new(State::default());
        let id = Uuid::new_v4();
        let (output, exit) = routed(&state, id);
        let (waiter, answer) = std::sync::mpsc::channel();
        state.lock().waiters.insert(7, waiter);

        dispatch(
            &state,
            Frame::with_body(
                Reply::Attached {
                    seq: 7,
                    id,
                    exited: None,
                },
                b"anel ".to_vec(),
            ),
        );
        dispatch(
            &state,
            Frame::with_body(Reply::Output { id }, b"novo".to_vec()),
        );
        dispatch(&state, Frame::new(Reply::Exit { id, code: Some(4) }));

        assert!(matches!(
            answer.try_recv().unwrap().header,
            Reply::Attached { seq: 7, .. }
        ));
        let mut seen = String::new();
        reader(output).read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "anel novo");
        assert_eq!(exit.get(), Some(Some(4)));
    }

    #[test]
    fn a_process_that_exited_before_attach_ends_with_the_ring() {
        let state = Mutex::new(State::default());
        let id = Uuid::new_v4();
        let (output, exit) = routed(&state, id);
        dispatch(
            &state,
            Frame::with_body(
                Reply::Attached {
                    seq: 1,
                    id,
                    exited: Some(Some(0)),
                },
                b"fim".to_vec(),
            ),
        );
        let mut seen = String::new();
        reader(output).read_to_string(&mut seen).unwrap();
        assert_eq!(seen, "fim");
        assert_eq!(exit.get(), Some(Some(0)));
        assert!(state.lock().routes.is_empty());
    }

    #[test]
    fn replies_go_to_who_asked_and_output_to_its_own_pty() {
        let state = Mutex::new(State::default());
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let (out_a, _) = routed(&state, a);
        let (out_b, _) = routed(&state, b);
        let (w1, r1) = std::sync::mpsc::channel();
        let (w2, r2) = std::sync::mpsc::channel();
        state.lock().waiters.insert(1, w1);
        state.lock().waiters.insert(2, w2);

        dispatch(
            &state,
            Frame::with_body(Reply::Output { id: b }, b"b".to_vec()),
        );
        dispatch(
            &state,
            Frame::new(Reply::Error {
                seq: 2,
                message: "não".into(),
            }),
        );
        dispatch(&state, Frame::new(Reply::Ok { seq: 1 }));
        dispatch(
            &state,
            Frame::with_body(Reply::Output { id: a }, b"a".to_vec()),
        );
        // Saída de PTY que ninguém ligou é descartada, sem travar nada.
        dispatch(
            &state,
            Frame::with_body(Reply::Output { id: Uuid::new_v4() }, b"?".to_vec()),
        );

        assert!(matches!(
            r1.try_recv().unwrap().header,
            Reply::Ok { seq: 1 }
        ));
        assert!(matches!(
            r2.try_recv().unwrap().header,
            Reply::Error { seq: 2, .. }
        ));
        assert_eq!(out_a.try_recv().unwrap(), b"a");
        assert_eq!(out_b.try_recv().unwrap(), b"b");
        assert!(state.lock().waiters.is_empty());
    }

    #[test]
    fn a_dropped_connection_ends_every_pty_and_every_wait() {
        let state = Mutex::new(State::default());
        let id = Uuid::new_v4();
        let (output, exit) = routed(&state, id);
        let (waiter, answer) = std::sync::mpsc::channel();
        state.lock().waiters.insert(9, waiter);

        close(&state);

        assert!(state.lock().closed);
        assert!(answer.recv().is_err());
        assert_eq!(reader(output).read(&mut [0u8; 8]).unwrap(), 0);
        assert_eq!(exit.get(), Some(None));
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
        // O primeiro código vale: um `close` depois do `Exit` não apaga.
        setter.set(None);
        assert_eq!(waiting.join().unwrap(), Some(2));
        assert_eq!(setter.get(), Some(Some(2)));
    }
}
