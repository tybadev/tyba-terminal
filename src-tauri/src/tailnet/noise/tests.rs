//! Vetores do canal: os dois lados em memória, em threads, sem rede. Chaves e
//! `StableNodeID`s sintéticos.

use super::*;
use std::io::Cursor;
use std::sync::mpsc;
use std::thread;

// --- cano em memória ---------------------------------------------------------

struct Tx(mpsc::Sender<Vec<u8>>);
struct Rx {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Write for Tx {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0
            .send(b.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Rx {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.buf.len() {
            match self.rx.recv() {
                Ok(b) => {
                    self.buf = b;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct End {
    rx: Rx,
    tx: Tx,
}

impl Read for End {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.rx.read(b)
    }
}
impl Write for End {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.tx.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn duplex() -> (End, End) {
    let (t1, r1) = mpsc::channel();
    let (t2, r2) = mpsc::channel();
    let rx = |rx| Rx {
        rx,
        buf: Vec::new(),
        pos: 0,
    };
    (
        End {
            rx: rx(r2),
            tx: Tx(t1),
        },
        End {
            rx: rx(r1),
            tx: Tx(t2),
        },
    )
}

const A_NODE: &str = "nA1CNTRL";
const B_NODE: &str = "nB2CNTRL";

fn binding() -> Binding<'static> {
    Binding {
        initiator: A_NODE,
        responder: B_NODE,
    }
}

fn key() -> DeviceKey {
    DeviceKey::generate().unwrap()
}

/// Roda `a` e `b` em threads, cada um com uma ponta do cano.
fn run<A, B, RA, RB>(a: A, b: B) -> (RA, RB)
where
    A: FnOnce(&mut End) -> RA + Send + 'static,
    B: FnOnce(&mut End) -> RB + Send + 'static,
    RA: Send + 'static,
    RB: Send + 'static,
{
    let (mut ea, mut eb) = duplex();
    let ta = thread::spawn(move || a(&mut ea));
    let tb = thread::spawn(move || b(&mut eb));
    (ta.join().unwrap(), tb.join().unwrap())
}

fn pair() -> (Paired, Paired, PublicKey, PublicKey) {
    let (ka, kb) = (key(), key());
    let (pa, pb) = (ka.public(), kb.public());
    let (ra, rb) = run(
        move |io| pair_initiate(&ka, &binding(), io),
        move |io| pair_respond(&PairingWindow::open(), &kb, &binding(), io),
    );
    (ra.unwrap(), rb.unwrap(), pa, pb)
}

/// Dois transportes ligados por IK.
fn ik_pair() -> (Transport, Transport) {
    let (ka, kb) = (key(), key());
    let (pa, pb) = (ka.public(), kb.public());
    let (ra, rb) = run(
        move |io| connect(&ka, &pb, &binding(), io),
        move |io| accept(&kb, &binding(), io, |k| *k == pa),
    );
    (ra.unwrap(), rb.unwrap().0)
}

/// Os quadros que `t` escreve, um a um.
fn frames_from(t: Transport, msgs: &[&[u8]]) -> Vec<Vec<u8>> {
    let (_r, mut s) = t.split(io::empty(), Vec::<u8>::new());
    for m in msgs {
        s.send(m).unwrap();
    }
    let raw = s.io.take().unwrap();
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let n = u16::from_be_bytes([raw[i], raw[i + 1]]) as usize;
        out.push(raw[i..i + 2 + n].to_vec());
        i += 2 + n;
    }
    out
}

fn reader(t: Transport, frames: &[Vec<u8>]) -> Receiver<Cursor<Vec<u8>>> {
    t.split(Cursor::new(frames.concat()), io::sink()).0
}

// --- pareamento (XX) ---------------------------------------------------------

#[test]
fn xx_pairing_agrees_and_carries_data_both_ways() {
    let (a, b, pa, pb) = pair();
    assert_eq!(a.sas, b.sas);
    assert_eq!(a.remote, pb);
    assert_eq!(b.remote, pa);

    let (ea, eb) = duplex();
    let (mut a_rx, mut a_tx) = a.transport.split(ea.rx, ea.tx);
    let (mut b_rx, mut b_tx) = b.transport.split(eb.rx, eb.tx);
    a_tx.send(b"ls -la\r").unwrap();
    assert_eq!(b_rx.recv().unwrap(), b"ls -la\r");
    b_tx.send(b"total 0\r\n").unwrap();
    b_tx.send(b"").unwrap();
    assert_eq!(a_rx.recv().unwrap(), b"total 0\r\n");
    assert_eq!(a_rx.recv().unwrap(), b"");
}

#[test]
fn xx_sas_differs_under_non_adaptive_mitm() {
    // O intermediário (coordenador comprometido) termina as duas pernas com a
    // chave dele, seguindo o protocolo sem escolher nada depois de ver o outro
    // lado: cada lado vê a chave do intermediário e um SAS diferente. Contra o
    // intermediário que mói o código, o que vale são o compromisso (os dois
    // testes seguintes) e a janela de uso único (`pairing_window_*`).
    let (ka, kb, km1, km2) = (key(), key(), key(), key());
    let (pb, pm1) = (kb.public(), km1.public());
    let (mut a_end, mut m_from_a) = duplex();
    let (mut m_to_b, mut b_end) = duplex();
    let ta = thread::spawn(move || pair_initiate(&ka, &binding(), &mut a_end).unwrap());
    let tb = thread::spawn(move || {
        pair_respond(&PairingWindow::open(), &kb, &binding(), &mut b_end).unwrap()
    });
    let tm1 = thread::spawn(move || {
        pair_respond(&PairingWindow::open(), &km1, &binding(), &mut m_from_a).unwrap()
    });
    let tm2 = thread::spawn(move || pair_initiate(&km2, &binding(), &mut m_to_b).unwrap());
    let (a, b, m1, m2) = (
        ta.join().unwrap(),
        tb.join().unwrap(),
        tm1.join().unwrap(),
        tm2.join().unwrap(),
    );
    assert_eq!(a.sas, m1.sas);
    assert_eq!(b.sas, m2.sas);
    // Chance de 10⁻⁶ de coincidir por acaso, que é a segurança do SAS.
    assert_ne!(a.sas, b.sas);
    assert_eq!(a.remote, pm1);
    assert_ne!(a.remote, pb);
}

#[test]
fn xx_initiator_that_breaks_its_commitment_is_refused() {
    // Um iniciador que tenta moer o SAS: compromete com um `n` e revela outro.
    let (ki, kr) = (key(), key());
    let (ri, rr) = run(
        move |io| {
            let mut hs = build(params_xx(), &ki, None, &binding(), true).unwrap();
            let committed = random_nonce().unwrap();
            hs_send(&mut hs, io, &commitment(&ki.public(), &committed)).unwrap();
            hs_recv(&mut hs, io, 0).unwrap();
            let other = random_nonce().unwrap();
            hs_send(&mut hs, io, other.as_slice())
        },
        move |io| pair_respond(&PairingWindow::open(), &kr, &binding(), io).map(|_| ()),
    );
    ri.unwrap();
    assert_eq!(rr.unwrap_err(), Error::Commitment);
}

#[test]
fn xx_commitment_binds_the_static_key() {
    // Compromete com outra chave estática que não a usada no handshake.
    let (ki, kr, other) = (key(), key(), key());
    let other = other.public();
    let (_, rr) = run(
        move |io| {
            let mut hs = build(params_xx(), &ki, None, &binding(), true).unwrap();
            let n = random_nonce().unwrap();
            hs_send(&mut hs, io, &commitment(&other, &n)).unwrap();
            hs_recv(&mut hs, io, 0).unwrap();
            hs_send(&mut hs, io, n.as_slice())
        },
        move |io| pair_respond(&PairingWindow::open(), &kr, &binding(), io).map(|_| ()),
    );
    assert_eq!(rr.unwrap_err(), Error::Commitment);
}

#[test]
fn xx_fails_when_node_ids_differ() {
    // O coordenador entregou a conexão a outro nó: os prólogos não batem.
    let (ka, kb) = (key(), key());
    let (ra, rb) = run(
        move |io| pair_initiate(&ka, &binding(), io).map(|_| ()),
        move |io| {
            let other = Binding {
                initiator: A_NODE,
                responder: "nOTHER",
            };
            pair_respond(&PairingWindow::open(), &kb, &other, io).map(|_| ())
        },
    );
    assert!(ra.is_err() && rb.is_err());
}

#[test]
fn pairing_window_takes_a_single_handshake() {
    // Mesmo depois de um pareamento que deu certo, a mesma janela não aceita
    // outra msg 1: o intermediário não tem uma segunda tentativa.
    let window = std::sync::Arc::new(PairingWindow::open());
    let kb = std::sync::Arc::new(key());
    for round in 0..2 {
        let (w, kb) = (window.clone(), kb.clone());
        let ka = key();
        let (ra, rb) = run(
            move |io| pair_initiate(&ka, &binding(), io).map(|_| ()),
            move |io| pair_respond(&w, &kb, &binding(), io).map(|_| ()),
        );
        if round == 0 {
            ra.unwrap();
            rb.unwrap();
            assert!(!window.is_open());
        } else {
            assert_eq!(rb.unwrap_err(), Error::WindowClosed);
            // Nada foi respondido: quem disca só vê o fim.
            assert_eq!(ra.unwrap_err(), Error::Closed);
        }
    }
}

#[test]
fn pairing_window_closes_even_when_the_first_attempt_fails() {
    // O intermediário manda a msg 1, vê a msg 2 (e o SAS da perna) e aborta:
    // a janela já fechou, e a próxima tentativa (dele ou de qualquer um) é
    // recusada.
    let window = std::sync::Arc::new(PairingWindow::open());
    let kb = std::sync::Arc::new(key());
    let (w, kb2) = (window.clone(), kb.clone());
    let km = key();
    let ((), rb) = run(
        move |io| {
            let mut hs = build(params_xx(), &km, None, &binding(), true).unwrap();
            let n = random_nonce().unwrap();
            hs_send(&mut hs, io, &commitment(&km.public(), &n)).unwrap();
            hs_recv(&mut hs, io, 0).unwrap();
            // Aborta antes da msg 3: o cano fecha ao soltar `io`.
        },
        move |io| pair_respond(&w, &kb2, &binding(), io).map(|_| ()),
    );
    assert_eq!(rb.unwrap_err(), Error::Closed);
    assert!(!window.is_open());

    let ka = key();
    let (ra, rb) = run(
        move |io| pair_initiate(&ka, &binding(), io).map(|_| ()),
        move |io| pair_respond(&window, &kb, &binding(), io).map(|_| ()),
    );
    assert_eq!(rb.unwrap_err(), Error::WindowClosed);
    assert!(ra.is_err());

    // Uma msg 1 que nem decifra também fecha.
    let window = PairingWindow::open();
    let mut junk = Cursor::new({
        let mut v = (KEY_LEN as u16).to_be_bytes().to_vec();
        v.extend([0u8; KEY_LEN]);
        v
    });
    let _ = pair_respond(&window, &key(), &binding(), &mut RwCursor(&mut junk));
    assert!(!window.is_open());
    // E conexão que cai antes de uma msg 1 inteira não fecha.
    let window = PairingWindow::open();
    let mut short = Cursor::new(vec![0u8, KEY_LEN as u8, 1, 2, 3]);
    assert_eq!(
        pair_respond(&window, &key(), &binding(), &mut RwCursor(&mut short)).unwrap_err(),
        Error::Truncated
    );
    assert!(window.is_open());
}

/// Lê de um cursor e descarta o que se escreve.
struct RwCursor<'a>(&'a mut Cursor<Vec<u8>>);
impl Read for RwCursor<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for RwCursor<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn bad_bindings_are_refused() {
    let k = key();
    let mut io = duplex().0;
    for (i, r) in [
        ("", B_NODE),
        (A_NODE, "n o"),
        (A_NODE, "nó"),
        (&*"n".repeat(MAX_NODE_ID + 1), B_NODE),
    ] {
        let b = Binding {
            initiator: i,
            responder: r,
        };
        assert_eq!(
            pair_initiate(&k, &b, &mut io).unwrap_err(),
            Error::BadBinding
        );
    }
    // Comprimento por prefixo: "ab"+"c" ≠ "a"+"bc".
    let p1 = prologue(&Binding {
        initiator: "ab",
        responder: "c",
    })
    .unwrap();
    let p2 = prologue(&Binding {
        initiator: "a",
        responder: "bc",
    })
    .unwrap();
    assert_ne!(p1, p2);
}

#[test]
fn sas_is_six_digits_in_two_groups() {
    assert_eq!(Sas(12345).to_string(), "012 345");
    assert_eq!(Sas(0).to_string(), "000 000");
    assert_eq!(Sas(999_999).to_string(), "999 999");
    let s = Sas::from_handshake_hash(&[1u8; 32]);
    assert!(s.value() < 1_000_000);
    assert_eq!(s, Sas::from_handshake_hash(&[1u8; 32]));
    assert_ne!(s, Sas::from_handshake_hash(&[2u8; 32]));
}

// --- reconexão (IK) ----------------------------------------------------------

#[test]
fn ik_with_pinned_keys_connects() {
    let (a, b) = ik_pair();
    let frames = frames_from(a, &[b"one", b"two"]);
    let mut r = reader(b, &frames);
    assert_eq!(r.recv().unwrap(), b"one");
    assert_eq!(r.recv().unwrap(), b"two");
    assert_eq!(r.recv().unwrap_err(), Error::Closed);
}

#[test]
fn ik_fails_when_initiator_pinned_the_wrong_key() {
    let (ka, kb, wrong) = (key(), key(), key());
    let (pa, wrong) = (ka.public(), wrong.public());
    let (ra, rb) = run(
        move |io| connect(&ka, &wrong, &binding(), io).map(|_| ()),
        move |io| accept(&kb, &binding(), io, |k| *k == pa).map(|_| ()),
    );
    // Quem atende não decifra a 1ª mensagem; quem disca vê o fim.
    assert_eq!(rb.unwrap_err(), Error::Decrypt);
    assert!(ra.is_err());
}

#[test]
fn ik_refuses_a_key_that_is_not_pinned() {
    let (ka, kb, pinned) = (key(), key(), key());
    let (pb, pinned) = (kb.public(), pinned.public());
    let (ra, rb) = run(
        move |io| connect(&ka, &pb, &binding(), io).map(|_| ()),
        move |io| {
            let mut seen = None;
            let r = accept(&kb, &binding(), io, |k| {
                seen = Some(*k);
                *k == pinned
            });
            (r.map(|_| ()), seen)
        },
    );
    let (rb, seen) = rb;
    assert_eq!(rb.unwrap_err(), Error::Unauthorized);
    assert!(seen.is_some());
    // Nada foi respondido: quem disca só vê o fim.
    assert_eq!(ra.unwrap_err(), Error::Closed);
}

#[test]
fn ik_fails_when_node_ids_differ() {
    let (ka, kb) = (key(), key());
    let (pa, pb) = (ka.public(), kb.public());
    let (ra, rb) = run(
        move |io| connect(&ka, &pb, &binding(), io).map(|_| ()),
        move |io| {
            let swapped = Binding {
                initiator: B_NODE,
                responder: A_NODE,
            };
            accept(&kb, &swapped, io, |k| *k == pa).map(|_| ())
        },
    );
    assert_eq!(rb.unwrap_err(), Error::Decrypt);
    assert!(ra.is_err());
}

#[test]
fn oversized_handshake_frame_is_refused() {
    let kb = key();
    let mut evil = Cursor::new({
        let mut v = ((MAX_HANDSHAKE + 1) as u16).to_be_bytes().to_vec();
        v.extend(vec![0u8; MAX_HANDSHAKE + 1]);
        v
    });
    let r = accept(&kb, &binding(), &mut RwCursor(&mut evil), |_| true);
    assert_eq!(r.unwrap_err(), Error::BadFrame);
}

// --- transporte --------------------------------------------------------------

#[test]
fn tampered_message_fails_and_breaks_the_channel() {
    let (a, b) = ik_pair();
    let mut frames = frames_from(a, &[b"echo hi", b"next"]);
    let last = frames[0].len() - 1;
    frames[0][last] ^= 0x01;
    let mut r = reader(b, &frames);
    assert_eq!(r.recv().unwrap_err(), Error::Decrypt);
    assert!(r.is_broken());
    // O quadro seguinte, mesmo íntegro, não é lido: o canal já fechou.
    assert_eq!(r.recv().unwrap_err(), Error::Broken);
}

#[test]
fn replay_fails() {
    let (a, b) = ik_pair();
    let frames = frames_from(a, &[b"rm -rf build"]);
    let mut r = reader(b, &[frames[0].clone(), frames[0].clone()]);
    assert_eq!(r.recv().unwrap(), b"rm -rf build");
    assert_eq!(r.recv().unwrap_err(), Error::Decrypt);
}

#[test]
fn reorder_fails() {
    let (a, b) = ik_pair();
    let frames = frames_from(a, &[b"first", b"second"]);
    let mut r = reader(b, &[frames[1].clone(), frames[0].clone()]);
    assert_eq!(r.recv().unwrap_err(), Error::Decrypt);
}

#[test]
fn dropped_message_fails() {
    let (a, b) = ik_pair();
    let frames = frames_from(a, &[b"first", b"second"]);
    let mut r = reader(b, &frames[1..]);
    assert_eq!(r.recv().unwrap_err(), Error::Decrypt);
}

#[test]
fn reflected_message_fails() {
    // Quem está no meio devolve a A os quadros que o próprio A mandou: não
    // passam como se viessem de B (uma chave por direção).
    let (a, _b) = ik_pair();
    let (back, rx) = mpsc::channel();
    let (mut a_rx, mut a_tx) = a.split(
        Rx {
            rx,
            buf: Vec::new(),
            pos: 0,
        },
        Vec::<u8>::new(),
    );
    a_tx.send(b"x").unwrap();
    a_tx.send(b"y").unwrap();
    back.send(a_tx.io.take().unwrap()).unwrap();
    drop(back);
    assert_eq!(a_rx.recv().unwrap_err(), Error::Decrypt);
}

#[test]
fn max_size_message_round_trips_and_larger_is_refused() {
    let (a, b) = ik_pair();
    let big = vec![0xabu8; MAX_PLAINTEXT];
    let (_r, mut s) = a.split(io::empty(), Vec::<u8>::new());
    assert_eq!(
        s.send(&vec![0u8; MAX_PLAINTEXT + 1]).unwrap_err(),
        Error::TooLarge
    );
    // Recusar o grande não quebra o canal.
    assert!(!s.is_broken());
    s.send(&big).unwrap();
    let raw = s.io.take().unwrap();
    assert_eq!(raw.len(), 2 + MAX_MESSAGE);
    assert_eq!(&raw[..2], &[0xff, 0xff]);
    let mut r = b.split(Cursor::new(raw), io::sink()).0;
    assert_eq!(r.recv().unwrap(), big);
}

#[test]
fn short_frames_and_truncation_are_fatal() {
    let (_, b) = ik_pair();
    let mut r = b
        .split(Cursor::new(vec![0, 5, 1, 2, 3, 4, 5]), io::sink())
        .0;
    assert_eq!(r.recv().unwrap_err(), Error::BadFrame);
    assert!(r.is_broken());

    let (a, b) = ik_pair();
    let mut f = frames_from(a, &[b"hello"]).remove(0);
    f.truncate(f.len() - 3);
    let mut r = b.split(Cursor::new(f), io::sink()).0;
    assert_eq!(r.recv().unwrap_err(), Error::Truncated);

    let (_, b) = ik_pair();
    let mut r = b.split(Cursor::new(vec![0x00]), io::sink()).0;
    assert_eq!(r.recv().unwrap_err(), Error::Truncated);
}

#[test]
fn a_fatal_error_breaks_both_halves() {
    let (_, b) = ik_pair();
    let (mut r, mut s) = b.split(Cursor::new(vec![0, 1, 0]), Vec::<u8>::new());
    assert!(r.recv().is_err());
    assert_eq!(s.send(b"x").unwrap_err(), Error::Broken);
    assert!(s.is_broken());
}

#[test]
fn write_error_is_fatal() {
    struct Fails;
    impl Write for Fails {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (a, _) = ik_pair();
    let (_, mut s) = a.split(io::empty(), Fails);
    assert_eq!(
        s.send(b"x").unwrap_err(),
        Error::Io(io::ErrorKind::BrokenPipe)
    );
    assert_eq!(s.send(b"y").unwrap_err(), Error::Broken);
}

#[test]
fn rekey_happens_on_both_sides_in_step() {
    let (mut a, mut b) = ik_pair();
    a.rekey_every = 4;
    b.rekey_every = 4;
    let msgs: Vec<Vec<u8>> = (0..13u8).map(|i| vec![i; 3]).collect();
    let refs: Vec<&[u8]> = msgs.iter().map(Vec::as_slice).collect();
    let frames = frames_from(a, &refs);
    let mut r = reader(b, &frames);
    for m in &msgs {
        assert_eq!(&r.recv().unwrap(), m);
    }

    // Prova de que trocou de chave: quem não faz rekey falha no nonce 4. A
    // confirmação do IK já gastou o nonce 0, então é a 4ª mensagem.
    let (mut a, mut b) = ik_pair();
    a.rekey_every = 4;
    b.rekey_every = 0;
    let frames = frames_from(a, &refs[..4]);
    let mut r = reader(b, &frames);
    for m in &msgs[..3] {
        assert_eq!(&r.recv().unwrap(), m);
    }
    assert_eq!(r.recv().unwrap_err(), Error::Decrypt);
}

#[test]
fn rekey_interval_is_the_documented_one() {
    let (a, _) = ik_pair();
    assert_eq!(a.rekey_every, REKEY_EVERY);
    assert!(due(REKEY_EVERY, REKEY_EVERY));
    assert!(!due(0, REKEY_EVERY));
    assert!(!due(REKEY_EVERY - 1, REKEY_EVERY));
    assert!(!due(5, 0));
}

#[test]
fn split_halves_work_across_threads() {
    let (a, b) = ik_pair();
    let (ea, eb) = duplex();
    let (mut a_rx, mut a_tx) = a.split(ea.rx, ea.tx);
    let (mut b_rx, mut b_tx) = b.split(eb.rx, eb.tx);
    let echo = thread::spawn(move || {
        for _ in 0..100 {
            let m = b_rx.recv().unwrap();
            b_tx.send(&m).unwrap();
        }
    });
    let reader = thread::spawn(move || (0..100).map(|_| a_rx.recv().unwrap()).collect::<Vec<_>>());
    for i in 0..100u32 {
        a_tx.send(&i.to_be_bytes()).unwrap();
    }
    echo.join().unwrap();
    let got = reader.join().unwrap();
    for (i, m) in got.iter().enumerate() {
        assert_eq!(m, &(i as u32).to_be_bytes());
    }
}

#[test]
fn ik_replayed_first_message_never_connects() {
    // Quem gravou a 1ª mensagem do IK repete para quem atende: sem a
    // confirmação, que depende da efêmera nova de quem atende, não conecta.
    let (ka, kb) = (key(), key());
    let (pa, pb) = (ka.public(), kb.public());
    let kb = std::sync::Arc::new(kb);
    let kb2 = kb.clone();
    // Uma conexão de verdade, gravando o que quem disca escreve.
    let (ea, eb) = duplex();
    let (tap_tx, tap_rx) = mpsc::channel::<Vec<u8>>();
    struct Tap(Tx, mpsc::Sender<Vec<u8>>);
    impl Write for Tap {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let _ = self.1.send(b.to_vec());
            self.0.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    struct Rw<R, W>(R, W);
    impl<R: Read, W> Read for Rw<R, W> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
    impl<R, W: Write> Write for Rw<R, W> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.1.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.1.flush()
        }
    }
    let ta = thread::spawn(move || {
        let mut io = Rw(ea.rx, Tap(ea.tx, tap_tx));
        connect(&ka, &pb, &binding(), &mut io).map(|_| ())
    });
    let tb = thread::spawn(move || {
        let mut io = eb;
        accept(&kb, &binding(), &mut io, |k| *k == pa).map(|_| ())
    });
    ta.join().unwrap().unwrap();
    tb.join().unwrap().unwrap();
    // `write_frame` escreve um quadro por chamada: a 1ª mensagem e a
    // confirmação de verdade.
    let first = tap_rx.recv().unwrap();
    let confirmation = tap_rx.recv().unwrap();
    assert_eq!(confirmation.len(), 2 + TAG_LEN);
    // Repetidas as duas: a confirmação gravada foi cifrada com a efêmera da
    // conexão antiga de quem atende, não com a nova.
    let (mut evil, mut victim) = duplex();
    let tb = thread::spawn(move || accept(&kb2, &binding(), &mut victim, |k| *k == pa).map(|_| ()));
    evil.write_all(&first).unwrap();
    let mut len = [0u8; 2];
    evil.read_exact(&mut len).unwrap();
    let mut resp = vec![0u8; u16::from_be_bytes(len) as usize];
    evil.read_exact(&mut resp).unwrap();
    evil.write_all(&confirmation).unwrap();
    assert_eq!(tb.join().unwrap().unwrap_err(), Error::Decrypt);
}
