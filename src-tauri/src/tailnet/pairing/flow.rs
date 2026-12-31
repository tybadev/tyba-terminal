//! O fluxo do pareamento (T4), sobre uma conexão já aberta (o T5 entrega a
//! que chega; o T7 disca a que sai).
//!
//! 1. **WhoIs** ([`super::check_peer`]): tag, compartilhado ou outra pessoa →
//!    recusa sem ler nem escrever um byte (a janela continua aberta).
//! 2. **Janela** ([`Window`]): aberta à mão no lado que atende, vale
//!    [`WINDOW`] e **um** handshake: a primeira msg 1 a fecha, dê certo ou não
//!    (requisito do gate do T3; ver `noise.rs`). Tentar de novo é abrir outra.
//!    O prazo é **absoluto** e vale para o handshake inteiro até o SAS: cada
//!    leitura recalcula quanto falta (um par que pinga bytes devagar não o
//!    estica), e a msg 1 que chega depois dele é recusada. [`Window::close`]
//!    cancela a janela: nenhuma tentativa nova passa e a que está em curso
//!    tem a conexão derrubada.
//! 3. **Noise XX** com compromisso, que dá o [`Sas`] aos dois lados.
//! 4. **Confirmação dos dois lados** ([`Confirmation`]): cada lado manda
//!    `CONFIRM` pelo canal cifrado quando o próprio dono confirma, e só grava
//!    quando tem as duas — a do dono **e** a do outro lado. Cancelar manda
//!    `CANCEL`. Sem as duas em [`CONFIRM_TIMEOUT`], acaba sem gravar. O
//!    [`Control`] que confirma **só nasce no SAS** (o `on_sas` o recebe):
//!    não existe confirmação anterior ao código mostrado, e o de uma
//!    tentativa não vale em outra. Se o envio do último `CONFIRM` falha, não
//!    grava (o outro lado não o recebeu).
//!
//! **Versão e nome (T7b).** Logo depois do XX, antes do SAS, cada lado manda
//! pelo canal cifrado um `HELLO` com a versão do pareamento
//! ([`PAIR_VERSION`]) e o nome que o dono deu ao aparelho ([`Ctx::label`],
//! escolha 4 do quadro), e só mostra o código depois de ler o `HELLO` do
//! outro. A versão 1 (T4) não tinha `HELLO`: o primeiro byte depois do XX era
//! a confirmação. Por isso a mudança **falha fechada nos dois sentidos**: o
//! lado antigo lê o `HELLO` como mensagem fora do protocolo e acaba em
//! `protocol` (mandando `CANCEL`, sem gravar); o lado novo, que lê um
//! `CONFIRM`/`CANCEL` (ou um `HELLO` de outra versão) no lugar do `HELLO`,
//! acaba em [`Failure::PeerVersion`]. Ninguém grava, e o código só aparece
//! quando os dois falam a mesma versão. O nome do par é texto não confiável:
//! passa pelo [`device_label`] inteiro ou o pareamento acaba em `protocol`.
//!
//! Toda saída que não é o pareamento gravado é uma [`Failure`] com código
//! para a tela: nada acaba calado. `Closed` (EOF entre quadros) **não** é fim
//! proposital (pode ser um intermediário cortando): vira falha de canal.
//!
//! **Direção (mão única).** Quem disca ([`initiate`]) pediu acesso e grava o
//! outro como [`Access::Outgoing`]; quem atende na janela ([`respond`])
//! deixou e grava [`Access::Incoming`]. A direção sai do papel deste lado,
//! que a pessoa escolheu daqui (discar ou abrir a janela), e não vai no
//! protocolo: o par não tem como pedir outra. Um lado de antes da mão única
//! grava `Both` lá, mas cada lado só confere a própria lista.
//!
//! Se a conexão cai depois de um lado gravar e antes de o outro receber a
//! última confirmação, só um lado fica pareado; o outro mostra a falha e a
//! pessoa pareia de novo (o novo substitui o antigo).
//!
//! Cancelar durante o handshake (antes do SAS) é fechar a conexão: no lado
//! que atende, [`Window::close`]; no que disca, quem chama derruba a conexão
//! (um `try_clone` dela, guardado antes).
//!
//! **Fim da confirmação:** quem acaba fecha só a escrita (o outro lado lê o
//! que foi mandado e depois EOF) e segue lendo até o EOF do outro lado, por
//! no máximo [`LINGER`], antes de fechar tudo. Sem isso, o lado que cancela
//! fechava a conexão inteira logo depois do `CANCEL`, e um `CONFIRM` do outro
//! lado ainda a caminho quebrava na escrita (`EPIPE`, ou o `RST` do TCP, que
//! ainda descarta o `CANCEL` não lido): a tela de lá mostrava falha de canal
//! em vez de "o outro lado cancelou" (bug `tailnet-pairing-cancel-instavel`).
//! E o lado cujo `CONFIRM` não sai lê o canal até o EOF (por até [`LINGER`])
//! antes de dizer falha de canal: o `CANCEL` do outro lado vem antes do EOF,
//! mas o auxiliar Go não fecha só metade (no EOF de um lado, o `pump` dele
//! fecha a conexão inteira), então a escrita daqui pode quebrar antes de a
//! leitura chegar ao `CANCEL`.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::super::identity::DeviceKey;
use super::super::noise::{self, Binding, Paired, PairingWindow, Sas};
use super::super::state::{PeerInfo, SelfInfo};
use super::{check_peer, device_label, Access, Device, Pairings, Refusal, VerifiedPeer};

/// Quanto a janela fica aberta.
pub const WINDOW: Duration = Duration::from_secs(120);
/// Quanto os dois donos têm para confirmar depois do SAS.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
/// Prazo do handshake inteiro (msg 1 até o SAS), contado do começo.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Quanto o fim da confirmação espera o EOF do outro lado.
pub const LINGER: Duration = Duration::from_secs(2);

/// Quanto cada lado espera o `HELLO` do outro depois do XX.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// A versão do pareamento que este lado fala. A 1 (T4) não tinha `HELLO`.
pub const PAIR_VERSION: u8 = 2;

const CONFIRM: u8 = 1;
const CANCEL: u8 = 2;
/// `[HELLO, versão, nome em UTF-8…]`, a primeira mensagem depois do XX.
const HELLO: u8 = 3;

type Closer = Box<dyn Fn() + Send>;

#[derive(Default)]
struct Running {
    cancelled: bool,
    next: u64,
    conns: Vec<(u64, Closer)>,
}

/// Uma janela de pareamento: a [`PairingWindow`] do T3 (uso único) com prazo
/// e com o fechador das conexões que estão tentando nela.
pub struct Window {
    once: PairingWindow,
    deadline: Instant,
    running: Mutex<Running>,
}

impl Window {
    /// Abre por ação da pessoa; uma por clique.
    pub fn open() -> Window {
        Window::open_for(WINDOW)
    }

    pub fn open_for(d: Duration) -> Window {
        let deadline = Instant::now() + d;
        Window {
            once: PairingWindow::open_until(deadline),
            deadline,
            running: Mutex::new(Running::default()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.once.is_open()
    }

    /// Cancela a janela (a pessoa fechou a tela): nenhuma tentativa nova
    /// passa, e a que está em curso tem a conexão derrubada e acaba em
    /// [`Failure::Cancelled`] sem gravar.
    pub fn close(&self) {
        self.once.close();
        let conns = {
            let mut r = self.running();
            r.cancelled = true;
            std::mem::take(&mut r.conns)
        };
        for (_, close) in conns {
            close();
        }
    }

    fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cancelled(&self) -> bool {
        self.running().cancelled
    }

    /// Registra a conexão para [`Window::close`] a derrubar.
    fn enter<C: Conn>(&self, conn: &C) -> Result<Entered<'_>, Failure> {
        let closer = conn.try_clone().map_err(io_failure)?;
        let mut r = self.running();
        if r.cancelled {
            return Err(Failure::WindowClosed);
        }
        if Instant::now() >= self.deadline {
            return Err(Failure::WindowExpired);
        }
        if !self.once.is_open() {
            return Err(Failure::WindowClosed);
        }
        let id = r.next;
        r.next += 1;
        r.conns.push((id, Box::new(move || closer.shutdown())));
        Ok(Entered { window: self, id })
    }

    /// A falha do handshake, dita do jeito que a tela entende.
    fn failure(&self, e: noise::Error) -> Failure {
        if self.cancelled() {
            Failure::Cancelled
        } else if e == noise::Error::WindowClosed && Instant::now() >= self.deadline {
            Failure::WindowExpired
        } else if e == noise::Error::WindowClosed {
            Failure::WindowClosed
        } else {
            Failure::Handshake(e)
        }
    }
}

struct Entered<'a> {
    window: &'a Window,
    id: u64,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.window.running().conns.retain(|(id, _)| *id != self.id);
    }
}

/// A conexão durante o handshake: cada leitura tem só o que falta até o
/// prazo absoluto. O portão (T5) usa o mesmo no IK.
pub(in crate::tailnet) struct Until<'a, C: Conn> {
    pub conn: &'a mut C,
    pub deadline: Instant,
}

impl<C: Conn> Read for Until<'_, C> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // No macOS o `setsockopt` dá EINVAL num socket cujo par já fechou;
        // aí a leitura não bloqueia (volta o que sobrou ou EOF).
        let _ = self.conn.set_read_timeout(Some(left));
        self.conn.read(buf)
    }
}

/// A metade que lê do canal depois do XX: enquanto há prazo (o `HELLO`),
/// cada leitura tem só o que falta até ele, como o [`Until`]; sem prazo, lê
/// sem limite (a confirmação tem o prazo dela, na fila).
struct Deadline<C: Conn> {
    conn: C,
    until: Arc<Mutex<Option<Instant>>>,
}

impl<C: Conn> Read for Deadline<C> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let until = *self.until.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = until {
            let left = d.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // EINVAL no macOS com o par já fechado: ver o `Until`.
            let _ = self.conn.set_read_timeout(Some(left));
        }
        self.conn.read(buf)
    }
}

impl<C: Conn> Write for Until<'_, C> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.conn.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.conn.flush()
    }
}

/// Conta o que o handshake leu, para saber se a msg 1 chegou inteira (o
/// `claim` da janela vem logo depois dela, sem outra leitura no meio).
struct Msg1<R> {
    io: R,
    /// O tamanho da msg 1 (os 2 primeiros bytes).
    head: [u8; 2],
    read: usize,
}

impl<R> Msg1<R> {
    fn whole(&self) -> bool {
        let len = u16::from_be_bytes(self.head) as usize;
        len > 0 && self.read >= 2 + len
    }
}

impl<R: Read> Read for Msg1<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.io.read(buf)?;
        for (i, b) in buf[..n].iter().enumerate() {
            if let Some(h) = self.head.get_mut(self.read + i) {
                *h = *b;
            }
        }
        self.read += n;
        Ok(n)
    }
}

impl<R: Write> Write for Msg1<R> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.io.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.io.flush()
    }
}

/// Por que o pareamento não gravou. [`Failure::code`] vai para a tela.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// O WhoIs recusou; nenhum byte trocado.
    Refused(Refusal),
    /// A janela já recebeu a sua msg 1.
    WindowClosed,
    /// O prazo da janela passou.
    WindowExpired,
    Handshake(noise::Error),
    /// A conexão caiu (ou errou) antes de uma msg 1 inteira: não tomou a
    /// janela, que segue aberta para outra (regra do T3). Mesmo código de
    /// [`Failure::Handshake`] na tela; quem atende não acaba a tentativa.
    BeforeMsg1(noise::Error),
    /// O dono deste lado cancelou.
    Cancelled,
    /// O outro lado cancelou (ou o prazo dele passou).
    RemoteCancelled,
    TimedOut,
    /// O canal caiu ou quebrou depois do SAS (inclui `Closed`).
    Channel(noise::Error),
    /// Mensagem fora do protocolo do pareamento.
    Protocol,
    /// Confirmado dos dois lados, mas não gravou.
    Store(String),
    /// O outro lado fala outra versão do pareamento (ou a 1, sem `HELLO`).
    PeerVersion,
}

impl Failure {
    pub fn code(&self) -> String {
        match self {
            Failure::Refused(r) => format!("refused:{}", r.code()),
            Failure::WindowClosed => "window_closed".into(),
            Failure::WindowExpired => "window_expired".into(),
            Failure::Handshake(e) | Failure::BeforeMsg1(e) => format!("handshake:{e}"),
            Failure::Cancelled => "cancelled".into(),
            Failure::RemoteCancelled => "remote_cancelled".into(),
            Failure::TimedOut => "timed_out".into(),
            Failure::Channel(e) => format!("channel:{e}"),
            Failure::Protocol => "protocol".into(),
            Failure::Store(e) => format!("store:{e}"),
            Failure::PeerVersion => "peer_version".into(),
        }
    }
}

/// O que a pessoa decide diante do SAS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Confirm,
    Cancel,
}

#[derive(Debug)]
enum Input {
    Local(Decision),
    Remote(Result<Vec<u8>, noise::Error>),
    Timeout,
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    send: Option<u8>,
    end: Option<Result<(), Failure>>,
}

impl Step {
    fn go(send: Option<u8>) -> Step {
        Step { send, end: None }
    }
    fn end(send: Option<u8>, r: Result<(), Failure>) -> Step {
        Step { send, end: Some(r) }
    }
}

/// A confirmação dos dois lados, pura: entra um evento, sai o que mandar e
/// se acabou. `Ok(())` só com a do dono **e** a do outro lado.
#[derive(Debug, Default)]
struct Confirmation {
    local: bool,
    remote: bool,
    done: bool,
}

impl Confirmation {
    fn step(&mut self, input: Input) -> Step {
        if self.done {
            return Step::go(None);
        }
        let step = match input {
            Input::Local(Decision::Confirm) if self.local => Step::go(None),
            Input::Local(Decision::Confirm) => {
                self.local = true;
                if self.remote {
                    Step::end(Some(CONFIRM), Ok(()))
                } else {
                    Step::go(Some(CONFIRM))
                }
            }
            Input::Local(Decision::Cancel) => Step::end(Some(CANCEL), Err(Failure::Cancelled)),
            Input::Remote(Ok(m)) if m == [CONFIRM] && !self.remote => {
                self.remote = true;
                if self.local {
                    Step::end(None, Ok(()))
                } else {
                    Step::go(None)
                }
            }
            Input::Remote(Ok(m)) if m == [CANCEL] => Step::end(None, Err(Failure::RemoteCancelled)),
            // Confirmação repetida ou qualquer outra coisa.
            Input::Remote(Ok(_)) => Step::end(Some(CANCEL), Err(Failure::Protocol)),
            Input::Remote(Err(e)) => Step::end(None, Err(Failure::Channel(e))),
            Input::Timeout => Step::end(Some(CANCEL), Err(Failure::TimedOut)),
        };
        if step.end.is_some() {
            self.done = true;
        }
        step
    }
}

/// O lado da tela: confirmar ou cancelar diante do SAS. Só o `on_sas` o
/// entrega, e ele vale só para aquela tentativa.
#[derive(Clone)]
pub struct Control(mpsc::Sender<Input>);

impl Control {
    pub fn confirm(&self) {
        let _ = self.0.send(Input::Local(Decision::Confirm));
    }
    pub fn cancel(&self) {
        let _ = self.0.send(Input::Local(Decision::Cancel));
    }
}

/// Uma conexão que dá para dividir em leitura e escrita e fechar de fora.
pub trait Conn: Read + Write + Send + Sized + 'static {
    fn try_clone(&self) -> io::Result<Self>;
    fn shutdown(&self);
    /// Só a escrita: o outro lado lê o que já foi e depois EOF.
    fn shutdown_write(&self);
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()>;
}

impl Conn for UnixStream {
    fn try_clone(&self) -> io::Result<Self> {
        UnixStream::try_clone(self)
    }
    fn shutdown(&self) {
        let _ = UnixStream::shutdown(self, Shutdown::Both);
    }
    fn shutdown_write(&self) {
        let _ = UnixStream::shutdown(self, Shutdown::Write);
    }
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        UnixStream::set_read_timeout(self, d)
    }
}

impl Conn for TcpStream {
    fn try_clone(&self) -> io::Result<Self> {
        TcpStream::try_clone(self)
    }
    fn shutdown(&self) {
        let _ = TcpStream::shutdown(self, Shutdown::Both);
    }
    fn shutdown_write(&self) {
        let _ = TcpStream::shutdown(self, Shutdown::Write);
    }
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, d)
    }
}

/// O que os dois lados precisam.
pub struct Ctx<'a> {
    pub key: &'a DeviceKey,
    /// O `status` deste nó (`Running`).
    pub me: &'a SelfInfo,
    /// O WhoIs desta conexão.
    pub peer: &'a PeerInfo,
    pub store: &'a Pairings,
    pub confirm_timeout: Duration,
    /// Prazo do `HELLO` depois do XX ([`HELLO_TIMEOUT`]); absoluto, como o
    /// do handshake, e nunca além do prazo do handshake (até o SAS).
    pub hello_timeout: Duration,
    /// Chamado quando o `CONFIRM` do outro lado chega antes do deste (a tela
    /// mostra "já confirmou lá", escolha 31).
    pub on_peer_confirm: Option<&'a (dyn Fn() + Sync)>,
    /// O nome deste aparelho, que vai ao outro lado no `HELLO` (já passado
    /// pelo [`device_label`]; um fora do formato não vai).
    pub label: Option<&'a str>,
}

/// O par no SAS: o que o WhoIs disse ([`VerifiedPeer`], pelo `Deref`) e o
/// nome que ele mandou no `HELLO`.
pub struct Met<'a> {
    pub peer: &'a VerifiedPeer,
    pub label: Option<&'a str>,
}

impl std::ops::Deref for Met<'_> {
    type Target = VerifiedPeer;
    fn deref(&self) -> &VerifiedPeer {
        self.peer
    }
}

/// O `HELLO` deste lado.
fn hello_message(label: Option<&str>) -> Vec<u8> {
    let mut m = vec![HELLO, PAIR_VERSION];
    if let Some(l) = label.filter(|l| device_label(l).ok().flatten().as_deref() == Some(*l)) {
        m.extend_from_slice(l.as_bytes());
    }
    m
}

/// Lê o `HELLO` do outro lado: a versão tem de ser a [`PAIR_VERSION`] e o
/// nome (opcional) tem de passar inteiro pelo [`device_label`]. Qualquer
/// outra primeira mensagem é um lado de outra versão (a 1 manda `CONFIRM`
/// ou `CANCEL`).
fn parse_hello(m: &[u8]) -> Result<Option<String>, Failure> {
    match m {
        [HELLO, v, rest @ ..] if *v == PAIR_VERSION => {
            let text = std::str::from_utf8(rest).map_err(|_| Failure::Protocol)?;
            if text.is_empty() {
                return Ok(None);
            }
            match device_label(text) {
                Ok(Some(l)) if l == text => Ok(Some(l)),
                _ => Err(Failure::Protocol),
            }
        }
        _ => Err(Failure::PeerVersion),
    }
}

impl Ctx<'_> {
    fn my_id(&self) -> Result<&str, Failure> {
        self.me
            .stable_node_id
            .as_deref()
            .ok_or(Failure::Refused(Refusal::NotRunning))
    }
}

/// A escrita da confirmação. Um erro de escrita fica guardado aqui e não
/// volta ao Noise: lá ele quebraria as duas metades (`broken`), e a leitura
/// não chegaria ao `CANCEL` que o outro lado mandou antes de a conexão cair.
/// Depois do erro nada mais é escrito; quem manda confere o erro guardado.
struct Outgoing<C> {
    conn: C,
    failed: Arc<Mutex<Option<io::ErrorKind>>>,
}

fn lock_kind(m: &Mutex<Option<io::ErrorKind>>) -> MutexGuard<'_, Option<io::ErrorKind>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<C: Write> Outgoing<C> {
    fn guard(&mut self, f: impl FnOnce(&mut C) -> io::Result<usize>, n: usize) -> usize {
        let mut failed = lock_kind(&self.failed);
        if failed.is_none() {
            match f(&mut self.conn) {
                Ok(w) => return w,
                Err(e) => *failed = Some(e.kind()),
            }
        }
        n
    }
}

impl<C: Write> Write for Outgoing<C> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(self.guard(|c| c.write(buf), buf.len()))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.guard(|c| c.flush().map(|()| 0), 0);
        Ok(())
    }
}

fn io_failure(e: io::Error) -> Failure {
    Failure::Channel(noise::Error::Io(e.kind()))
}

/// Lado que atende, dentro de uma janela aberta à mão. `on_sas` recebe o
/// código, o par e o [`Control`] desta tentativa para a tela.
pub fn respond<C: Conn>(
    window: &Window,
    ctx: &Ctx,
    mut conn: C,
    on_sas: impl FnOnce(Sas, &Met, Control),
) -> Result<Device, Failure> {
    let peer = check_peer(ctx.me, ctx.peer).map_err(Failure::Refused)?;
    let my_id = ctx.my_id()?;
    // Até o fim (confirmação inclusive): fechar a janela derruba a tentativa.
    let _entered = window.enter(&conn)?;
    let sas_by = Instant::now() + HANDSHAKE_TIMEOUT;
    let deadline = window.deadline.min(sas_by);
    let b = Binding {
        initiator: peer.stable_node_id(),
        responder: my_id,
    };
    let mut io = Msg1 {
        io: Until {
            conn: &mut conn,
            deadline,
        },
        head: [0; 2],
        read: 0,
    };
    let paired = match noise::pair_respond(&window.once, ctx.key, &b, &mut io) {
        Ok(p) => p,
        Err(e) => {
            return Err(match window.failure(e) {
                // Sem msg 1 inteira, a janela não foi tomada por esta.
                Failure::Handshake(e) if !io.whole() => {
                    if Instant::now() >= window.deadline {
                        Failure::WindowExpired
                    } else {
                        Failure::BeforeMsg1(e)
                    }
                }
                f => f,
            });
        }
    };
    // Quem deixou: o outro abre sessões aqui, e este não abre lá.
    match confirm(ctx, conn, paired, peer, Access::Incoming, sas_by, on_sas) {
        // Derrubada pela janela: não é o outro lado que sumiu.
        Err(_) if window.cancelled() => Err(Failure::Cancelled),
        r => r,
    }
}

/// Lado que disca.
pub fn initiate<C: Conn>(
    ctx: &Ctx,
    mut conn: C,
    on_sas: impl FnOnce(Sas, &Met, Control),
) -> Result<Device, Failure> {
    let peer = check_peer(ctx.me, ctx.peer).map_err(Failure::Refused)?;
    let my_id = ctx.my_id()?;
    let b = Binding {
        initiator: my_id,
        responder: peer.stable_node_id(),
    };
    let sas_by = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut io = Until {
        conn: &mut conn,
        deadline: sas_by,
    };
    let paired = noise::pair_initiate(ctx.key, &b, &mut io).map_err(Failure::Handshake)?;
    // Quem pediu: este abre sessões lá, e o outro não abre aqui.
    confirm(ctx, conn, paired, peer, Access::Outgoing, sas_by, on_sas)
}

fn confirm<C: Conn>(
    ctx: &Ctx,
    conn: C,
    paired: Paired,
    peer: VerifiedPeer,
    access: Access,
    sas_by: Instant,
    on_sas: impl FnOnce(Sas, &Met, Control),
) -> Result<Device, Failure> {
    // O `HELLO` tem prazo absoluto (gate do T7b, S1): um par que solta um
    // byte por vez não estica a tentativa, que seguraria `pairing_busy`.
    // Nunca além do prazo do handshake (até o SAS). Depois, sem prazo de
    // leitura: o prazo passa a ser o da confirmação.
    let until = Arc::new(Mutex::new(Some(
        sas_by.min(Instant::now() + ctx.hello_timeout),
    )));
    let reader = Deadline {
        conn: conn.try_clone().map_err(io_failure)?,
        until: until.clone(),
    };
    let closer = conn.try_clone().map_err(io_failure)?;
    let remote = paired.remote;
    let wrote = Arc::new(Mutex::new(None));
    let out = Outgoing {
        conn,
        failed: wrote.clone(),
    };
    let (mut rx, mut tx) = paired.transport.split(reader, out);
    // Versão e nome antes do código (ver "Versão e nome" no topo).
    let hello = tx
        .send(&hello_message(ctx.label))
        .and_then(|()| match lock_kind(&wrote).take() {
            Some(k) => Err(noise::Error::Io(k)),
            None => Ok(()),
        })
        .map_err(Failure::Channel)
        .and_then(|()| rx.recv().map_err(Failure::Channel))
        .and_then(|m| parse_hello(&m));
    let peer_label = match hello {
        Ok(l) => l,
        Err(f) => {
            // O outro lado (de outra versão) também sabe que acabou.
            let _ = tx.send(&[CANCEL]);
            closer.shutdown_write();
            closer.shutdown();
            return Err(f);
        }
    };
    *until.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // EINVAL no macOS com o par já fechado: a leitura seguinte volta EOF.
    let _ = closer.set_read_timeout(None);
    // A fila nasce aqui: nada posto antes do SAS chega a ela.
    let (fwd, inbox) = mpsc::channel();
    let met = Met {
        peer: &peer,
        label: peer_label.as_deref(),
    };
    on_sas(paired.sas, &met, Control(fwd.clone()));

    let pump = std::thread::spawn(move || loop {
        let r = rx.recv();
        let end = r.is_err();
        if fwd.send(Input::Remote(r)).is_err() || end {
            break;
        }
    });

    let deadline = Instant::now() + ctx.confirm_timeout;
    let mut state = Confirmation::default();
    let mut pump_ended = false;
    let result = loop {
        let input = match deadline.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => inbox.recv_timeout(left).unwrap_or(Input::Timeout),
            _ => Input::Timeout,
        };
        pump_ended |= matches!(input, Input::Remote(Err(_)));
        let remote_before = state.remote;
        let step = state.step(input);
        if !remote_before && state.remote && step.end.is_none() {
            if let Some(f) = ctx.on_peer_confirm {
                f();
            }
        }
        if let Some(b) = step.send {
            // `CANCEL` que não sai não muda a falha; `CONFIRM` que não sai
            // (inclusive o último, que acabaria em `Ok`) é falha de canal: o
            // outro lado não o recebeu, então este não grava.
            let sent = tx.send(&[b]).and_then(|()| match lock_kind(&wrote).take() {
                Some(k) => Err(noise::Error::Io(k)),
                None => Ok(()),
            });
            if let Err(e) = sent {
                if !matches!(step.end, Some(Err(_))) {
                    // O outro lado pode já ter dito por quê: o `CANCEL` dele
                    // vem antes do EOF que quebrou o canal, mas pode ainda
                    // não ter sido lido (o auxiliar fecha a conexão inteira
                    // no EOF de um lado, e a escrita daqui quebra antes de a
                    // leitura chegar ao `CANCEL`). Lê até o EOF, por até
                    // `LINGER`.
                    let mut said = None;
                    let linger = Instant::now() + LINGER;
                    while !pump_ended {
                        let Some(left) = linger.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        match inbox.recv_timeout(left) {
                            Ok(Input::Remote(Ok(m))) if m == [CANCEL] => {
                                said = Some(Failure::RemoteCancelled);
                                break;
                            }
                            Ok(Input::Remote(Err(_))) => pump_ended = true,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                    break Err(said.unwrap_or(Failure::Channel(e)));
                }
            }
        }
        if let Some(end) = step.end {
            break end;
        }
    };
    // Ver "Fim da confirmação" no topo: fecha a escrita e espera o EOF do
    // outro lado (o que chegar nesse meio é ignorado; o resultado já saiu).
    closer.shutdown_write();
    let linger = Instant::now() + LINGER;
    if !pump_ended {
        while let Some(left) = linger.checked_duration_since(Instant::now()) {
            match inbox.recv_timeout(left) {
                Ok(Input::Remote(Err(_))) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
    closer.shutdown();
    let _ = pump.join();
    result?;
    ctx.store
        .pair_labeled(&remote, &peer, peer_label, access)
        .map_err(Failure::Store)
}

#[cfg(test)]
#[path = "flow_tests.rs"]
mod tests;
