//! O fluxo do pareamento (T4), sobre uma conexão já aberta (o T5 entrega a
//! que chega; o T7 disca a que sai).
//!
//! 1. **WhoIs** ([`super::check_peer`]): tag, compartilhado ou outra pessoa →
//!    recusa sem ler nem escrever um byte (a janela continua aberta).
//! 2. **Janela** ([`Window`]): aberta à mão no lado que atende, vale
//!    [`WINDOW`] e **um** handshake: a primeira msg 1 a fecha, dê certo ou não
//!    (requisito do gate do T3; ver `noise.rs`). Tentar de novo é abrir outra.
//! 3. **Noise XX** com compromisso, que dá o [`Sas`] aos dois lados.
//! 4. **Confirmação dos dois lados** ([`Confirmation`]): cada lado manda
//!    `CONFIRM` pelo canal cifrado quando o próprio dono confirma, e só grava
//!    quando tem as duas — a do dono **e** a do outro lado. Cancelar manda
//!    `CANCEL`. Sem as duas em [`CONFIRM_TIMEOUT`], acaba sem gravar.
//!
//! Toda saída que não é o pareamento gravado é uma [`Failure`] com código
//! para a tela: nada acaba calado. `Closed` (EOF entre quadros) **não** é fim
//! proposital (pode ser um intermediário cortando): vira falha de canal.
//!
//! Se a conexão cai depois de um lado gravar e antes de o outro receber a
//! última confirmação, só um lado fica pareado; o outro mostra a falha e a
//! pessoa pareia de novo (o novo substitui o antigo).
//!
//! Cancelar durante o handshake (antes do SAS) é fechar a conexão: o
//! [`Control`] só vale depois do SAS.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::super::identity::DeviceKey;
use super::super::noise::{self, Binding, Paired, PairingWindow, Sas};
use super::super::state::{PeerInfo, SelfInfo};
use super::{check_peer, Device, Pairings, Refusal, VerifiedPeer};

/// Quanto a janela fica aberta.
pub const WINDOW: Duration = Duration::from_secs(120);
/// Quanto os dois donos têm para confirmar depois do SAS.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
/// Prazo de cada leitura do handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

const CONFIRM: u8 = 1;
const CANCEL: u8 = 2;

/// Uma janela de pareamento: a [`PairingWindow`] do T3 (uso único) com prazo.
#[derive(Debug)]
pub struct Window {
    once: PairingWindow,
    deadline: Instant,
}

impl Window {
    /// Abre por ação da pessoa; uma por clique.
    pub fn open() -> Window {
        Window::open_for(WINDOW)
    }

    pub fn open_for(d: Duration) -> Window {
        Window {
            once: PairingWindow::open(),
            deadline: Instant::now() + d,
        }
    }

    pub fn is_open(&self) -> bool {
        self.once.is_open() && Instant::now() < self.deadline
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
}

impl Failure {
    pub fn code(&self) -> String {
        match self {
            Failure::Refused(r) => format!("refused:{}", r.code()),
            Failure::WindowClosed => "window_closed".into(),
            Failure::WindowExpired => "window_expired".into(),
            Failure::Handshake(e) => format!("handshake:{e}"),
            Failure::Cancelled => "cancelled".into(),
            Failure::RemoteCancelled => "remote_cancelled".into(),
            Failure::TimedOut => "timed_out".into(),
            Failure::Channel(e) => format!("channel:{e}"),
            Failure::Protocol => "protocol".into(),
            Failure::Store(e) => format!("store:{e}"),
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

/// O lado da tela: confirmar ou cancelar diante do SAS.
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

/// O lado do fluxo: as decisões da pessoa e as mensagens do par numa fila só.
pub struct Inbox {
    tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
}

pub fn control() -> (Control, Inbox) {
    let (tx, rx) = mpsc::channel();
    (Control(tx.clone()), Inbox { tx, rx })
}

/// Uma conexão que dá para dividir em leitura e escrita e fechar de fora.
pub trait Conn: Read + Write + Send + Sized + 'static {
    fn try_clone(&self) -> io::Result<Self>;
    fn shutdown(&self);
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()>;
}

impl Conn for UnixStream {
    fn try_clone(&self) -> io::Result<Self> {
        UnixStream::try_clone(self)
    }
    fn shutdown(&self) {
        let _ = UnixStream::shutdown(self, Shutdown::Both);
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
}

impl Ctx<'_> {
    fn my_id(&self) -> Result<&str, Failure> {
        self.me
            .stable_node_id
            .as_deref()
            .ok_or(Failure::Refused(Refusal::NotRunning))
    }
}

fn io_failure(e: io::Error) -> Failure {
    Failure::Channel(noise::Error::Io(e.kind()))
}

/// Lado que atende, dentro de uma janela aberta à mão. `on_sas` recebe o
/// código e o par para a tela; a decisão volta pelo [`Control`].
pub fn respond<C: Conn>(
    window: &Window,
    ctx: &Ctx,
    mut conn: C,
    inbox: Inbox,
    on_sas: impl FnOnce(Sas, &VerifiedPeer),
) -> Result<Device, Failure> {
    let peer = check_peer(ctx.me, ctx.peer).map_err(Failure::Refused)?;
    let my_id = ctx.my_id()?;
    if !window.once.is_open() {
        return Err(Failure::WindowClosed);
    }
    let left = window
        .deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Failure::WindowExpired)?;
    conn.set_read_timeout(Some(left.min(HANDSHAKE_TIMEOUT)))
        .map_err(io_failure)?;
    let b = Binding {
        initiator: peer.stable_node_id(),
        responder: my_id,
    };
    let paired =
        noise::pair_respond(&window.once, ctx.key, &b, &mut conn).map_err(|e| match e {
            noise::Error::WindowClosed => Failure::WindowClosed,
            e => Failure::Handshake(e),
        })?;
    confirm(ctx, conn, paired, peer, inbox, on_sas)
}

/// Lado que disca.
pub fn initiate<C: Conn>(
    ctx: &Ctx,
    mut conn: C,
    inbox: Inbox,
    on_sas: impl FnOnce(Sas, &VerifiedPeer),
) -> Result<Device, Failure> {
    let peer = check_peer(ctx.me, ctx.peer).map_err(Failure::Refused)?;
    let my_id = ctx.my_id()?;
    conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(io_failure)?;
    let b = Binding {
        initiator: my_id,
        responder: peer.stable_node_id(),
    };
    let paired = noise::pair_initiate(ctx.key, &b, &mut conn).map_err(Failure::Handshake)?;
    confirm(ctx, conn, paired, peer, inbox, on_sas)
}

fn confirm<C: Conn>(
    ctx: &Ctx,
    conn: C,
    paired: Paired,
    peer: VerifiedPeer,
    inbox: Inbox,
    on_sas: impl FnOnce(Sas, &VerifiedPeer),
) -> Result<Device, Failure> {
    // Sem prazo de leitura: o prazo agora é o da confirmação. No macOS o
    // `setsockopt` dá EINVAL num socket cujo par já fechou; aí a leitura
    // seguinte já volta EOF e vira falha de canal, então o erro é ignorado.
    let _ = conn.set_read_timeout(None);
    let reader = conn.try_clone().map_err(io_failure)?;
    let closer = conn.try_clone().map_err(io_failure)?;
    let remote = paired.remote;
    let (mut rx, mut tx) = paired.transport.split(reader, conn);
    on_sas(paired.sas, &peer);

    let fwd = inbox.tx.clone();
    let pump = std::thread::spawn(move || loop {
        let r = rx.recv();
        let end = r.is_err();
        if fwd.send(Input::Remote(r)).is_err() || end {
            break;
        }
    });

    let deadline = Instant::now() + ctx.confirm_timeout;
    let mut state = Confirmation::default();
    let result = loop {
        let input = match deadline.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => inbox.rx.recv_timeout(left).unwrap_or(Input::Timeout),
            _ => Input::Timeout,
        };
        let step = state.step(input);
        if let Some(b) = step.send {
            let sent = tx.send(&[b]);
            if let (Err(e), None) = (sent, &step.end) {
                break Err(Failure::Channel(e));
            }
        }
        if let Some(end) = step.end {
            break end;
        }
    };
    closer.shutdown();
    let _ = pump.join();
    result?;
    ctx.store.pair(&remote, &peer).map_err(Failure::Store)
}

#[cfg(test)]
#[path = "flow_tests.rs"]
mod tests;
