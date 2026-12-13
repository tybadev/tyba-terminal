//! Cliente do protocolo v1 sobre o socketpair de controle, com os descritores
//! que chegam por `SCM_RIGHTS` (contrato do fd no README do `tyba-tailnet`):
//!
//! - um leitor dedicado lê o canal o tempo todo (eventos chegam sem pedido; no
//!   macOS o buffer do socket é de 8 KiB e parar de ler trava o auxiliar);
//! - `recvmsg` sempre; `MSG_CMSG_CLOEXEC` no Linux, `fcntl(FD_CLOEXEC)` logo
//!   depois no macOS; todo descritor vira `OwnedFd` na hora, então qualquer
//!   caminho de erro o fecha;
//! - erro do `recvmsg` que não é EINTR/EAGAIN (nem ECONNRESET, que é EOF) é
//!   fatal com o motivo `"recv"`, não EOF;
//! - `MSG_CTRUNC`, controle que não é `SCM_RIGHTS`, descritor sem quadro
//!   `fd: true` ou quadro `fd: true` sem descritor = **fatal**: o casamento
//!   quadro↔fd não dá mais para confiar e o dono do cliente mata o auxiliar;
//! - cada pedido tem `id` próprio e prazo; resposta que chega depois do prazo
//!   é descartada (com o descritor, se tiver: fechado).

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::proto::{self, Event, Incoming, Request, Response};

/// Por que o canal acabou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    /// EOF: o auxiliar saiu (ou o core fechou a ponta dele).
    Eof,
    /// Quebra de contrato: quem é dono do cliente mata o auxiliar.
    Fatal(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// Sem resposta no prazo.
    Timeout,
    /// O canal acabou antes da resposta.
    Closed,
    /// O pedido não coube num quadro.
    TooLarge,
}

/// Matcher puro dos bytes e descritores que chegam, na ordem do `recvmsg`.
/// Cada descritor chega com o **primeiro byte** do quadro que o marca, então
/// depois de tirar todos os quadros inteiros só pode sobrar descritor do
/// quadro parcial do fim — e no máximo um.
#[derive(Default)]
pub struct Matcher {
    buf: Vec<u8>,
    fds: VecDeque<OwnedFd>,
}

impl Matcher {
    pub fn feed(
        &mut self,
        data: &[u8],
        fds: Vec<OwnedFd>,
    ) -> Result<Vec<(Incoming, Option<OwnedFd>)>, &'static str> {
        self.buf.extend_from_slice(data);
        self.fds.extend(fds);
        let mut out = Vec::new();
        let mut at = 0;
        loop {
            match proto::take_frame(&self.buf[at..]) {
                Ok(Some((msg, used))) => {
                    at += used;
                    let fd = if msg.has_fd() {
                        Some(self.fds.pop_front().ok_or("fd_missing")?)
                    } else {
                        None
                    };
                    out.push((msg, fd));
                }
                Ok(None) => break,
                Err(_) => return Err("bad_frame"),
            }
        }
        self.buf.drain(..at);
        let allowed = usize::from(!self.buf.is_empty());
        if self.fds.len() > allowed {
            return Err("fd_unmatched");
        }
        Ok(out)
    }
}

/// Quantos descritores cabem num `recvmsg`. O auxiliar manda um por quadro;
/// a folga é para o kernel juntar alguns sem `MSG_CTRUNC`.
const MAX_FDS: usize = 16;
const CHUNK: usize = 32 << 10;

/// O que fazer com um erro do `recvmsg`.
#[derive(Debug, PartialEq, Eq)]
enum RecvErr {
    /// EINTR/EAGAIN: chamar de novo.
    Retry,
    /// ECONNRESET: o auxiliar fechou com dado nosso sem ler; é EOF.
    Eof,
    /// Qualquer outro: o canal não dá mais para ler (`"recv"`).
    Fatal,
}

fn classify(err: &std::io::Error) -> RecvErr {
    match err.raw_os_error() {
        Some(libc::EINTR) | Some(libc::EAGAIN) => RecvErr::Retry,
        Some(libc::ECONNRESET) => RecvErr::Eof,
        _ => RecvErr::Fatal,
    }
}

/// Um `recvmsg`: bytes e descritores, ou `Err(motivo)` fatal. `Ok((0, _))` é EOF.
///
/// O controle é lido só até o `msg_controllen` que o kernel devolveu, nunca
/// além do buffer: no macOS, com `MSG_CTRUNC`, o `cmsg_len` continua dizendo o
/// tamanho original (ex.: 12 descritores) enquanto o `msg_controllen` volta
/// menor. Só vira `OwnedFd` o descritor que está inteiro dentro do controle
/// devolvido. Com `MSG_CTRUNC` esses são fechados e a volta é fatal: no Linux
/// o kernel só instala os que couberam; no macOS os que não couberam podem ter
/// sido instalados mesmo assim e não há como saber o número deles — vazam até
/// o fatal matar o auxiliar (o dono do cliente faz isso em todo fatal).
fn recv_chunk(fd: RawFd, buf: &mut [u8]) -> Result<(usize, Vec<OwnedFd>), &'static str> {
    // SAFETY: CMSG_SPACE é uma conta pura.
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) };
    let space = space as usize;
    // u64 para o alinhamento de `cmsghdr` (8 no Linux, 4 no macOS).
    let mut cbuf = vec![0u64; space.div_ceil(8)];
    let cap = cbuf.len() * 8;
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: zerado é um msghdr válido; os ponteiros abaixo vivem até o fim.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr().cast();
    msg.msg_controllen = cap as _;
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;
    let n = loop {
        // SAFETY: msg aponta para buffers válidos e do tamanho declarado.
        let n = unsafe { libc::recvmsg(fd, &mut msg, flags) };
        if n >= 0 {
            break n as usize;
        }
        match classify(&std::io::Error::last_os_error()) {
            RecvErr::Retry => continue,
            RecvErr::Eof => return Ok((0, Vec::new())),
            RecvErr::Fatal => return Err("recv"),
        }
    };
    let ctrunc = msg.msg_flags & libc::MSG_CTRUNC != 0;
    let clen = (msg.msg_controllen as usize).min(cap);
    // SAFETY: `cbuf` tem `cap` bytes e `clen <= cap`.
    let control = unsafe { std::slice::from_raw_parts(cbuf.as_ptr().cast::<u8>(), clen) };
    let (fds, bad) = take_fds(control);
    #[cfg(not(target_os = "linux"))]
    for fd in &fds {
        // SAFETY: fd é nosso e válido.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // Os descritores válidos caem (fechados) em qualquer saída de erro.
    if ctrunc {
        return Err("ctrunc");
    }
    if let Some(why) = bad {
        return Err(why);
    }
    Ok((n, fds))
}

/// Percorre o controle devolvido (só `control`, nunca além) e toma posse de
/// cada descritor de `SCM_RIGHTS` que está inteiro dentro dele. O segundo
/// valor é o motivo fatal, se houver: controle que não é `SCM_RIGHTS` ou
/// cabeçalho que passa do fim (truncado).
fn take_fds(control: &[u8]) -> (Vec<OwnedFd>, Option<&'static str>) {
    const FD: usize = std::mem::size_of::<RawFd>();
    let hdr_size = std::mem::size_of::<libc::cmsghdr>();
    // SAFETY: CMSG_LEN/CMSG_SPACE são contas puras.
    let data_at = unsafe { libc::CMSG_LEN(0) } as usize;
    let mut fds = Vec::new();
    let mut bad = None;
    let mut at = 0;
    while at + hdr_size <= control.len() {
        // SAFETY: há `hdr_size` bytes a partir de `at`; leitura sem alinhar.
        let hdr: libc::cmsghdr =
            unsafe { std::ptr::read_unaligned(control.as_ptr().add(at).cast()) };
        let len = hdr.cmsg_len as usize;
        if len < data_at {
            bad = Some("cmsg");
            break;
        }
        let end = at.saturating_add(len);
        if end > control.len() {
            bad = Some("ctrunc");
        }
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            let data_end = end.min(control.len());
            let mut i = at + data_at;
            while i + FD <= data_end {
                // SAFETY: `i + FD <= control.len()`; leitura sem alinhar.
                let raw: RawFd =
                    unsafe { std::ptr::read_unaligned(control.as_ptr().add(i).cast()) };
                // SAFETY: o kernel instalou este descritor para nós agora.
                fds.push(unsafe { OwnedFd::from_raw_fd(raw) });
                i += FD;
            }
        } else {
            bad.get_or_insert("cmsg");
        }
        if end >= control.len() {
            break;
        }
        // SAFETY: conta pura.
        let step = unsafe { libc::CMSG_SPACE((len - data_at) as u32) } as usize;
        at += step;
    }
    (fds, bad)
}

type Pending = Mutex<HashMap<u32, mpsc::Sender<(Response, Option<OwnedFd>)>>>;

/// O lado do core do canal de controle.
pub struct Client {
    stream: Mutex<UnixStream>,
    shutdown: UnixStream,
    next: AtomicU32,
    pending: Arc<Pending>,
}

impl Client {
    /// Começa o leitor dedicado. `on_event` recebe cada `incoming` com o
    /// descritor; `on_closed` é chamado uma vez quando o canal acaba (no
    /// fatal, depois de largar todos os pedidos pendentes).
    pub fn start(
        stream: UnixStream,
        on_event: impl Fn(Event, OwnedFd) + Send + 'static,
        on_closed: impl FnOnce(Closed) + Send + 'static,
    ) -> std::io::Result<Arc<Client>> {
        let reader = stream.try_clone()?;
        let shutdown = stream.try_clone()?;
        let pending: Arc<Pending> = Arc::default();
        let client = Arc::new(Client {
            stream: Mutex::new(stream),
            shutdown,
            next: AtomicU32::new(1),
            pending: pending.clone(),
        });
        std::thread::Builder::new()
            .name("tailnet-reader".into())
            .spawn(move || {
                let why = read_loop(&reader, &pending, &on_event);
                // Larga quem espera: o Sender some, o `recv` volta na hora.
                pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
                let _ = reader.shutdown(std::net::Shutdown::Both);
                on_closed(why);
            })?;
        Ok(client)
    }

    /// Manda um pedido e espera a resposta (com o descritor, no `dial`).
    pub fn call(
        &self,
        mut req: Request,
        timeout: Duration,
    ) -> Result<(Response, Option<OwnedFd>), CallError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed).max(1);
        req.id = id;
        let bytes = proto::encode(&req).ok_or(CallError::TooLarge)?;
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let sent = self
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_all(&bytes);
        if sent.is_err() {
            self.forget(id);
            return Err(CallError::Closed);
        }
        match rx.recv_timeout(timeout) {
            Ok(got) => Ok(got),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.forget(id);
                Err(CallError::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(CallError::Closed),
        }
    }

    fn forget(&self, id: u32) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }

    /// Fecha o canal: o auxiliar vê EOF e sai (código 0); o leitor acaba.
    pub fn close(&self) {
        let _ = self.shutdown.shutdown(std::net::Shutdown::Both);
    }
}

fn read_loop(reader: &UnixStream, pending: &Pending, on_event: &dyn Fn(Event, OwnedFd)) -> Closed {
    let mut matcher = Matcher::default();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let (n, fds) = match recv_chunk(reader.as_raw_fd(), &mut buf) {
            Ok(got) => got,
            Err(why) => return Closed::Fatal(why),
        };
        if n == 0 {
            // EOF com descritor solto também é quebra de contrato.
            return if fds.is_empty() {
                Closed::Eof
            } else {
                Closed::Fatal("fd_unmatched")
            };
        }
        let frames = match matcher.feed(&buf[..n], fds) {
            Ok(frames) => frames,
            Err(why) => return Closed::Fatal(why),
        };
        for (msg, fd) in frames {
            match msg {
                Incoming::Response(r) if r.id == 0 => return Closed::Fatal("helper_fatal"),
                Incoming::Response(r) => {
                    let tx = pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&r.id);
                    // Sem dono (prazo vencido): o descritor cai aqui, fechado.
                    if let Some(tx) = tx {
                        let _ = tx.send((r, fd));
                    }
                }
                Incoming::Event(e) => match (e.event.as_str(), fd) {
                    ("incoming", Some(fd)) => on_event(e, fd),
                    _ => return Closed::Fatal("unknown_event"),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn frame(json: &str) -> Vec<u8> {
        let mut out = (json.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(json.as_bytes());
        out
    }

    fn some_fd() -> OwnedFd {
        let (a, _b) = UnixStream::pair().unwrap();
        a.into()
    }

    const INCOMING: &str = r#"{"event":"incoming","peer":{"login":"a@b","user_id":1,"stable_node_id":"n","node_name":"x","tags":[],"shared":false,"addr":"100.64.0.2:9"},"fd":true}"#;

    #[test]
    fn matcher_pairs_fd_with_its_frame() {
        let mut m = Matcher::default();
        let mut data = frame(r#"{"id":1,"ok":true}"#);
        data.extend(frame(INCOMING));
        let out = m.feed(&data, vec![some_fd()]).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].1.is_none());
        assert!(out[1].1.is_some());
    }

    #[test]
    fn matcher_keeps_fd_of_the_partial_frame() {
        let mut m = Matcher::default();
        let f = frame(INCOMING);
        assert!(m.feed(&f[..10], vec![some_fd()]).unwrap().is_empty());
        let out = m.feed(&f[10..], Vec::new()).unwrap();
        assert!(out[0].1.is_some());
    }

    #[test]
    fn fd_frame_without_fd_is_fatal() {
        let mut m = Matcher::default();
        assert_eq!(
            m.feed(&frame(INCOMING), Vec::new()).err(),
            Some("fd_missing")
        );
    }

    #[test]
    fn fd_without_fd_frame_is_fatal() {
        let mut m = Matcher::default();
        let err = m
            .feed(&frame(r#"{"id":1,"ok":true}"#), vec![some_fd()])
            .err();
        assert_eq!(err, Some("fd_unmatched"));
        // Dois descritores para um quadro parcial também.
        let mut m = Matcher::default();
        let f = frame(INCOMING);
        let err = m.feed(&f[..5], vec![some_fd(), some_fd()]).err();
        assert_eq!(err, Some("fd_unmatched"));
    }

    /// Lado do auxiliar, falso: escreve quadros, com descritor por `sendmsg`.
    fn send_with_fd(sock: &UnixStream, data: &[u8], fd: RawFd) {
        send_fds(sock, data, &[fd]);
    }

    /// Um `sendmsg` com todos os `fds` num `SCM_RIGHTS` só.
    fn send_fds(sock: &UnixStream, data: &[u8], fds: &[RawFd]) {
        let bytes = std::mem::size_of_val(fds);
        // SAFETY: buffers locais válidos; conta de cmsg pelas macros.
        unsafe {
            let space = libc::CMSG_SPACE(bytes as u32) as usize;
            let mut cbuf = vec![0u64; space.div_ceil(8)];
            let mut iov = libc::iovec {
                iov_base: data.as_ptr() as *mut _,
                iov_len: data.len(),
            };
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(c), bytes);
            assert_eq!(
                libc::sendmsg(sock.as_raw_fd(), &msg, 0),
                data.len() as isize
            );
        }
    }

    /// Mais descritores do que o controle comporta num `sendmsg` só: fatal
    /// limpo, e nenhum descritor que não veio do auxiliar é fechado (no macOS
    /// o `cmsg_len` truncado aponta além do controle devolvido).
    #[test]
    fn ctrunc_is_fatal_and_never_closes_a_foreign_fd() {
        let sentinels: Vec<std::fs::File> = (0..8)
            .map(|_| std::fs::File::open("/dev/null").unwrap())
            .collect();
        let (core, helper) = UnixStream::pair().unwrap();
        let (one, _other) = UnixStream::pair().unwrap();
        let fds = vec![one.as_raw_fd(); MAX_FDS * 3];
        send_fds(&helper, b"x", &fds);
        let mut buf = [0u8; 64];
        assert_eq!(recv_chunk(core.as_raw_fd(), &mut buf).err(), Some("ctrunc"));
        for s in &sentinels {
            // SAFETY: só consulta.
            let r = unsafe { libc::fcntl(s.as_raw_fd(), libc::F_GETFD) };
            assert_ne!(r, -1, "fechou um descritor que não veio do auxiliar");
        }
        for fd in [core.as_raw_fd(), helper.as_raw_fd(), one.as_raw_fd()] {
            // SAFETY: só consulta.
            assert_ne!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
        }
    }

    #[test]
    fn take_fds_never_reads_past_the_returned_control() {
        // Um cabeçalho que diz 12 descritores num controle com espaço para 1:
        // o que o macOS devolve com MSG_CTRUNC. O controle tem o tamanho
        // exato que o kernel devolve em `msg_controllen` (CMSG_LEN, sem o
        // enchimento do CMSG_SPACE, que no Linux viraria um fd 0 falso).
        // SAFETY: contas puras.
        let (one, full) = unsafe {
            (
                libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize,
                libc::CMSG_LEN((12 * std::mem::size_of::<RawFd>()) as u32),
            )
        };
        let mut control = vec![0u8; one];
        let fd: RawFd =
            std::os::fd::IntoRawFd::into_raw_fd(std::fs::File::open("/dev/null").unwrap());
        // SAFETY: `control` tem espaço para o cabeçalho e um descritor.
        unsafe {
            let hdr = control.as_mut_ptr().cast::<libc::cmsghdr>();
            let mut h: libc::cmsghdr = std::mem::zeroed();
            h.cmsg_level = libc::SOL_SOCKET;
            h.cmsg_type = libc::SCM_RIGHTS;
            h.cmsg_len = full as _;
            std::ptr::write_unaligned(hdr, h);
            let at = libc::CMSG_LEN(0) as usize;
            std::ptr::write_unaligned(control.as_mut_ptr().add(at).cast::<RawFd>(), fd);
        }
        let (fds, bad) = take_fds(&control);
        assert_eq!(bad, Some("ctrunc"));
        assert_eq!(fds.len(), 1);
        assert_eq!(fds[0].as_raw_fd(), fd);
    }

    #[test]
    fn recv_errors_are_classified() {
        let e = |n| std::io::Error::from_raw_os_error(n);
        assert_eq!(classify(&e(libc::EINTR)), RecvErr::Retry);
        assert_eq!(classify(&e(libc::EAGAIN)), RecvErr::Retry);
        assert_eq!(classify(&e(libc::ECONNRESET)), RecvErr::Eof);
        assert_eq!(classify(&e(libc::EBADF)), RecvErr::Fatal);
        assert_eq!(classify(&e(libc::ENOMEM)), RecvErr::Fatal);
    }

    fn read_frame(sock: &mut UnixStream) -> serde_json::Value {
        let mut len = [0u8; 4];
        sock.read_exact(&mut len).unwrap();
        let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
        sock.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn call_gets_its_response_and_fd_is_cloexec() {
        let (core, mut helper) = UnixStream::pair().unwrap();
        let (closed_tx, closed_rx) = mpsc::channel();
        let client = Client::start(core, |_, _| {}, move |w| closed_tx.send(w).unwrap()).unwrap();
        let h = std::thread::spawn(move || {
            let req = read_frame(&mut helper);
            assert_eq!(req["op"], "dial");
            let id = req["id"].as_u64().unwrap();
            let (mine, _theirs) = UnixStream::pair().unwrap();
            let body = format!(
                r#"{{"id":{id},"ok":true,"peer":{{"login":"a","user_id":1,"stable_node_id":"n","node_name":"x","tags":[],"shared":false,"addr":"100.64.0.2:1"}},"fd":true}}"#
            );
            send_with_fd(&helper, &frame(&body), mine.as_raw_fd());
            helper
        });
        let mut req = proto::request(0, "dial");
        req.host = Some("x".into());
        req.port = Some(1);
        let (resp, fd) = client.call(req, Duration::from_secs(5)).unwrap();
        assert!(resp.ok);
        let fd = fd.expect("descritor");
        // SAFETY: fd válido.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert!(flags & libc::FD_CLOEXEC != 0);
        drop(h.join().unwrap());
        assert_eq!(
            closed_rx.recv_timeout(Duration::from_secs(5)),
            Ok(Closed::Eof)
        );
    }

    #[test]
    fn incoming_event_hands_the_fd_and_dropping_it_closes_the_stream() {
        let (core, helper) = UnixStream::pair().unwrap();
        let (ev_tx, ev_rx) = mpsc::channel();
        let _client =
            Client::start(core, move |e, fd| ev_tx.send((e, fd)).unwrap(), |_| {}).unwrap();
        let (theirs, mut far) = UnixStream::pair().unwrap();
        send_with_fd(&helper, &frame(INCOMING), theirs.as_raw_fd());
        drop(theirs);
        let (event, fd) = ev_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.peer.login, "a@b");
        drop(fd);
        let mut buf = [0u8; 1];
        assert_eq!(far.read(&mut buf).unwrap(), 0, "o par vê EOF");
    }

    #[test]
    fn stray_fd_is_fatal_and_releases_pending_calls() {
        let (core, mut helper) = UnixStream::pair().unwrap();
        let (closed_tx, closed_rx) = mpsc::channel();
        let client = Client::start(core, |_, _| {}, move |w| closed_tx.send(w).unwrap()).unwrap();
        let h = std::thread::spawn(move || {
            let req = read_frame(&mut helper);
            let id = req["id"].as_u64().unwrap();
            let (mine, _t) = UnixStream::pair().unwrap();
            let body = format!(r#"{{"id":{id},"ok":true}}"#);
            send_with_fd(&helper, &frame(&body), mine.as_raw_fd());
            helper
        });
        let got = client.call(proto::request(0, "status"), Duration::from_secs(5));
        assert_eq!(got.err(), Some(CallError::Closed));
        assert_eq!(
            closed_rx.recv_timeout(Duration::from_secs(5)),
            Ok(Closed::Fatal("fd_unmatched"))
        );
        drop(h.join().unwrap());
    }

    #[test]
    fn id_zero_and_unknown_event_are_fatal() {
        for body in [
            r#"{"id":0,"ok":false,"error":"bad_frame"}"#,
            r#"{"event":"other","peer":{"login":"a","user_id":1,"stable_node_id":"n","node_name":"x","tags":[],"shared":false,"addr":""},"fd":false}"#,
        ] {
            let (core, mut helper) = UnixStream::pair().unwrap();
            let (tx, rx) = mpsc::channel();
            let _c = Client::start(core, |_, _| {}, move |w| tx.send(w).unwrap()).unwrap();
            helper.write_all(&frame(body)).unwrap();
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(Closed::Fatal(_))
            ));
        }
    }

    #[test]
    fn call_times_out_and_late_answer_is_dropped() {
        let (core, mut helper) = UnixStream::pair().unwrap();
        let client = Client::start(core, |_, _| {}, |_| {}).unwrap();
        let got = client.call(proto::request(0, "status"), Duration::from_millis(50));
        assert_eq!(got.err(), Some(CallError::Timeout));
        let req = read_frame(&mut helper);
        let body = format!(r#"{{"id":{},"ok":true}}"#, req["id"]);
        helper.write_all(&frame(&body)).unwrap();
        // O canal segue: um pedido novo ainda tem resposta.
        let h = std::thread::spawn(move || {
            let req = read_frame(&mut helper);
            let body = format!(r#"{{"id":{},"ok":true}}"#, req["id"]);
            helper.write_all(&frame(&body)).unwrap();
            helper
        });
        let (r, _) = client
            .call(proto::request(0, "status"), Duration::from_secs(5))
            .unwrap();
        assert!(r.ok);
        drop(h.join().unwrap());
    }
}
