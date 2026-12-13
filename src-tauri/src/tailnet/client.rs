//! Cliente do protocolo v1 sobre o socketpair de controle, com os descritores
//! que chegam por `SCM_RIGHTS` (contrato do fd no README do `tyba-tailnet`):
//!
//! - um leitor dedicado lê o canal o tempo todo (eventos chegam sem pedido; no
//!   macOS o buffer do socket é de 8 KiB e parar de ler trava o auxiliar);
//! - `recvmsg` sempre; `MSG_CMSG_CLOEXEC` no Linux, `fcntl(FD_CLOEXEC)` logo
//!   depois no macOS; todo descritor vira `OwnedFd` na hora, então qualquer
//!   caminho de erro o fecha;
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
/// sobra espaço para o kernel juntar alguns sem `MSG_CTRUNC`.
const MAX_FDS: usize = 8;
const CHUNK: usize = 32 << 10;

/// Um `recvmsg`: bytes e descritores, ou `Err(motivo)` fatal. `Ok((0, _))` é EOF.
fn recv_chunk(fd: RawFd, buf: &mut [u8]) -> Result<(usize, Vec<OwnedFd>), &'static str> {
    // SAFETY: CMSG_SPACE é uma conta pura.
    let space = unsafe { libc::CMSG_SPACE((MAX_FDS * std::mem::size_of::<RawFd>()) as u32) };
    // u64 para o alinhamento de `cmsghdr`.
    let mut cbuf = vec![0u64; (space as usize).div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: zerado é um msghdr válido; os ponteiros abaixo vivem até o fim.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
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
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        // ECONNRESET etc.: o canal acabou do mesmo jeito.
        return Ok((0, Vec::new()));
    };
    // Primeiro tomar posse de todo descritor (fecha em qualquer saída), só
    // depois decidir.
    let mut fds = Vec::new();
    let mut other = false;
    // SAFETY: percorre o controle que o kernel preencheu, com as macros dele.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let hdr = &*cmsg;
            if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                let bytes = hdr.cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for i in 0..bytes / std::mem::size_of::<RawFd>() {
                    let raw = std::ptr::read_unaligned(data.add(i));
                    fds.push(OwnedFd::from_raw_fd(raw));
                }
            } else {
                other = true;
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    #[cfg(not(target_os = "linux"))]
    for fd in &fds {
        // SAFETY: fd é nosso e válido.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err("ctrunc");
    }
    if other {
        return Err("cmsg");
    }
    Ok((n, fds))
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
        // SAFETY: buffers locais válidos; conta de cmsg pelas macros.
        unsafe {
            let space = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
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
            (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, fd);
            assert_eq!(
                libc::sendmsg(sock.as_raw_fd(), &msg, 0),
                data.len() as isize
            );
        }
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
