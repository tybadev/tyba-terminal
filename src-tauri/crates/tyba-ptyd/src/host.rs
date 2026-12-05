//! Os PTYs que o daemon segura: abre o processo, lê os bytes, guarda um anel
//! dos mais recentes e repassa a quem está ligado. Nada aqui grava em disco
//! (princípio 10): o anel vive e morre na memória do daemon.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;

use parking_lot::Mutex;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use uuid::Uuid;

use super::protocol::{Frame, Opaque, PtyInfo, Reply, Sweep};
use crate::process_group::kill_process_group;
use crate::session_kill::{self, Leader};

/// Quanto da saída recente fica para quem religar. A tela e o histórico de
/// 1000 linhas do app cabem com folga.
pub const RING_BYTES: usize = 1024 * 1024;
const READ_BUF: usize = 8 * 1024;
const REAP_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// Escritas na fila de um PTY. A conexão é uma só para todas as abas: um
/// PTY que não lê a entrada não pode travar a escrita (nem o kill) das outras.
const INPUT_QUEUE: usize = 256;

/// Quem recebe a saída: a fila de saída de uma conexão.
pub type Outbox = SyncSender<Frame<Reply>>;

struct Output {
    ring: VecDeque<u8>,
    /// O anel já descartou bytes do começo: o primeiro pedaço pode ser meia
    /// sequência de escape.
    trimmed: bool,
    subscribers: HashMap<u64, Subscriber>,
    exited: Option<Option<i32>>,
    /// Bytes que o PTY já escreveu desde que nasceu: a posição do fim do anel.
    written: u64,
    /// Até onde (em `written`) a saída já foi entregue a quem desligou (D4):
    /// o app que volta reprocessa isso sem gravar nem avisar de novo.
    seen: u64,
}

/// Quem está ligado: a fila e até onde (em `written`) ela já recebeu. O lock
/// do `delivered` cobre o envio inteiro: quem desliga espera o pedaço em
/// curso e lê a posição exata do último que entrou na fila.
struct Subscriber {
    outbox: Outbox,
    delivered: Arc<Mutex<Delivery>>,
}

/// Até onde a fila recebeu e se ela ainda recebe. Fechada pelo
/// [`unsubscribe`] sob o mesmo lock em que lê `pos`: o `pump` que pegou o
/// assinante antes do desligamento e só chega ao envio depois não põe mais
/// nada na fila — senão o pedaço iria ao app sem contar como visto, e o
/// próximo app o reprocessaria (bloco duplicado).
struct Delivery {
    pos: u64,
    open: bool,
}

/// Põe `frame` na fila se ela ainda recebe. `false` só quando a fila caiu
/// (a conexão fechou): quem chama desliga o assinante.
fn deliver(delivery: &Mutex<Delivery>, outbox: &Outbox, frame: Frame<Reply>, end: u64) -> bool {
    let mut delivery = delivery.lock();
    if !delivery.open {
        return true;
    }
    let sent = outbox.send(frame).is_ok();
    if sent {
        delivery.pos = end;
    }
    sent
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
    /// A sessão POSIX que o líder abriu, quando o `sweep` pede varredura.
    /// Enquanto o líder não é colhido (`ChildSlot::reaped`), o número dele —
    /// que é o SID — não volta para processo nenhum. Por isso, com `sid`, a
    /// saída natural NÃO colhe: o líder segue zumbi até o kill, que ainda
    /// varre a sessão (como o app faz sem daemon).
    sid: Option<u32>,
}

impl Pty {
    fn exit_sweep(&self) -> Option<u32> {
        self.sid.filter(|_| self.sweep == Sweep::OnKillAndExit)
    }
}

#[derive(Default)]
pub struct Host {
    ptys: Mutex<HashMap<Uuid, Arc<Pty>>>,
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
}

fn not_found(id: Uuid) -> String {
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
        // O env é o que o app mandou, inteiro. O do daemon não vaza.
        cmd.env_clear();
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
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
                seen: 0,
            }),
            meta,
            sweep,
            label: Mutex::new(label),
            sid,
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
        let spawned = std::thread::Builder::new()
            .name(format!("daemon-in-{id}"))
            .spawn(move || feed(writer, queue))
            .and_then(|_| {
                std::thread::Builder::new()
                    .name(format!("daemon-pty-{id}"))
                    .spawn(move || pump(id, &pumped, reader))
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
    /// é o da aba.
    pub fn set_label(&self, id: Uuid, label: Option<String>) -> Result<(), String> {
        *self.get(id)?.label.lock() = crate::protocol::clean_label(label);
        Ok(())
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
        Ok(())
    }

    /// Todos, para o "Encerrar todas as sessões".
    pub fn kill_all(&self) {
        let all: Vec<_> = self.ptys.lock().drain().map(|(_, pty)| pty).collect();
        for pty in all {
            kill_tree(&pty);
        }
    }

    pub fn list(&self) -> Vec<PtyInfo> {
        let mut out: Vec<PtyInfo> = self
            .ptys
            .lock()
            .iter()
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
    /// mesmo lock que a leitura usa para repassar.
    pub fn attach(&self, id: Uuid, seq: u64, conn: u64, outbox: &Outbox) -> Result<(), String> {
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
            let delivered = Arc::new(Mutex::new(Delivery {
                pos: output.written,
                open: true,
            }));
            output.subscribers.insert(
                conn,
                Subscriber {
                    outbox: outbox.clone(),
                    delivered,
                },
            );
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
    }

    /// A conexão caiu: sai de todo PTY em que estava ligada. O que a fila
    /// dela levou conta como visto, como no `detach` — um app que caiu pode
    /// não ter processado o fim (D6).
    pub fn drop_connection(&self, conn: u64) {
        let all: Vec<_> = self.ptys.lock().values().cloned().collect();
        for pty in all {
            unsubscribe(&pty, conn, None);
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

/// Fora do lock da saída enquanto espera o envio em curso: o `pump` que
/// falha no envio pega esse lock para desligar o assinante. `processed` nunca
/// passa do que foi entregue nem recua o visto de um app anterior.
fn unsubscribe(pty: &Pty, conn: u64, processed: Option<u64>) {
    let Some(subscriber) = pty.output.lock().subscribers.remove(&conn) else {
        return;
    };
    let delivered = close_delivery(&subscriber.delivered);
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

/// Lê o PTY até fechar e entrega cada pedaço a quem está ligado, ESPERANDO
/// vaga na fila de cada um — nada se perde, e quem não dá conta segura a
/// leitura deste PTY (o processo para de escrever, como num terminal comum).
/// O app tem uma conexão por PTY, então a espera de uma aba nunca segura a
/// saída de outra. Fila que fechou (conexão caiu) desliga o assinante.
///
/// A espera acontece FORA do lock da saída: `attach`, `list` e o resto
/// seguem andando enquanto um assinante lento segura este PTY. Quem se liga
/// depois do recorte recebe o pedaço pelo anel, e não de novo aqui.
fn pump(id: Uuid, pty: &Pty, mut reader: Box<dyn Read + Send>) {
    let mut buf = [0u8; READ_BUF];
    loop {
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
        for (conn, outbox, delivered) in subscribers {
            let frame = Frame::with_body(Reply::Output { id }, buf[..n].to_vec());
            if !deliver(&delivered, &outbox, frame, end) {
                pty.output.lock().subscribers.remove(&conn);
            }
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
    for outbox in subscribers {
        let _ = outbox.send(Frame::new(Reply::Exit { id, code }));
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

    /// D6 fatia 3: o `pump` pegou o assinante antes do `detach` e só chega
    /// ao envio depois. O pedaço não pode ir à fila: o `detach` já disse até
    /// onde ela foi, e o que entrasse agora voltaria como não visto.
    #[test]
    fn a_chunk_late_for_a_closed_delivery_does_not_reach_the_queue() {
        let (outbox, queue) = std::sync::mpsc::sync_channel(4);
        let delivery = Mutex::new(Delivery { pos: 3, open: true });
        let id = Uuid::new_v4();
        assert!(deliver(
            &delivery,
            &outbox,
            Frame::with_body(Reply::Output { id }, b"um".to_vec()),
            5
        ));
        assert_eq!(close_delivery(&delivery), 5);
        assert!(deliver(
            &delivery,
            &outbox,
            Frame::with_body(Reply::Output { id }, b"dois".to_vec()),
            9
        ));
        assert_eq!(
            queue.try_iter().count(),
            1,
            "só o pedaço de antes do detach"
        );
        assert_eq!(delivery.lock().pos, 5);
    }

    #[test]
    fn a_queue_that_fell_drops_the_subscriber() {
        let (outbox, queue) = std::sync::mpsc::sync_channel(4);
        drop(queue);
        let delivery = Mutex::new(Delivery { pos: 0, open: true });
        let frame = Frame::with_body(Reply::Output { id: Uuid::new_v4() }, b"x".to_vec());
        assert!(!deliver(&delivery, &outbox, frame, 1));
        assert_eq!(delivery.lock().pos, 0);
    }

    #[test]
    fn the_ring_keeps_only_the_most_recent_bytes() {
        let mut output = Output {
            ring: VecDeque::new(),
            trimmed: false,
            subscribers: HashMap::new(),
            exited: None,
            written: 0,
            seen: 0,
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
    fn a_trimmed_ring_restarts_at_a_line_start() {
        let ring: VecDeque<u8> = b"[31mmeio\nlinha inteira\n".iter().copied().collect();
        assert_eq!(ring_from_line_start(&ring, true), b"linha inteira\n");
        assert_eq!(
            ring_from_line_start(&ring, false),
            b"[31mmeio\nlinha inteira\n"
        );
    }
}
