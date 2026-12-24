//! O fluxo entre dois lados em memória (socket local, Noise real do T3),
//! cada um com a própria pasta temporária. Tudo sintético.

use super::super::tests::{base, me, peer};
use super::super::{Access, Direction};
use super::*;
use std::thread;

// --- máquina de estados pura ---------------------------------------------------

fn remote(b: &[u8]) -> Input {
    Input::Remote(Ok(b.to_vec()))
}

#[test]
fn confirmation_needs_both_sides_in_any_order() {
    let mut c = Confirmation::default();
    assert_eq!(
        c.step(Input::Local(Decision::Confirm)),
        Step::go(Some(CONFIRM))
    );
    assert_eq!(
        c.step(Input::Local(Decision::Confirm)),
        Step::go(None),
        "confirmar de novo não manda de novo"
    );
    assert_eq!(c.step(remote(&[CONFIRM])), Step::end(None, Ok(())));
    assert_eq!(c.step(Input::Timeout), Step::go(None), "acabou, acabou");

    let mut c = Confirmation::default();
    assert_eq!(c.step(remote(&[CONFIRM])), Step::go(None));
    assert_eq!(
        c.step(Input::Local(Decision::Confirm)),
        Step::end(Some(CONFIRM), Ok(()))
    );
}

#[test]
fn confirmation_failures_are_never_silent() {
    let fail = |inputs: Vec<Input>| {
        let mut c = Confirmation::default();
        inputs
            .into_iter()
            .map(|i| c.step(i))
            .find_map(|s| s.end)
            .unwrap()
    };
    assert_eq!(
        fail(vec![remote(&[CONFIRM]), remote(&[CONFIRM])]),
        Err(Failure::Protocol)
    );
    assert_eq!(fail(vec![remote(b"x")]), Err(Failure::Protocol));
    assert_eq!(fail(vec![remote(&[])]), Err(Failure::Protocol));
    assert_eq!(fail(vec![remote(&[CANCEL])]), Err(Failure::RemoteCancelled));
    assert_eq!(
        fail(vec![Input::Local(Decision::Confirm), Input::Timeout]),
        Err(Failure::TimedOut)
    );
    assert_eq!(
        fail(vec![Input::Local(Decision::Cancel)]),
        Err(Failure::Cancelled)
    );
    // `Closed` não é fim proposital.
    assert_eq!(
        fail(vec![
            Input::Local(Decision::Confirm),
            Input::Remote(Err(noise::Error::Closed))
        ]),
        Err(Failure::Channel(noise::Error::Closed))
    );
    let mut c = Confirmation::default();
    assert_eq!(c.step(Input::Timeout).send, Some(CANCEL));
}

// --- dois lados ------------------------------------------------------------------

struct Side {
    _dir: tempfile::TempDir,
    store: Pairings,
    key: DeviceKey,
    me: SelfInfo,
    peer: PeerInfo,
}

fn side(my_id: &str, peer_id: &str) -> Side {
    let dir = base();
    let store = Pairings::open(true, dir.path()).unwrap();
    Side {
        _dir: dir,
        store,
        key: DeviceKey::generate().unwrap(),
        me: me(my_id),
        peer: peer(peer_id),
    }
}

impl Side {
    fn ctx(&self, timeout: Duration) -> Ctx<'_> {
        Ctx {
            key: &self.key,
            me: &self.me,
            peer: &self.peer,
            store: &self.store,
            confirm_timeout: timeout,
            hello_timeout: HELLO_TIMEOUT,
            on_peer_confirm: None,
            label: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Plan {
    Confirm,
    /// Confirma depois de o outro lado já ter cancelado e fechado.
    ConfirmLate,
    Cancel,
    Nothing,
}

fn act(c: &Control, p: Plan) {
    match p {
        Plan::Confirm => c.confirm(),
        Plan::ConfirmLate => {
            thread::sleep(Duration::from_millis(300));
            c.confirm()
        }
        Plan::Cancel => c.cancel(),
        Plan::Nothing => {}
    }
}

type Out = (Result<Device, Failure>, Option<Sas>);

/// A disca, B atende na `window`.
fn run(
    a: &Side,
    b: &Side,
    window: &Window,
    plans: (Plan, Plan),
    timeouts: (u64, u64),
) -> (Out, Out) {
    let (ta, tb) = UnixStream::pair().unwrap();
    thread::scope(|s| {
        let ha = s.spawn(|| {
            let mut sas = None;
            let ctx = a.ctx(Duration::from_millis(timeouts.0));
            let r = initiate(&ctx, ta, |x, _, ctl| {
                sas = Some(x);
                act(&ctl, plans.0);
            });
            (r, sas)
        });
        let hb = s.spawn(|| {
            let mut sas = None;
            let ctx = b.ctx(Duration::from_millis(timeouts.1));
            let r = respond(window, &ctx, tb, |x, p, ctl| {
                assert_eq!(Some(p.stable_node_id()), a.me.stable_node_id.as_deref());
                sas = Some(x);
                act(&ctl, plans.1);
            });
            (r, sas)
        });
        (ha.join().unwrap(), hb.join().unwrap())
    })
}

#[test]
fn both_confirm_pairs_both_sides_with_the_same_sas() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let w = Window::open();
    let ((ra, sa), (rb, sb)) = run(&a, &b, &w, (Plan::Confirm, Plan::Confirm), (5000, 5000));
    let (da, db) = (ra.unwrap(), rb.unwrap());
    assert_eq!(sa.unwrap(), sb.unwrap());
    assert_eq!(da.device_pubkey, b.key.public());
    assert_eq!(da.stable_node_id, "nB");
    assert_eq!(db.device_pubkey, a.key.public());
    assert_eq!(db.stable_node_id, "nA");
    assert_eq!(a.store.list(), vec![da.clone()]);
    assert_eq!(b.store.list(), vec![db.clone()]);
    assert!(!w.is_open(), "a janela foi usada");

    // Mão única: A discou (pediu), B abriu a janela (deixou).
    assert_eq!(da.access, Access::Outgoing, "quem pede só acessa");
    assert_eq!(db.access, Access::Incoming, "quem deixa só é acessado");
    // O portão de B aceita A; o cliente de B não disca A.
    let va = check_peer(&b.me, &b.peer).unwrap();
    assert!(b.store.authorize(&a.key.public(), &va, Direction::In));
    assert!(!b.store.authorize(&a.key.public(), &va, Direction::Out));
    // O cliente de A disca B; o portão de A recusa B.
    let vb = check_peer(&a.me, &a.peer).unwrap();
    assert!(a.store.authorize(&b.key.public(), &vb, Direction::Out));
    assert!(!a.store.authorize(&b.key.public(), &vb, Direction::In));
}

/// Parear de novo no outro sentido (B pede, A deixa) soma: os dois lados
/// ficam com `Both`, e cada um autoriza nas duas direções.
#[test]
fn pairing_back_the_other_way_gives_both_ways() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let w = Window::open();
    let ((ra, _), (rb, _)) = run(&a, &b, &w, (Plan::Confirm, Plan::Confirm), (5000, 5000));
    let created = ra.unwrap().created_at;
    rb.unwrap();
    // Agora B disca e A atende.
    let w = Window::open();
    let ((rb, _), (ra, _)) = run(&b, &a, &w, (Plan::Confirm, Plan::Confirm), (5000, 5000));
    let (db, da) = (rb.unwrap(), ra.unwrap());
    assert_eq!(da.access, Access::Both);
    assert_eq!(db.access, Access::Both);
    assert_eq!(da.created_at, created, "o pareamento é o mesmo");
    assert_eq!(a.store.list().len(), 1);
    assert_eq!(b.store.list().len(), 1);
    let vb = check_peer(&a.me, &a.peer).unwrap();
    let va = check_peer(&b.me, &b.peer).unwrap();
    for dir in [Direction::In, Direction::Out] {
        assert!(a.store.authorize(&b.key.public(), &vb, dir));
        assert!(b.store.authorize(&a.key.public(), &va, dir));
    }
}

#[test]
fn confirmation_on_one_side_only_saves_nothing() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let w = Window::open();
    // A confirma; o dono de B não faz nada e o prazo de B passa.
    let ((ra, sa), (rb, sb)) = run(&a, &b, &w, (Plan::Confirm, Plan::Nothing), (5000, 300));
    assert!(sa.is_some() && sb.is_some());
    assert_eq!(rb.unwrap_err(), Failure::TimedOut);
    assert_eq!(ra.unwrap_err(), Failure::RemoteCancelled);
    assert!(
        a.store.list().is_empty(),
        "A tinha a própria confirmação, não a de B"
    );
    assert!(b.store.list().is_empty());
}

#[test]
fn cancel_on_either_side_saves_nothing() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let ((ra, _), (rb, _)) = run(
        &a,
        &b,
        &Window::open(),
        (Plan::Confirm, Plan::Cancel),
        (5000, 5000),
    );
    assert_eq!(rb.unwrap_err(), Failure::Cancelled);
    assert_eq!(ra.unwrap_err(), Failure::RemoteCancelled);
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

/// A corrida do CI (bug `tailnet-pairing-cancel-instavel`): A confirma
/// quando B já cancelou e fechou. A tem de ver o cancelamento de B (que está
/// no buffer dele), não a escrita do `CONFIRM` quebrando.
#[test]
fn confirm_after_the_other_side_cancelled_shows_remote_cancelled() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let ((ra, _), (rb, _)) = run(
        &a,
        &b,
        &Window::open(),
        (Plan::ConfirmLate, Plan::Cancel),
        (5000, 5000),
    );
    assert_eq!(rb.unwrap_err(), Failure::Cancelled);
    assert_eq!(ra.unwrap_err(), Failure::RemoteCancelled);
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

#[test]
fn window_used_twice_is_refused_visibly() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let w = Window::open();
    // A primeira tentativa acaba sem gravar...
    let (_, (rb, _)) = run(&a, &b, &w, (Plan::Cancel, Plan::Nothing), (5000, 5000));
    assert_eq!(rb.unwrap_err(), Failure::RemoteCancelled);
    // ... e a janela já não aceita outra, nem com os dois confirmando.
    let ((ra, sa), (rb, sb)) = run(&a, &b, &w, (Plan::Confirm, Plan::Confirm), (5000, 5000));
    assert_eq!(rb.unwrap_err(), Failure::WindowClosed);
    // B fecha sem ler nem responder: A vê o canal cair (no handshake ou já
    // ao preparar o socket, conforme a ordem).
    assert!(ra.is_err());
    assert!(sa.is_none() && sb.is_none());
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

#[test]
fn expired_window_is_refused() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let w = Window::open_for(Duration::ZERO);
    let ((ra, _), (rb, _)) = run(&a, &b, &w, (Plan::Confirm, Plan::Confirm), (5000, 5000));
    assert_eq!(rb.unwrap_err(), Failure::WindowExpired);
    assert!(ra.is_err());
}

#[test]
fn whois_refusal_exchanges_no_byte_and_keeps_the_window() {
    type Case = (&'static str, fn(&mut PeerInfo), Refusal);
    let cases: [Case; 4] = [
        ("tag", |p| p.tagged = true, Refusal::Tagged),
        ("compartilhado", |p| p.shared = true, Refusal::Shared),
        ("outro usuário", |p| p.user_id = 7, Refusal::OtherUser),
        (
            "outro login",
            |p| p.login = Some("outra@example.com".into()),
            Refusal::OtherUser,
        ),
    ];
    for (what, tweak, why) in cases {
        let mut b = side("nB", "nA");
        tweak(&mut b.peer);
        let w = Window::open();
        let (mut other, conn) = UnixStream::pair().unwrap();
        // O "par" já mandou bytes: a recusa nem os lê.
        other.write_all(&[0, 32]).unwrap();
        let r = respond(&w, &b.ctx(CONFIRM_TIMEOUT), conn, |_, _, _| {
            panic!("sem SAS")
        });
        assert_eq!(r.unwrap_err(), Failure::Refused(why), "{what}");
        assert!(w.is_open(), "{what}: a janela segue aberta");
        let mut buf = [0u8; 4];
        // No Linux, fechar um socket Unix com bytes não lidos chega ao par como
        // ECONNRESET em vez de EOF; os dois dizem "nada respondido".
        match other.read(&mut buf) {
            Ok(n) => assert_eq!(n, 0, "{what}: nada respondido"),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{what}"),
        }
        assert!(b.store.list().is_empty());

        // O mesmo vale para quem disca.
        let mut a = side("nA", "nB");
        tweak(&mut a.peer);
        let (mut other, conn) = UnixStream::pair().unwrap();
        let r = initiate(&a.ctx(CONFIRM_TIMEOUT), conn, |_, _, _| panic!("sem SAS"));
        assert_eq!(r.unwrap_err(), Failure::Refused(why), "{what}");
        assert_eq!(other.read(&mut buf).unwrap(), 0, "{what}: nada mandado");
    }
}

// --- achados do gate do T4 ---------------------------------------------------

/// O `Control` só nasce no SAS e vale só para a sua tentativa: o de uma
/// tentativa anterior, confirmado antes (e durante) a seguinte, não conta.
#[test]
fn confirmation_from_before_the_sas_does_not_count() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    // 1ª tentativa: B guarda o controle; A cancela.
    let (ta, tb) = UnixStream::pair().unwrap();
    let stale: Mutex<Option<Control>> = Mutex::new(None);
    thread::scope(|s| {
        s.spawn(|| initiate(&a.ctx(Duration::from_secs(5)), ta, |_, _, c| c.cancel()));
        let r = respond(
            &Window::open(),
            &b.ctx(Duration::from_secs(5)),
            tb,
            |_, _, c| {
                *stale.lock().unwrap() = Some(c);
            },
        );
        assert_eq!(r.unwrap_err(), Failure::RemoteCancelled);
    });
    let stale = stale.into_inner().unwrap().unwrap();
    // 2ª: o controle velho confirma antes do handshake e antes do SAS novo;
    // A confirma; o dono de B não faz nada nesta. Nada grava.
    stale.confirm();
    let (ta, tb) = UnixStream::pair().unwrap();
    let ((ra, _), (rb, sb)) = thread::scope(|s| {
        let ha = s.spawn(|| {
            let r = initiate(&a.ctx(Duration::from_secs(5)), ta, |x, _, c| {
                stale.confirm();
                c.confirm();
                let _ = x;
            });
            (r, ())
        });
        let hb = s.spawn(|| {
            let mut sas = None;
            let r = respond(
                &Window::open(),
                &b.ctx(Duration::from_millis(300)),
                tb,
                |x, _, _| {
                    stale.confirm();
                    sas = Some(x);
                },
            );
            (r, sas)
        });
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert!(sb.is_some());
    assert_eq!(rb.unwrap_err(), Failure::TimedOut);
    assert_eq!(ra.unwrap_err(), Failure::RemoteCancelled);
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

/// O probe do revisor: um iniciador que solta 20 bytes a cada 300 ms contra
/// uma janela de 500 ms. Cada leitura chega antes do prazo de leitura, mas o
/// prazo é absoluto: acaba sem SAS logo depois dos 500 ms.
#[test]
fn slow_drip_cannot_stretch_the_window() {
    let b = side("nB", "nA");
    let w = Window::open_for(Duration::from_millis(500));
    let (mut other, conn) = UnixStream::pair().unwrap();
    let drip = thread::spawn(move || {
        // Um tamanho de msg 1 aceitável e depois o corpo, devagar.
        let mut first = vec![0u8, 200];
        first.extend([0u8; 18]);
        let mut chunk = first;
        for _ in 0..20 {
            if other.write_all(&chunk).is_err() {
                return;
            }
            chunk = vec![0u8; 20];
            thread::sleep(Duration::from_millis(300));
        }
    });
    let started = Instant::now();
    let r = respond(&w, &b.ctx(CONFIRM_TIMEOUT), conn, |_, _, _| {
        panic!("sem SAS")
    });
    let took = started.elapsed();
    // Sem msg 1 inteira até o prazo: a janela venceu (nenhuma a tomou).
    assert_eq!(r.unwrap_err(), Failure::WindowExpired);
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert!(!w.is_open());
    assert!(b.store.list().is_empty());
    drip.join().unwrap();
}

/// A msg 1 que chega inteira depois do prazo é recusada (o `claim` confere).
#[test]
fn first_message_after_the_deadline_is_refused() {
    let w = PairingWindow::open_until(Instant::now());
    assert!(!w.is_open());
    let key = DeviceKey::generate().unwrap();
    let b = Binding {
        initiator: "nA",
        responder: "nB",
    };
    let (mut ta, mut tb) = UnixStream::pair().unwrap();
    let ka = DeviceKey::generate().unwrap();
    let h = thread::spawn(move || {
        let _ = noise::pair_initiate(
            &ka,
            &Binding {
                initiator: "nA",
                responder: "nB",
            },
            &mut ta,
        );
    });
    let r = noise::pair_respond(&w, &key, &b, &mut tb);
    assert_eq!(r.unwrap_err(), noise::Error::WindowClosed);
    drop(tb);
    h.join().unwrap();
}

/// Fechar a janela derruba o handshake em curso e impede tentativa nova.
#[test]
fn closing_the_window_aborts_the_attempt_in_progress() {
    let b = side("nB", "nA");
    let w = Window::open();
    // O "par" conecta e fica calado: B espera a msg 1.
    let (_other, conn) = UnixStream::pair().unwrap();
    let started = Instant::now();
    let r = thread::scope(|s| {
        let h = s.spawn(|| {
            respond(&w, &b.ctx(CONFIRM_TIMEOUT), conn, |_, _, _| {
                panic!("sem SAS")
            })
        });
        thread::sleep(Duration::from_millis(100));
        w.close();
        h.join().unwrap()
    });
    assert_eq!(r.unwrap_err(), Failure::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!w.is_open());
    let (_other, conn) = UnixStream::pair().unwrap();
    let r = respond(&w, &b.ctx(CONFIRM_TIMEOUT), conn, |_, _, _| {
        panic!("sem SAS")
    });
    assert_eq!(r.unwrap_err(), Failure::WindowClosed);
    assert!(b.store.list().is_empty());
}

/// Uma conexão cuja escrita passa a falhar quando o teste manda.
struct FailWrite {
    inner: UnixStream,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Read for FailWrite {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for FailWrite {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Conn for FailWrite {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(FailWrite {
            inner: self.inner.try_clone()?,
            fail: self.fail.clone(),
        })
    }
    fn shutdown(&self) {
        Conn::shutdown(&self.inner)
    }
    fn shutdown_write(&self) {
        Conn::shutdown_write(&self.inner)
    }
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(d)
    }
}

/// B já tem a confirmação de A; a do dono de B fecharia em `Ok`, mas o
/// `CONFIRM` final não sai: B não grava, e A também não.
#[test]
fn final_confirm_that_is_not_sent_saves_nothing() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tb = FailWrite {
        inner: tb,
        fail: fail.clone(),
    };
    let w = Window::open();
    let (ra, rb) = thread::scope(|s| {
        let ha = s.spawn(|| initiate(&a.ctx(Duration::from_secs(5)), ta, |_, _, c| c.confirm()));
        let hb = s.spawn(|| {
            respond(&w, &b.ctx(Duration::from_secs(5)), tb, move |_, _, c| {
                thread::spawn(move || {
                    // Tempo de sobra para o CONFIRM de A chegar antes.
                    thread::sleep(Duration::from_millis(300));
                    fail.store(true, std::sync::atomic::Ordering::SeqCst);
                    c.confirm();
                });
            })
        });
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert!(matches!(rb, Err(Failure::Channel(_))), "{rb:?}");
    assert!(matches!(ra, Err(Failure::Channel(_))), "{ra:?}");
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

// --- achados do gate do T6b -----------------------------------------------------

/// O `pump` do auxiliar Go (`tailnet/server.go`): copia nos dois sentidos e,
/// quando um lado acaba (EOF ou erro), fecha os dois. Sem meio-fechamento.
fn go_pump(a: UnixStream, b: UnixStream) {
    let copy = |mut from: UnixStream, mut to: UnixStream, ends: [UnixStream; 2]| {
        thread::spawn(move || {
            let _ = io::copy(&mut from, &mut to);
            for s in ends {
                let _ = s.shutdown(Shutdown::Both);
            }
        })
    };
    let ends = || [a.try_clone().unwrap(), b.try_clone().unwrap()];
    let (e1, e2) = (ends(), ends());
    copy(a.try_clone().unwrap(), b.try_clone().unwrap(), e1);
    copy(b, a, e2);
}

/// Uma conexão cuja leitura demora depois de receber (a thread que lê do
/// lado de A ainda não chegou ao `CANCEL` quando o `CONFIRM` quebra).
struct SlowRead {
    inner: UnixStream,
    slow: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Read for SlowRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if self.slow.load(std::sync::atomic::Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(150));
        }
        Ok(n)
    }
}

impl Write for SlowRead {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Conn for SlowRead {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(SlowRead {
            inner: self.inner.try_clone()?,
            slow: self.slow.clone(),
        })
    }
    fn shutdown(&self) {
        Conn::shutdown(&self.inner)
    }
    fn shutdown_write(&self) {
        Conn::shutdown_write(&self.inner)
    }
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(d)
    }
}

/// O caminho real (gate do T6b): entre A e B, o `pump` do auxiliar. B
/// cancela; o `pump` vê o EOF de B e fecha a conexão de A inteira. A
/// confirma quando o `CANCEL` já está no buffer dele, mas ainda não foi
/// lido: o `CONFIRM` quebra na escrita, e A tem de ler até achar o `CANCEL`
/// em vez de dizer falha de canal.
#[test]
fn confirm_through_the_helper_pump_after_cancel_shows_remote_cancelled() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, ra) = UnixStream::pair().unwrap();
    let (rb, tb) = UnixStream::pair().unwrap();
    go_pump(ra, rb);
    let slow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ta = SlowRead {
        inner: ta,
        slow: slow.clone(),
    };
    let w = Window::open();
    let (ra, rb) = thread::scope(|s| {
        let ha = s.spawn(|| {
            initiate(&a.ctx(Duration::from_secs(5)), ta, |_, _, c| {
                slow.store(true, std::sync::atomic::Ordering::SeqCst);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(100));
                    c.confirm();
                });
            })
        });
        let hb = s.spawn(|| respond(&w, &b.ctx(Duration::from_secs(5)), tb, |_, _, c| c.cancel()));
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert_eq!(rb.unwrap_err(), Failure::Cancelled);
    assert_eq!(ra.unwrap_err(), Failure::RemoteCancelled);
    assert!(a.store.list().is_empty() && b.store.list().is_empty());
}

// --- versão do pareamento e nome do aparelho (T7b) ---------------------------------

/// O lado da versão 1 (T4), como era: depois do XX, a confirmação direto
/// (sem `HELLO`). O dono de lá confirma na hora — o pior caso, em que ele
/// gravaria se recebesse um `CONFIRM`. `Ok` = teria gravado.
fn old_v1_confirm(conn: UnixStream, paired: Paired) -> Result<(), Failure> {
    let reader = conn.try_clone().unwrap();
    let (mut rx, mut tx) = paired.transport.split(reader, conn);
    let mut c = Confirmation::default();
    let mut step = c.step(Input::Local(Decision::Confirm));
    loop {
        if let Some(b) = step.send {
            let _ = tx.send(&[b]);
        }
        if let Some(end) = step.end {
            return end;
        }
        step = c.step(Input::Remote(rx.recv()));
    }
}

fn binding() -> Binding<'static> {
    Binding {
        initiator: "nA",
        responder: "nB",
    }
}

/// Lado novo disca, lado antigo (v1) atende: os dois falham fechados, sem
/// código na tela nova e sem gravar em nenhum dos dois.
#[test]
fn a_v1_responder_and_a_new_initiator_both_fail_closed() {
    let (a, old) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let window = PairingWindow::open();
    let (ra, rold) = thread::scope(|s| {
        let ha = s.spawn(|| {
            initiate(&a.ctx(Duration::from_secs(5)), ta, |_, _, c| {
                c.confirm();
                panic!("sem código com um lado de outra versão")
            })
        });
        let hold = s.spawn(|| {
            let mut tb = tb;
            let paired = noise::pair_respond(&window, &old.key, &binding(), &mut tb).unwrap();
            old_v1_confirm(tb, paired)
        });
        (ha.join().unwrap(), hold.join().unwrap())
    });
    assert_eq!(ra.unwrap_err(), Failure::PeerVersion);
    assert_eq!(rold, Err(Failure::Protocol), "o lado antigo não aceita");
    assert!(a.store.list().is_empty() && old.store.list().is_empty());
}

/// Lado antigo (v1) disca, lado novo atende: o mesmo, no outro sentido.
#[test]
fn a_v1_initiator_and_a_new_responder_both_fail_closed() {
    let (old, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let w = Window::open();
    let (rold, rb) = thread::scope(|s| {
        let hold = s.spawn(|| {
            let mut ta = ta;
            let paired = noise::pair_initiate(&old.key, &binding(), &mut ta).unwrap();
            old_v1_confirm(ta, paired)
        });
        let hb = s.spawn(|| {
            respond(&w, &b.ctx(Duration::from_secs(5)), tb, |_, _, c| {
                c.confirm();
                panic!("sem código com um lado de outra versão")
            })
        });
        (hold.join().unwrap(), hb.join().unwrap())
    });
    assert_eq!(rb.unwrap_err(), Failure::PeerVersion);
    assert_eq!(rold, Err(Failure::Protocol), "o lado antigo não aceita");
    assert!(old.store.list().is_empty() && b.store.list().is_empty());
}

/// Um `HELLO` de outra versão (uma futura) também acaba sem código e sem
/// gravar; o lado novo avisa com `CANCEL`.
#[test]
fn a_hello_of_another_version_fails_closed() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let window = PairingWindow::open();
    let (ra, seen) = thread::scope(|s| {
        let ha = s.spawn(|| {
            initiate(&a.ctx(Duration::from_secs(5)), ta, |_, _, _| {
                panic!("sem código")
            })
        });
        let hb = s.spawn(|| {
            let mut tb = tb;
            let paired = noise::pair_respond(&window, &b.key, &binding(), &mut tb).unwrap();
            let reader = tb.try_clone().unwrap();
            let (mut rx, mut tx) = paired.transport.split(reader, tb);
            tx.send(&[HELLO, PAIR_VERSION + 1, b'x']).unwrap();
            let first = rx.recv().unwrap();
            let second = rx.recv().unwrap();
            (first, second)
        });
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert_eq!(ra.unwrap_err(), Failure::PeerVersion);
    assert_eq!(seen.0[..2], [HELLO, PAIR_VERSION], "o HELLO deste lado");
    assert_eq!(seen.1, vec![CANCEL], "e o aviso de que acabou");
    assert!(a.store.list().is_empty());
}

#[test]
fn hello_carries_a_clean_label_or_nothing() {
    assert_eq!(parse_hello(&[HELLO, PAIR_VERSION]), Ok(None));
    let mut m = vec![HELLO, PAIR_VERSION];
    m.extend_from_slice("👩‍💻 api".as_bytes());
    assert_eq!(parse_hello(&m), Ok(Some("👩‍💻 api".into())));
    // Texto do par fora do formato: o pareamento acaba (nada é cortado).
    for bad in ["a\u{202e}b", " pad ", "\u{7}", &"x".repeat(41)] {
        let mut m = vec![HELLO, PAIR_VERSION];
        m.extend_from_slice(bad.as_bytes());
        assert_eq!(parse_hello(&m), Err(Failure::Protocol), "{bad:?}");
    }
    assert_eq!(
        parse_hello(&[HELLO, PAIR_VERSION, 0xff, 0xfe]),
        Err(Failure::Protocol)
    );
    // O primeiro byte da versão 1 é a confirmação.
    assert_eq!(parse_hello(&[CONFIRM]), Err(Failure::PeerVersion));
    assert_eq!(parse_hello(&[CANCEL]), Err(Failure::PeerVersion));
    assert_eq!(parse_hello(&[]), Err(Failure::PeerVersion));
    assert_eq!(parse_hello(&[HELLO]), Err(Failure::PeerVersion));
    // Este lado não manda nome fora do formato.
    assert_eq!(hello_message(Some("a\u{202e}b")), vec![HELLO, PAIR_VERSION]);
    assert_eq!(Failure::PeerVersion.code(), "peer_version");
}

/// Os dois nomes cruzam no pareamento: cada lado vê o do outro no SAS e o
/// grava junto da chave.
#[test]
fn labels_cross_in_the_pairing_and_are_saved() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let w = Window::open();
    let (ra, rb) = thread::scope(|s| {
        let ha = s.spawn(|| {
            let mut ctx = a.ctx(Duration::from_secs(5));
            ctx.label = Some("work-laptop");
            let mut seen = None;
            let r = initiate(&ctx, ta, |_, p, c| {
                seen = p.label.map(str::to_string);
                c.confirm();
            });
            (r, seen)
        });
        let hb = s.spawn(|| {
            let mut ctx = b.ctx(Duration::from_secs(5));
            ctx.label = Some("⚙️ studio");
            let mut seen = None;
            let r = respond(&w, &ctx, tb, |_, p, c| {
                seen = p.label.map(str::to_string);
                c.confirm();
            });
            (r, seen)
        });
        (ha.join().unwrap(), hb.join().unwrap())
    });
    assert_eq!(ra.1.as_deref(), Some("⚙️ studio"));
    assert_eq!(rb.1.as_deref(), Some("work-laptop"));
    assert_eq!(ra.0.unwrap().label.as_deref(), Some("⚙️ studio"));
    assert_eq!(rb.0.unwrap().label.as_deref(), Some("work-laptop"));
}

/// O probe do gate do T7b (S1): depois do XX, o par solta um byte do
/// `HELLO` por vez, cada um antes do prazo de leitura. O prazo do `HELLO` é
/// absoluto: a tentativa acaba logo depois dele, sem SAS e sem gravar.
#[test]
fn a_slow_hello_cannot_stretch_the_attempt() {
    let (a, b) = (side("nA", "nB"), side("nB", "nA"));
    let (ta, tb) = UnixStream::pair().unwrap();
    let window = PairingWindow::open();
    let mut ctx = a.ctx(Duration::from_secs(5));
    ctx.hello_timeout = Duration::from_millis(400);
    let started = Instant::now();
    let r = thread::scope(|s| {
        s.spawn(|| {
            let mut tb = tb;
            noise::pair_respond(&window, &b.key, &binding(), &mut tb).unwrap();
            // Um quadro de 200 bytes anunciado e o corpo, um byte a cada 100 ms.
            let _ = tb.write_all(&[0, 200]);
            for _ in 0..40 {
                if tb.write_all(&[0]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        initiate(&ctx, ta, |_, _, _| panic!("sem SAS"))
    });
    let took = started.elapsed();
    assert!(matches!(r, Err(Failure::Channel(_))), "{r:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert!(a.store.list().is_empty());
}
