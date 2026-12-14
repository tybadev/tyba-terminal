//! O serviço do tailnet (T6b) com o auxiliar falso do ciclo do nó, o portão
//! real diante de um `tyba-ptyd` de verdade numa pasta temporária e, do
//! outro lado, o cliente do R2 por um nó falso que entrega cada `dial` ao
//! portão. Chaves geradas, WhoIs e `StableNodeID` inventados: nada toca o
//! Keychain, o nó real nem a rede.

use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use serde_json::{json, Value};

use super::*;
use crate::daemon::client::DaemonClient;
use crate::daemon::endpoint::publish;
use crate::daemon::host::Host;
use crate::daemon::server::Server;
use crate::remote::hooks::HookSet;
use crate::remote::link::{LinkEnv, LinkState, Links};
use crate::tailnet::gate::End;
use crate::tailnet::pairing::check_peer;
use crate::tailnet::tests::{err, fake_with, ok, Reply, FAST};
use crate::tailnet::SelfInfo;

const OWNER: &str = "dono@example.com";
const WAIT: Duration = Duration::from_secs(15);

fn tmp() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("ts").tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

fn self_info(node: &str) -> SelfInfo {
    SelfInfo {
        login: Some(OWNER.into()),
        user_id: 42,
        stable_node_id: Some(node.into()),
        dns_name: None,
        ips: vec![],
        key_expiry: None,
    }
}

fn whois(node: &str, name: &str) -> PeerInfo {
    PeerInfo {
        login: Some(OWNER.into()),
        user_id: 42,
        stable_node_id: Some(node.into()),
        node_name: Some(name.into()),
        tags: vec![],
        tagged: false,
        shared: false,
        addr: None,
    }
}

/// O auxiliar falso em `Running` como `node`; `listen` responde `listen`.
fn script(node: &'static str, listen: Option<&'static str>) -> impl FnMut(&Value) -> Reply + Send {
    move |req| match req["op"].as_str().unwrap_or("") {
        "hello" => ok(json!({"proto": super::super::proto::PROTO_VERSION})),
        "up" => ok(json!({})),
        "listen" => match listen {
            None => ok(json!({})),
            Some(code) => err(code),
        },
        "dial" => err("dial_failed"),
        _ => ok(json!({"status": {"state": "Running", "self": {
            "login": OWNER, "user_id": 42, "stable_node_id": node,
            "dns_name": "", "ips": ["100.64.0.9"], "key_expiry": null
        }}})),
    }
}

struct Daemon {
    _dir: tempfile::TempDir,
    socket: std::path::PathBuf,
    server: Arc<Server>,
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tmp();
        let socket = dir.path().join("d.sock");
        let published = publish(&socket).unwrap();
        let server = Server::new(Arc::new(Host::new()));
        let serving = server.clone();
        std::thread::spawn(move || serving.serve(&published.listener));
        Daemon {
            _dir: dir,
            socket,
            server,
        }
    }

    fn alive(&self, id: uuid::Uuid) -> bool {
        let c = DaemonClient::connect(&self.socket).unwrap();
        let alive = c
            .list()
            .unwrap()
            .iter()
            .any(|p| p.id == id && p.exited.is_none());
        c.close_control();
        alive
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.stop(&self.socket);
    }
}

type Events = Arc<Mutex<Vec<Event>>>;

struct Dev {
    svc: Arc<Service>,
    events: Events,
    _base: tempfile::TempDir,
    /// Conexões abertas com o daemon local pelo portão.
    daemon_hits: Arc<AtomicUsize>,
}

/// Um aparelho com a flag ligada e o nó falso `node`.
fn side(node: &'static str, listen: Option<&'static str>, daemon: Option<&Daemon>) -> Dev {
    let base = tmp();
    let b = base.path().to_path_buf();
    let hits: Arc<AtomicUsize> = Arc::default();
    let counted = hits.clone();
    let socket = daemon.map(|d| d.socket.clone());
    let agent_base = b.join("agent");
    std::fs::create_dir_all(&agent_base).unwrap();
    let hooks_dir = b.join("git-hooks");
    let key = Mutex::new(Some(DeviceKey::generate().unwrap()));
    let deps = Deps {
        start_node: Box::new(move |opts: Options, on_change| {
            let (pid, _) = std::sync::mpsc::channel();
            let incoming = opts.incoming.clone();
            let base = opts.base.clone();
            Node::start_with(
                opts,
                on_change,
                fake_with(base, 0, script(node, listen), pid, incoming),
                FAST,
            )
        }),
        key: Box::new(move || key.lock().unwrap().take().ok_or("again".into())),
        daemon: Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            match &socket {
                Some(s) => UnixStream::connect(s),
                None => Err(std::io::ErrorKind::NotFound.into()),
            }
        }),
        account: {
            let home = b.join("home");
            std::fs::create_dir_all(&home).unwrap();
            Box::new(move || {
                Some(crate::remote::spawn::RemotePasswd {
                    user: "dev".into(),
                    home: home.to_str().unwrap().into(),
                    shell: "/bin/sh".into(),
                })
            })
        },
        hooks: Arc::new(move || {
            crate::agent::git_hooks::ensure_hooks(&hooks_dir).map_err(|e| e.to_string())?;
            Ok(hooks_dir.clone())
        }),
        agent: Arc::new(move || {
            let bin = agent_base.join("tyba-ptyd");
            std::fs::write(&bin, "#!/bin/sh\necho \"PTYD $*\"\n").map_err(|e| e.to_string())?;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
            Ok(super::super::gate::LocalAgent {
                wrapper_dir: super::super::gate::ensure_agent_dir(&agent_base)?,
                socket: agent_base.join("ptyd.sock"),
                bin,
            })
        }),
        window: Duration::from_secs(10),
    };
    let events: Events = Arc::default();
    let log = events.clone();
    let svc = Service::new(true, b, deps, move |e| log.lock().unwrap().push(e));
    Dev {
        svc,
        events,
        _base: base,
        daemon_hits: hits,
    }
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < deadline, "esperando: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn running(s: &Dev) {
    s.svc.start().unwrap();
    wait("Running", || {
        matches!(s.svc.status().node, NodeState::Running { .. })
    });
}

fn pairing(events: &Events) -> Vec<PairingEvent> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            Event::Pairing(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

fn wait_phase(events: &Events, f: impl Fn(&Phase) -> bool) -> PairingEvent {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(p) = pairing(events).into_iter().find(|p| f(&p.phase)) {
            return p;
        }
        assert!(Instant::now() < deadline, "{:?}", pairing(events));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Um nó falso que entrega cada `dial` ao portão de outro aparelho, como o
/// auxiliar faz com o que chega. `preface` é o primeiro byte que o
/// "aparelho" manda (o pareamento manda o seu; o cliente de sessão, nada).
struct ToGate {
    gate: Arc<Gate>,
    me: SelfInfo,
    /// Como este aparelho aparece no WhoIs do outro.
    seen_as: PeerInfo,
    /// Como o outro aparece no WhoIs daqui.
    answers: PeerInfo,
    ends: Mutex<Vec<std::thread::JoinHandle<End>>>,
}

impl Dialer for ToGate {
    fn me(&self) -> Option<SelfInfo> {
        Some(self.me.clone())
    }
    fn dial(&self, _host: &str, port: u16) -> Result<(PeerInfo, OwnedFd), String> {
        assert_eq!(port, GATE_PORT);
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        if let Ok(h) = self
            .gate
            .incoming(self.seen_as.clone(), OwnedFd::from(theirs))
        {
            self.ends.lock().unwrap().push(h);
        }
        Ok((self.answers.clone(), OwnedFd::from(ours)))
    }
}

// --- flag ----------------------------------------------------------------------

#[test]
fn flag_off_touches_nothing_and_every_command_refuses() {
    let base = tmp();
    let deps = Deps {
        start_node: Box::new(|_, _| panic!("nó com a flag desligada")),
        key: Box::new(|| panic!("chave com a flag desligada")),
        daemon: Arc::new(|| panic!("daemon com a flag desligada")),
        account: Box::new(|| panic!("conta com a flag desligada")),
        hooks: Arc::new(|| panic!("hooks com a flag desligada")),
        agent: Arc::new(|| panic!("agente com a flag desligada")),
        window: Duration::from_secs(1),
    };
    let events: Events = Arc::default();
    let log = events.clone();
    let svc = Service::new(false, base.path().into(), deps, move |e| {
        log.lock().unwrap().push(e)
    });
    let st = svc.status();
    assert!(!st.enabled);
    assert_eq!(
        (st.node, st.serving, st.hostname),
        (NodeState::Off, Serving::No, None)
    );
    let id = device_id(&DeviceKey::generate().unwrap().public());
    let disabled = Err::<(), String>("disabled".into());
    assert_eq!(svc.start(), disabled);
    assert_eq!(svc.stop(), disabled);
    assert_eq!(svc.devices().map(|_| ()), disabled);
    assert_eq!(svc.revoke(&id).map(|_| ()), disabled);
    assert_eq!(svc.drop_device(&id), disabled);
    assert_eq!(svc.here().map(|_| ()), disabled);
    assert_eq!(svc.pair_open().map(|_| ()), disabled);
    assert_eq!(svc.pair_dial("tyba-x").map(|_| ()), disabled);
    assert_eq!(svc.pair_confirm(1), disabled);
    assert_eq!(svc.pair_cancel(1), disabled);
    assert_eq!(svc.dial_for(&id).map(|_| ()), disabled);
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(base.path()).unwrap().count(),
        0,
        "nada em disco"
    );
}

// --- nó ------------------------------------------------------------------------

/// Falha no `listen` não derruba o nó: ele segue `Running`, só discando, e o
/// estado diz que não serve. Com o `listen` certo, serve.
#[test]
fn listen_failure_keeps_the_node_running_and_dialing() {
    let s = side("nA", Some("listen_failed"), None);
    running(&s);
    let st = s.svc.status();
    assert_eq!(
        st.serving,
        Serving::Failed {
            reason: "listen:listen_failed".into()
        }
    );
    // A tela fica sabendo: um evento de estado leva `Running` com o motivo
    // (o `on_change` chega depois de o `status` já ver `Running`).
    wait("anunciado", || {
        s.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                Event::State(Status {
                    node: NodeState::Running { .. },
                    serving: Serving::Failed { .. },
                    ..
                })
            )
        })
    });
    assert_eq!(st.hostname.as_deref().map(|h| h.len()), Some(11));
    // Não serve: nem janela de pareamento.
    assert_eq!(s.svc.pair_open().unwrap_err(), "not_serving");
    // Mas disca: o `dial` chega ao auxiliar (que responde `dial_failed`).
    let id = s.svc.pair_dial("tyba-b").unwrap();
    let end = wait_phase(&s.events, |p| matches!(p, Phase::Failed { .. }));
    assert_eq!(end.attempt, id);
    assert_eq!(
        end.phase,
        Phase::Failed {
            code: "dial:dial_failed".into()
        }
    );

    let ok = side("nB", None, None);
    running(&ok);
    assert_eq!(ok.svc.status().serving, Serving::Listening);
    ok.svc.stop().unwrap();
    assert_eq!(ok.svc.status().node, NodeState::Off);
    assert_eq!(ok.svc.status().serving, Serving::No);
}

// --- aparelhos -------------------------------------------------------------------

fn links() -> (Links, tempfile::TempDir) {
    let forward = tmp();
    let env = LinkEnv {
        make: Arc::new(|| std::process::Command::new("false")),
        forward_dir: forward.path().to_path_buf(),
        version: "0.0.0-teste".into(),
        deadline: Duration::from_secs(5),
        expected: Arc::new(|_| None),
        hooks: HookSet::current(),
        agent: HookSet::agent(),
        session: Arc::new(|_| Ok(())),
        spawn_timeout: Duration::from_secs(20),
    };
    (Links::new(env, |_| {}), forward)
}

/// Um cliente (outro aparelho) com a chave `key`, que tem o servidor pareado
/// do lado dele, discando pelo portão do serviço.
fn client_of(server: &Dev, key: Arc<DeviceKey>, base: &Path) -> (TailnetDial, Arc<ToGate>) {
    let (_, gate, server_key) = server.svc.parts();
    let pairings = Pairings::open(true, base).unwrap();
    pairings
        .pair(
            &server_key,
            &check_peer(&self_info("nCLIENT"), &whois("nSERVER", "tyba-srv001")).unwrap(),
        )
        .unwrap();
    let node = Arc::new(ToGate {
        gate,
        me: self_info("nCLIENT"),
        seen_as: whois("nCLIENT", "tyba-cli001"),
        answers: whois("nSERVER", "tyba-srv001"),
        ends: Mutex::default(),
    });
    let dial = TailnetDial {
        node: node.clone(),
        key,
        pairings,
        device: server_key,
        host: "tyba-srv001".into(),
        port: GATE_PORT,
        limits: Limits::default(),
    };
    (dial, node)
}

/// Revogar pelo serviço vai pelo portão: a ponte cai e a sessão que o
/// aparelho abriu aqui morre no daemon. "Derrubar" faz o mesmo sem revogar.
#[test]
fn revoke_and_drop_go_through_the_gate_and_kill_the_device_sessions() {
    let daemon = Daemon::start();
    let s = side("nSERVER", None, Some(&daemon));
    running(&s);
    let client_key = Arc::new(DeviceKey::generate().unwrap());
    let (pairings, _, _) = s.svc.parts();
    pairings
        .pair(
            &client_key.public(),
            &check_peer(&self_info("nSERVER"), &whois("nCLIENT", "tyba-cli001")).unwrap(),
        )
        .unwrap();
    let client_id = device_id(&client_key.public());
    let cbase = tmp();
    let (dial, _node) = client_of(&s, client_key, cbase.path());
    let dial: Arc<TailnetDial> = Arc::new(dial);
    let (links, _fw) = links();
    let size = portable_pty::PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    };

    // "Derrubar": a sessão morre, o aparelho segue pareado.
    let link = links.connect_tailnet("tailnet:srv", dial.clone()).unwrap();
    let first = uuid::Uuid::new_v4();
    let _pair = link.client().spawn_tailnet(first, size, None).unwrap();
    assert!(daemon.alive(first));
    wait("aqui", || {
        s.svc.here().unwrap().iter().any(|h| h.session_id == first)
    });
    let here = s.svc.here().unwrap();
    assert_eq!(here[0].device, client_id);
    assert_eq!(here[0].name.as_deref(), Some("tyba-cli001"));
    assert!(s.svc.devices().unwrap()[0].connected_here > 0);
    s.svc.drop_device(&client_id).unwrap();
    wait("derrubada", || !daemon.alive(first));
    assert!(s.svc.here().unwrap().is_empty());
    assert_eq!(s.svc.devices().unwrap().len(), 1, "segue pareado");
    drop(_pair);
    drop(link);

    // Revogar: a sessão nova morre, o aparelho sai e não entra mais.
    wait("link caiu", || {
        links.state("tailnet:srv") != Some(LinkState::Up)
    });
    let link = links.connect_tailnet("tailnet:srv", dial.clone()).unwrap();
    let second = uuid::Uuid::new_v4();
    let _pair = link.client().spawn_tailnet(second, size, None).unwrap();
    assert!(daemon.alive(second));
    assert_eq!(s.svc.revoke(&client_id), Ok(true));
    wait("revogada", || !daemon.alive(second));
    wait("link caiu", || {
        links.state("tailnet:srv") == Some(LinkState::Down)
    });
    assert!(s.svc.devices().unwrap().is_empty());
    assert!(s.svc.here().unwrap().is_empty());
    let ev = s.events.lock().unwrap();
    assert!(ev.iter().any(|e| matches!(e, Event::Devices)));
    assert!(ev.iter().any(|e| matches!(e, Event::Here)));
}

/// Um aparelho que não está pareado deste lado nunca chega ao daemon: nem
/// pelo IK (o Noise recusa), nem pelo pareamento sem janela aberta (o fd
/// fecha sem um byte de resposta).
#[test]
fn an_unpaired_device_never_reaches_the_daemon() {
    let daemon = Daemon::start();
    let s = side("nSERVER", None, Some(&daemon));
    running(&s);
    let cbase = tmp();
    let (dial, node) = client_of(&s, Arc::new(DeviceKey::generate().unwrap()), cbase.path());
    assert!(crate::daemon::client::Dial::dial(&dial).is_err());
    for h in node.ends.lock().unwrap().drain(..) {
        assert!(matches!(h.join().unwrap(), End::Handshake(_)));
    }

    let (_, gate, _) = s.svc.parts();
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    std::io::Write::write_all(&mut ours, &[gate::PAIR_PREFACE, 0, 64]).unwrap();
    let h = gate
        .incoming(whois("nCLIENT", "tyba-cli001"), OwnedFd::from(theirs))
        .unwrap();
    assert_eq!(h.join().unwrap(), End::NoWindow);
    let mut buf = [0u8; 8];
    assert_eq!(std::io::Read::read(&mut ours, &mut buf).unwrap_or(0), 0);
    assert_eq!(s.daemon_hits.load(Ordering::SeqCst), 0);
    assert!(s.svc.devices().unwrap().is_empty());
}

// --- pareamento ------------------------------------------------------------------

/// Dois aparelhos pareiam pelo serviço: a janela num, o `dial` no outro, o
/// mesmo SAS nos dois, confirmação dos dois lados, e cada um grava o outro.
#[test]
fn two_devices_pair_through_the_service() {
    let a = side("nA", None, None);
    let b = side("nB", None, None);
    running(&a);
    running(&b);
    let (_, gate_a, key_a) = a.svc.parts();
    let (_, _, key_b) = b.svc.parts();
    b.svc.set_dialer(Arc::new(ToGate {
        gate: gate_a,
        me: self_info("nB"),
        seen_as: whois("nB", "tyba-bbb"),
        answers: whois("nA", "tyba-aaa"),
        ends: Mutex::default(),
    }));

    // Confirmar antes de haver SAS não existe.
    let wa = a.svc.pair_open().unwrap();
    assert_eq!(a.svc.pair_confirm(wa), Err("no_sas".into()));
    assert_eq!(a.svc.pair_open(), Err("pairing_busy".into()));
    let wb = b.svc.pair_dial("tyba-aaa").unwrap();
    let sa = wait_phase(&a.events, |p| matches!(p, Phase::Sas { .. }));
    let sb = wait_phase(&b.events, |p| matches!(p, Phase::Sas { .. }));
    let (
        Phase::Sas {
            code: ca,
            peer_name: na,
        },
        Phase::Sas {
            code: cb,
            peer_name: nb,
        },
    ) = (sa.phase, sb.phase)
    else {
        unreachable!()
    };
    assert_eq!(ca, cb);
    assert_eq!(
        (na.as_deref(), nb.as_deref()),
        (Some("tyba-bbb"), Some("tyba-aaa"))
    );
    assert_eq!((sa.side, sb.side), (Side::Respond, Side::Initiate));
    a.svc.pair_confirm(wa).unwrap();
    b.svc.pair_confirm(wb).unwrap();
    let pa = wait_phase(&a.events, |p| matches!(p, Phase::Paired { .. }));
    let pb = wait_phase(&b.events, |p| matches!(p, Phase::Paired { .. }));
    assert_eq!((pa.attempt, pb.attempt), (wa, wb));
    let da = a.svc.devices().unwrap();
    let db = b.svc.devices().unwrap();
    assert_eq!(da[0].id, device_id(&key_b));
    assert_eq!(db[0].id, device_id(&key_a));
    assert_eq!(db[0].name.as_deref(), Some("tyba-aaa"));
    // O cliente de B já sabe discar A pelo nome que o WhoIs deu.
    let (dial, name) = b.svc.dial_for(&db[0].id).unwrap();
    assert_eq!(
        (dial.host.as_str(), name.as_deref()),
        ("tyba-aaa", Some("tyba-aaa"))
    );
    // A tentativa acabou: outra pode começar.
    let again = a.svc.pair_open().unwrap();
    a.svc.pair_cancel(again).unwrap();
}

/// Cancelar a janela sem ninguém, deixar o prazo passar e discar sem janela
/// do outro lado: cada uma acaba com a falha na tela, nada gravado.
#[test]
fn pairing_failures_always_reach_the_screen() {
    let a = side("nA", None, None);
    let b = side("nB", None, None);
    running(&a);
    running(&b);
    let (_, gate_a, _) = a.svc.parts();
    b.svc.set_dialer(Arc::new(ToGate {
        gate: gate_a,
        me: self_info("nB"),
        seen_as: whois("nB", "tyba-bbb"),
        answers: whois("nA", "tyba-aaa"),
        ends: Mutex::default(),
    }));

    let w = a.svc.pair_open().unwrap();
    a.svc.pair_cancel(w).unwrap();
    let end = wait_phase(&a.events, |p| matches!(p, Phase::Failed { .. }));
    assert_eq!(
        (end.attempt, end.phase),
        (
            w,
            Phase::Failed {
                code: "cancelled".into()
            }
        )
    );

    // Sem janela do outro lado: o portão fecha sem responder.
    let d = b.svc.pair_dial("tyba-aaa").unwrap();
    let end = wait_phase(&b.events, |p| matches!(p, Phase::Failed { .. }));
    assert_eq!(end.attempt, d);
    assert!(a.svc.devices().unwrap().is_empty() && b.svc.devices().unwrap().is_empty());
}

#[test]
fn device_id_round_trips_and_the_hostname_is_stable() {
    let k = DeviceKey::generate().unwrap().public();
    let id = device_id(&k);
    assert!(crate::remote::link::is_tailnet_id(&id));
    assert_eq!(parse_device_id(&id), Some(k));
    assert_eq!(parse_device_id("tailnet:xyz"), None);
    assert_eq!(parse_device_id(&id.to_uppercase()), None);
    assert_eq!(parse_device_id(&k.to_hex()), None, "sem o prefixo");
    let h = hostname_for(&k);
    assert_eq!(h, hostname_for(&k));
    assert!(h.starts_with("tyba-") && h.len() == 11);
    assert_ne!(h, hostname_for(&DeviceKey::generate().unwrap().public()));
}
