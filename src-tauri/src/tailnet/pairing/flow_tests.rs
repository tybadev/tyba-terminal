//! O fluxo entre dois lados em memória (socket local, Noise real do T3),
//! cada um com a própria pasta temporária. Tudo sintético.

use super::super::tests::{base, me, peer};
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
        }
    }
}

#[derive(Clone, Copy)]
enum Plan {
    Confirm,
    Cancel,
    Nothing,
}

fn act(c: &Control, p: Plan) {
    match p {
        Plan::Confirm => c.confirm(),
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
            let (ctl, inbox) = control();
            let mut sas = None;
            let ctx = a.ctx(Duration::from_millis(timeouts.0));
            let r = initiate(&ctx, ta, inbox, |x, _| {
                sas = Some(x);
                act(&ctl, plans.0);
            });
            (r, sas)
        });
        let hb = s.spawn(|| {
            let (ctl, inbox) = control();
            let mut sas = None;
            let ctx = b.ctx(Duration::from_millis(timeouts.1));
            let r = respond(window, &ctx, tb, inbox, |x, p| {
                assert_eq!(p.stable_node_id(), "nA");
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
    assert_eq!(a.store.list(), vec![da]);
    assert_eq!(b.store.list(), vec![db]);
    assert!(!w.is_open(), "a janela foi usada");

    // E o pareamento serve ao IK: cada lado autoriza o outro.
    let va = check_peer(&b.me, &b.peer).unwrap();
    assert!(b.store.authorize(&a.key.public(), &va));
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
        let (_ctl, inbox) = control();
        let r = respond(&w, &b.ctx(CONFIRM_TIMEOUT), conn, inbox, |_, _| {
            panic!("sem SAS")
        });
        assert_eq!(r.unwrap_err(), Failure::Refused(why), "{what}");
        assert!(w.is_open(), "{what}: a janela segue aberta");
        let mut buf = [0u8; 4];
        assert_eq!(other.read(&mut buf).unwrap(), 0, "{what}: nada respondido");
        assert!(b.store.list().is_empty());

        // O mesmo vale para quem disca.
        let mut a = side("nA", "nB");
        tweak(&mut a.peer);
        let (mut other, conn) = UnixStream::pair().unwrap();
        let (_ctl, inbox) = control();
        let r = initiate(&a.ctx(CONFIRM_TIMEOUT), conn, inbox, |_, _| {
            panic!("sem SAS")
        });
        assert_eq!(r.unwrap_err(), Failure::Refused(why), "{what}");
        assert_eq!(other.read(&mut buf).unwrap(), 0, "{what}: nada mandado");
    }
}
