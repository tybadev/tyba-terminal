//! O serviço do tailnet (T6b) com o auxiliar falso do ciclo do nó, o portão
//! real diante de um `tyba-ptyd` de verdade numa pasta temporária e, do
//! outro lado, o cliente do R2 por um nó falso que entrega cada `dial` ao
//! portão. Chaves geradas, WhoIs e `StableNodeID` inventados: nada toca o
//! Keychain, o nó real nem a rede.

use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize};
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
    /// O que `here()` dizia no momento de cada aviso `Here`.
    here_seen: Arc<Mutex<Vec<Vec<uuid::Uuid>>>>,
    _base: tempfile::TempDir,
    /// Conexões abertas com o daemon local pelo portão.
    daemon_hits: Arc<AtomicUsize>,
    /// Quantas vezes a chave foi pedida (o Keychain).
    key_loads: Arc<AtomicUsize>,
    /// Com um receptor posto, cada pedido de chave espera um `()` nele (o
    /// Keychain que demora).
    key_hold: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    /// Quantos nós subiram.
    node_starts: Arc<AtomicUsize>,
}

/// Um aparelho com a flag ligada e o nó falso `node`.
fn side(node: &'static str, listen: Option<&'static str>, daemon: Option<&Daemon>) -> Dev {
    side_with(daemon, Duration::from_secs(10), move || {
        script(node, listen)
    })
}

/// [`side`] com o prazo da janela e o roteiro do auxiliar falso (um novo a
/// cada subida do nó).
fn side_with<S>(
    daemon: Option<&Daemon>,
    window: Duration,
    make_script: impl Fn() -> S + Send + Sync + 'static,
) -> Dev
where
    S: FnMut(&Value) -> Reply + Send + 'static,
{
    let base = tmp();
    let b = base.path().to_path_buf();
    let hits: Arc<AtomicUsize> = Arc::default();
    let counted = hits.clone();
    let socket = daemon.map(|d| d.socket.clone());
    let agent_base = b.join("agent");
    std::fs::create_dir_all(&agent_base).unwrap();
    let hooks_dir = b.join("git-hooks");
    // A mesma chave a cada abertura do núcleo (o "Recomeçar lista" abre de
    // novo), como o Keychain.
    let mut secret = [0u8; 32];
    secret[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    secret[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let key_loads: Arc<AtomicUsize> = Arc::default();
    let key_hold: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>> = Arc::default();
    let node_starts: Arc<AtomicUsize> = Arc::default();
    let (loads, hold, starts) = (key_loads.clone(), key_hold.clone(), node_starts.clone());
    let deps = Deps {
        start_node: Box::new(move |opts: Options, on_change| {
            starts.fetch_add(1, Ordering::SeqCst);
            let (pid, _) = std::sync::mpsc::channel();
            let incoming = opts.incoming.clone();
            let base = opts.base.clone();
            Node::start_with(
                opts,
                on_change,
                fake_with(base, 0, make_script(), pid, incoming),
                FAST,
            )
        }),
        key: Box::new(move || {
            loads.fetch_add(1, Ordering::SeqCst);
            if let Some(rx) = hold.lock().unwrap().as_ref() {
                let _ = rx.recv_timeout(WAIT);
            }
            Ok(DeviceKey::from_secret(&secret))
        }),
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
            crate::test_exec::write_exec(&bin, 0o700, "#!/bin/sh\necho \"PTYD $*\"\n");
            Ok(super::super::gate::LocalAgent {
                wrapper_dir: super::super::gate::ensure_agent_dir(&agent_base)?,
                socket: agent_base.join("ptyd.sock"),
                bin,
            })
        }),
        registry: Arc::new(|| false),
        window,
    };
    let events: Events = Arc::default();
    let log = events.clone();
    let here_seen: Arc<Mutex<Vec<Vec<uuid::Uuid>>>> = Arc::default();
    let seen = here_seen.clone();
    let me: Arc<std::sync::OnceLock<std::sync::Weak<Service>>> = Arc::default();
    let me_in_sink = me.clone();
    let svc = Service::new(true, b, deps, move |e| {
        if matches!(e, Event::Here) {
            // Relê na hora, como a tela; numa thread com prazo, para um
            // aviso dado com a tabela travada falhar em vez de travar.
            if let Some(svc) = me_in_sink.get().and_then(|w| w.upgrade()) {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let ids: Vec<_> = svc.here().unwrap().iter().map(|h| h.session_id).collect();
                    let _ = tx.send(ids);
                });
                if let Ok(ids) = rx.recv_timeout(Duration::from_secs(2)) {
                    seen.lock().unwrap().push(ids);
                }
            }
        }
        log.lock().unwrap().push(e)
    });
    let _ = me.set(Arc::downgrade(&svc));
    Dev {
        svc,
        events,
        here_seen,
        _base: base,
        daemon_hits: hits,
        key_loads,
        key_hold,
        node_starts,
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
    // O `status` vê `Running` antes do `on_change` ligar o portão ao nó; o
    // evento de estado sai depois dele.
    wait("portão ligado", || {
        s.events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                Event::State(Status {
                    node: NodeState::Running { .. },
                    ..
                })
            )
        })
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
        registry: Arc::new(|| panic!("registro com a flag desligada")),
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
    // Parar vale com a flag desligada (um nó vivo sempre para; gate do
    // T7a): sem nó, só avisa o estado, sem abrir nada.
    assert_eq!(svc.stop(), Ok(()));
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .all(|e| matches!(e, Event::State(Status { enabled: false, .. }))));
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
/// aparelho abriu aqui morre no daemon. "Derrubar" (escolha 24) só fecha as
/// conexões: as sessões ficam abertas e seguem dele.
#[test]
fn revoke_kills_the_device_sessions_and_drop_only_disconnects() {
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

    // "Derrubar" (T7b, escolha 24): a conexão cai, a sessão fica aberta e
    // segue dele; o aparelho segue pareado.
    let link = links.connect_tailnet("tailnet:srv", dial.clone()).unwrap();
    let first = uuid::Uuid::new_v4();
    let _pair = link
        .client()
        .spawn_tailnet(first, size, Some("build · api".into()))
        .unwrap();
    assert!(daemon.alive(first));
    // Gate do T6b: o aviso `Here` vem quando a sessão já aparece em
    // `here()` (no `Opening`→`Open`), não só na reserva.
    wait("aviso com a sessão", || {
        s.here_seen
            .lock()
            .unwrap()
            .iter()
            .any(|ids| ids.contains(&first))
    });
    // O `spawn` liga a saída: o aparelho está na sessão agora (T4g).
    wait("aqui", || {
        s.svc
            .here()
            .unwrap()
            .iter()
            .any(|h| h.session_id == first && h.here)
    });
    let here = s.svc.here().unwrap();
    assert_eq!(here.len(), 1, "um por (sessão, aparelho): {here:?}");
    assert_eq!(here[0].device, client_id);
    assert_eq!(here[0].name.as_deref(), Some("tyba-cli001"));
    assert!(here[0].login.is_some(), "a conta vai a \"Quem está aqui\"");
    assert!(here[0].opened && here[0].since.is_some());
    // O nome da sessão, para a revogação dizer o que fecha (gate do T7a).
    assert_eq!(here[0].label.as_deref(), Some("build · api"));
    // O aviso do SO da primeira entrada (escolha 25).
    wait("aviso de entrada", || {
        s.events.lock().unwrap().iter().any(|e| {
            matches!(e, Event::Entered(x) if x.session_id == first
                && x.device == "tyba-cli001"
                && x.label.as_deref() == Some("build · api"))
        })
    });
    assert!(s.svc.devices().unwrap()[0].connected_here > 0);
    s.svc.drop_device(&client_id).unwrap();
    wait("derrubada", || {
        s.svc.devices().unwrap()[0].connected_here == 0
    });
    wait("saiu da sessão", || {
        s.svc.here().unwrap().iter().all(|h| !h.here)
    });
    assert!(daemon.alive(first), "derrubar não fecha a sessão");
    let here = s.svc.here().unwrap();
    assert!(
        here.len() == 1 && here[0].opened && here[0].session_id == first,
        "segue dele: {here:?}"
    );
    assert_eq!(s.svc.devices().unwrap().len(), 1, "segue pareado");
    drop(_pair);
    drop(link);

    // Revogar: as sessões que ele abriu (a de antes e a nova) morrem, o
    // aparelho sai e não entra mais.
    wait("link caiu", || {
        links.state("tailnet:srv") != Some(LinkState::Up)
    });
    let link = links.connect_tailnet("tailnet:srv", dial.clone()).unwrap();
    let second = uuid::Uuid::new_v4();
    let _pair = link.client().spawn_tailnet(second, size, None).unwrap();
    assert!(daemon.alive(second));
    assert_eq!(s.svc.revoke(&client_id), Ok(true));
    wait("revogada", || !daemon.alive(second) && !daemon.alive(first));
    wait("link caiu", || {
        links.state("tailnet:srv") == Some(LinkState::Down)
    });
    assert!(s.svc.devices().unwrap().is_empty());
    wait("ninguém aqui", || s.svc.here().unwrap().is_empty());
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

    // Cada dono deu um nome ao aparelho (escolha 4, T7b): o do outro lado
    // vem no pareamento. B tem emoji composto.
    a.svc.set_label(Some("studio-mac".into()));
    b.svc.set_label(Some("⚙️ work-laptop".into()));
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
            peer_label: ga,
            peer_login: la,
        },
        Phase::Sas {
            code: cb,
            peer_name: nb,
            peer_label: gb,
            peer_login: lb,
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
    assert_eq!(
        (ga.as_deref(), gb.as_deref()),
        (Some("⚙️ work-laptop"), Some("studio-mac"))
    );
    // A conta do par vai junto com o nome (escolha 4/T3c).
    assert_eq!((la.as_deref(), lb.as_deref()), (Some(OWNER), Some(OWNER)));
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
    // O nome do dono fica gravado ao lado do nome do nó (que disca).
    assert_eq!(db[0].label.as_deref(), Some("studio-mac"));
    assert_eq!(da[0].label.as_deref(), Some("⚙️ work-laptop"));
    assert_eq!(b.svc.device_name(&db[0].id).as_deref(), Some("studio-mac"));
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

// --- achados do gate do T6b -------------------------------------------------------

/// Roteiro que chega a `Running` e, depois de `polls` leituras, some (o
/// auxiliar cai: `Failed("exited")`). Só na primeira subida se `once`.
fn falls_after(
    polls: usize,
    starts: Arc<AtomicUsize>,
) -> impl Fn() -> Box<dyn FnMut(&Value) -> Reply + Send> + Send + Sync {
    move || {
        let first = starts.fetch_add(1, Ordering::SeqCst) == 0;
        let mut inner = script("nA", None);
        let mut n = 0;
        Box::new(move |req: &Value| {
            if first && req["op"] == "status" {
                n += 1;
                if n > polls {
                    return Reply::Hangup;
                }
            }
            inner(req)
        })
    }
}

fn failed(s: &Dev) {
    wait("Failed", || {
        matches!(s.svc.status().node, NodeState::Failed { .. })
    });
}

/// O nó cai depois de servir: o estado anunciado e o `status` dizem que não
/// serve mais (sem o `Listening` de antes da queda).
#[test]
fn a_failed_node_is_not_serving() {
    let s = side_with(
        None,
        Duration::from_secs(10),
        falls_after(5, Arc::default()),
    );
    running(&s);
    assert_eq!(s.svc.status().serving, Serving::Listening);
    failed(&s);
    assert_eq!(s.svc.status().serving, Serving::No);
    let ev = s.events.lock().unwrap();
    let st = ev
        .iter()
        .find_map(|e| match e {
            Event::State(st) if matches!(st.node, NodeState::Failed { .. }) => Some(st.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(st.serving, Serving::No);
}

/// `start` com o nó `Failed` para e sobe de novo.
#[test]
fn start_after_failed_restarts_the_node() {
    let starts: Arc<AtomicUsize> = Arc::default();
    let s = side_with(
        None,
        Duration::from_secs(10),
        falls_after(3, starts.clone()),
    );
    running(&s);
    failed(&s);
    running(&s);
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert_eq!(s.svc.status().serving, Serving::Listening);
}

/// A janela sem ninguém até o prazo acaba em `failed{window_expired}`.
#[test]
fn an_idle_window_expires_visibly() {
    let s = side_with(None, Duration::from_millis(300), || script("nA", None));
    running(&s);
    let id = s.svc.pair_open().unwrap();
    let end = wait_phase(&s.events, |p| matches!(p, Phase::Failed { .. }));
    assert_eq!(
        (end.attempt, end.phase),
        (
            id,
            Phase::Failed {
                code: "window_expired".into()
            }
        )
    );
    // E outra pode começar.
    let again = s.svc.pair_open().unwrap();
    s.svc.pair_cancel(again).unwrap();
}

fn pair_dialer(gate: Arc<Gate>) -> Arc<ToGate> {
    Arc::new(ToGate {
        gate,
        me: self_info("nB"),
        seen_as: whois("nB", "tyba-bbb"),
        answers: whois("nA", "tyba-aaa"),
        ends: Mutex::default(),
    })
}

/// Uma conexão de pareamento crua no portão de `gate`, só com o `P`: entra
/// na janela e fica calada (nem msg 1).
fn mute_pairing(gate: &Arc<Gate>, node: &str) -> UnixStream {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    std::io::Write::write_all(&mut ours, &[gate::PAIR_PREFACE]).unwrap();
    gate.incoming(whois(node, "tyba-ccc"), OwnedFd::from(theirs))
        .unwrap();
    ours
}

fn confirm_both(a: &Dev, wa: u64, b: &Dev, wb: u64) {
    wait_phase(&a.events, |p| matches!(p, Phase::Sas { .. }));
    wait_phase(&b.events, |p| matches!(p, Phase::Sas { .. }));
    a.svc.pair_confirm(wa).unwrap();
    b.svc.pair_confirm(wb).unwrap();
    wait_phase(&a.events, |p| matches!(p, Phase::Paired { .. }));
    wait_phase(&b.events, |p| matches!(p, Phase::Paired { .. }));
}

/// Uma segunda conexão na mesma janela, com a primeira já no SAS, é
/// recusada à vista (`refused{window_closed}`) e a tentativa segue.
#[test]
fn a_second_connection_in_the_window_is_refused_and_the_attempt_goes_on() {
    let a = side("nA", None, None);
    let b = side("nB", None, None);
    running(&a);
    running(&b);
    let (_, gate_a, _) = a.svc.parts();
    b.svc.set_dialer(pair_dialer(gate_a.clone()));
    let wa = a.svc.pair_open().unwrap();
    let wb = b.svc.pair_dial("tyba-aaa").unwrap();
    wait_phase(&a.events, |p| matches!(p, Phase::Sas { .. }));

    let _extra = mute_pairing(&gate_a, "nC");
    let refused = wait_phase(&a.events, |p| matches!(p, Phase::Refused { .. }));
    assert_eq!(
        (refused.attempt, refused.phase),
        (
            wa,
            Phase::Refused {
                code: "window_closed".into()
            }
        )
    );
    confirm_both(&a, wa, &b, wb);
    assert_eq!(a.svc.devices().unwrap().len(), 1);
    assert!(!pairing(&a.events)
        .iter()
        .any(|p| matches!(p.phase, Phase::Failed { .. })));
}

/// Gate do T6b (segurança): uma conexão que entrou na janela e caiu antes de
/// uma msg 1 inteira não derruba a que tomou a janela e já está no SAS.
#[test]
fn a_mute_connection_that_drops_does_not_end_the_attempt() {
    let a = side("nA", None, None);
    let b = side("nB", None, None);
    running(&a);
    running(&b);
    let (_, gate_a, _) = a.svc.parts();
    b.svc.set_dialer(pair_dialer(gate_a.clone()));
    let wa = a.svc.pair_open().unwrap();

    // A muda entra primeiro e fica no fluxo, esperando a msg 1.
    let mute = mute_pairing(&gate_a, "nC");
    wait("a muda no fluxo", || {
        lock(&a.svc.pairing)
            .as_ref()
            .is_some_and(|t| t.inflight == 1)
    });
    // A legítima toma a janela e chega ao SAS; aí a muda cai.
    let wb = b.svc.pair_dial("tyba-aaa").unwrap();
    wait_phase(&a.events, |p| matches!(p, Phase::Sas { .. }));
    drop(mute);
    let refused = wait_phase(&a.events, |p| matches!(p, Phase::Refused { .. }));
    assert_eq!(refused.attempt, wa);
    assert!(
        matches!(&refused.phase, Phase::Refused { code } if code.starts_with("handshake:")),
        "{refused:?}"
    );
    confirm_both(&a, wa, &b, wb);
    assert_eq!(a.svc.devices().unwrap().len(), 1);
    assert_eq!(b.svc.devices().unwrap().len(), 1);
}

/// Aparelho com `needs_repair` não é "não pareado": `dial_for` diz
/// `needs_repair` (a volta trata como fora do ar, sem fechar a aba).
#[test]
fn dial_for_a_device_that_needs_repair_says_so() {
    let s = side("nA", None, None);
    running(&s);
    let (pairings, _, _) = s.svc.parts();
    let other = DeviceKey::generate().unwrap().public();
    pairings
        .pair(
            &other,
            &check_peer(&self_info("nA"), &whois("nB", "tyba-bbb")).unwrap(),
        )
        .unwrap();
    let id = device_id(&other);
    assert!(s.svc.dial_for(&id).is_ok());
    pairings.logout().unwrap();
    assert_eq!(s.svc.dial_for(&id).map(|_| ()), Err("needs_repair".into()));
    let unknown = device_id(&DeviceKey::generate().unwrap().public());
    assert_eq!(
        s.svc.dial_for(&unknown).map(|_| ()),
        Err("not_paired".into())
    );
}

// --- T7: flag em runtime, logout, recomeçar lista ----------------------------------

/// Desligar a flag no `config.toml` com o nó de pé: o nó para, tudo recusa
/// com `disabled` e a tela sabe. Ligar de novo não sobe o nó sozinho.
#[test]
fn the_flag_off_at_runtime_stops_the_node_and_refuses_everything() {
    let a = side("nA", None, None);
    running(&a);
    a.svc.set_enabled(false);
    let st = a.svc.status();
    assert!(!st.enabled);
    assert_eq!(st.node, NodeState::Off);
    assert_eq!(a.svc.devices().unwrap_err(), "disabled");
    assert_eq!(a.svc.start().unwrap_err(), "disabled");
    assert_eq!(a.svc.pair_open().unwrap_err(), "disabled");
    assert!(a
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::State(Status { enabled: false, .. }))));
    a.svc.set_enabled(true);
    assert!(a.svc.status().enabled);
    assert_eq!(
        a.svc.status().node,
        NodeState::Off,
        "ligar a flag não sobe o nó"
    );
    running(&a);
}

/// "Sair do tailnet": o nó pede o `logout` e para (sem `Failed`), toda
/// ponte cai, todos os aparelhos ficam em "parear de novo", a lista se solta
/// do nó e a identidade do nó some da pasta.
#[test]
fn logout_leaves_the_tailnet_wipes_the_node_and_needs_new_pairing() {
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = asked.clone();
    // A lista no momento em que o coordenador recebe o logout: o portão já
    // tem de ter soltado o nó (gate do T7a, C).
    let watched: Arc<Mutex<Option<Pairings>>> = Arc::default();
    let bound_at_logout: Arc<Mutex<Option<Option<String>>>> = Arc::default();
    let (w, b) = (watched.clone(), bound_at_logout.clone());
    let a = side_with(None, Duration::from_secs(10), move || {
        let seen = seen.clone();
        let (w, b) = (w.clone(), b.clone());
        let mut base = script("nA", None);
        move |req: &Value| {
            if req["op"] == "logout" {
                seen.fetch_add(1, Ordering::SeqCst);
                let p = w.lock().unwrap().clone();
                *b.lock().unwrap() = p.map(|p| p.bound_node());
                return ok(json!({}));
            }
            base(req)
        }
    });
    running(&a);
    let (pairings, _, _) = a.svc.parts();
    *watched.lock().unwrap() = Some(pairings.clone());
    let peer = check_peer(&self_info("nA"), &whois("nPEER", "tyba-ppp")).unwrap();
    let peer_key = DeviceKey::generate().unwrap().public();
    pairings.pair(&peer_key, &peer).unwrap();
    let node_dir = a._base.path().join("tailnet/node");
    std::fs::write(node_dir.join("tailscaled.state"), b"synthetic").unwrap();
    assert_eq!(pairings.bound_node().as_deref(), Some("nA"));

    a.svc.logout().unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        *bound_at_logout.lock().unwrap(),
        Some(None),
        "o portão recusa antes de o coordenador saber"
    );
    let st = a.svc.status();
    assert_eq!(st.node, NodeState::Off);
    assert!(!st.relogin);
    let devices = a.svc.devices().unwrap();
    assert!(devices[0].needs_repair);
    assert_eq!(pairings.bound_node(), None);
    assert!(!node_dir.join("tailscaled.state").exists());
    let events = a.events.lock().unwrap();
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::State(Status {
                node: NodeState::Failed { .. },
                ..
            })
        )),
        "sair não é cair"
    );
    assert!(events.iter().any(|e| matches!(e, Event::Devices)));
}

/// Uma lista estragada recusa tudo (`pairings_corrupt`, nenhum aparelho
/// entra); "Recomeçar lista" a põe de lado e abre vazia. Com a lista boa,
/// recomeçar não mexe em nada.
#[test]
fn reset_pairings_only_replaces_a_refused_list() {
    let a = side("nA", None, None);
    let base = a._base.path().to_path_buf();
    drop(Pairings::open(true, &base).unwrap());
    let file = base.join("tailnet/pairing/devices.json");
    std::fs::write(&file, b"{not json").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(a.svc.devices().unwrap_err(), "pairings_corrupt");
    assert_eq!(a.svc.start().unwrap_err(), "pairings_corrupt");
    // O erro chega à tela como estado (T2c), com o nó parado.
    assert_eq!(
        a.svc.status().pairings_error.as_deref(),
        Some("pairings_corrupt")
    );
    assert!(a.events.lock().unwrap().iter().any(|e| matches!(
        e,
        Event::State(Status { pairings_error: Some(c), .. }) if c == "pairings_corrupt"
    )));

    a.svc.reset_pairings().unwrap();
    assert_eq!(a.svc.status().pairings_error, None);
    assert!(a.svc.devices().unwrap().is_empty());
    let aside = std::fs::read_dir(base.join("tailnet/pairing"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("devices.json.bad-")
        })
        .count();
    assert_eq!(aside, 1, "o estragado fica guardado ao lado");
    assert!(a
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::Devices)));

    // Lista boa: nada a recomeçar, nada posto de lado.
    a.svc.reset_pairings().unwrap();
    let aside_after = std::fs::read_dir(base.join("tailnet/pairing"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("devices.json.bad-")
        })
        .count();
    assert_eq!(aside_after, 1);
    running(&a);
}

/// O nome de um aparelho pareado sai para os lookups de Host; fora da
/// lista (ou id que não é do tailnet), `None`.
#[test]
fn device_name_answers_only_for_paired_devices() {
    let a = side("nA", None, None);
    running(&a);
    let (pairings, _, _) = a.svc.parts();
    let peer = check_peer(&self_info("nA"), &whois("nPEER", "tyba-ppp")).unwrap();
    let k = DeviceKey::generate().unwrap().public();
    pairings.pair(&k, &peer).unwrap();
    assert_eq!(
        a.svc.device_name(&device_id(&k)).as_deref(),
        Some("tyba-ppp")
    );
    let other = DeviceKey::generate().unwrap().public();
    assert_eq!(a.svc.device_name(&device_id(&other)), None);
    assert_eq!(a.svc.device_name("host-1"), None);
}

// --- gate do T7a ---------------------------------------------------------------

/// A: o `start` espera o Keychain; a flag desliga nesse meio. Quando a chave
/// chega, nada sobe e nada fica aberto.
#[test]
fn a_start_waiting_for_the_keychain_does_not_survive_the_flag_off() {
    let a = side("nA", None, None);
    let (tx, rx) = std::sync::mpsc::channel();
    *a.key_hold.lock().unwrap() = Some(rx);
    let svc = a.svc.clone();
    let starting = std::thread::spawn(move || svc.start());
    wait("o start no Keychain", || {
        a.key_loads.load(Ordering::SeqCst) == 1
    });
    a.svc.set_enabled(false);
    tx.send(()).unwrap();
    assert_eq!(starting.join().unwrap(), Err("disabled".into()));
    assert_eq!(a.node_starts.load(Ordering::SeqCst), 0, "nó nenhum");
    let st = a.svc.status();
    assert_eq!(
        (st.enabled, st.node, st.hostname),
        (false, NodeState::Off, None)
    );
}

/// A: mudanças da flag em sequência que rodam fora de ordem (a de "off"
/// antes da de "on", e várias ao mesmo tempo) acabam no valor atual da
/// config, nunca no capturado.
#[test]
fn flag_changes_out_of_order_end_on_the_current_value() {
    let a = side("nA", None, None);
    running(&a);
    let config = Arc::new(AtomicBool::new(true));
    // on → off: a thread do "off" roda primeiro, a do "on" depois.
    config.store(false, Ordering::SeqCst);
    let current = || config.load(Ordering::SeqCst);
    let switch = || true;
    a.svc.apply_flag(&current, &switch).unwrap();
    a.svc.apply_flag(&current, &switch).unwrap();
    assert!(!a.svc.status().enabled);
    assert_eq!(a.svc.status().node, NodeState::Off);

    // Várias ao mesmo tempo, com a config já de volta a "on".
    config.store(true, Ordering::SeqCst);
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let runs: Vec<_> = (0..4)
        .map(|_| {
            let (svc, config, barrier) = (a.svc.clone(), config.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                let current = || config.load(Ordering::SeqCst);
                svc.apply_flag(&current, &|| true)
            })
        })
        .collect();
    for r in runs {
        r.join().unwrap().unwrap();
    }
    assert!(a.svc.status().enabled);
    wait("Running", || {
        matches!(a.svc.status().node, NodeState::Running { .. })
    });
    assert_eq!(
        a.node_starts.load(Ordering::SeqCst),
        2,
        "um nó só por ligada"
    );
}

/// B: desligar e parar sem núcleo aberto só mudam o estado: nem Keychain,
/// nem pasta. E `stop` vale com a flag desligada.
#[test]
fn turning_off_never_opens_the_core() {
    let a = side("nA", None, None);
    a.svc.stop().unwrap();
    a.svc.set_enabled(false);
    a.svc.stop().unwrap();
    assert_eq!(a.key_loads.load(Ordering::SeqCst), 0);
    assert!(!a._base.path().join("tailnet").exists());
    assert!(!a.svc.status().enabled);
}

/// D: `pairings_file` (I/O, dono, permissão) pode ser passageiro: o
/// "Recomeçar lista" não põe a lista de lado.
#[test]
fn reset_pairings_leaves_an_io_error_alone() {
    let a = side("nA", None, None);
    let base = a._base.path().to_path_buf();
    drop(Pairings::open(true, &base).unwrap());
    let file = base.join("tailnet/pairing/devices.json");
    std::fs::write(&file, b"{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(a.svc.devices().unwrap_err(), "pairings_file");
    assert_eq!(a.svc.reset_pairings().unwrap_err(), "pairings_file");
    assert!(file.exists(), "nada posto de lado");
    assert_eq!(
        a.svc.status().pairings_error.as_deref(),
        Some("pairings_file")
    );
}

/// F: uma conexão de aparelho que entra e cai avisa a tela (a contagem
/// "conectado agora" não fica velha).
#[test]
fn a_device_connection_coming_and_going_refreshes_the_count() {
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
    let (links, _fw) = links();
    let devices_events = || {
        s.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, Event::Devices))
            .count()
    };
    let before = devices_events();
    let _link = links
        .connect_tailnet("tailnet:srv", Arc::new(dial))
        .unwrap();
    wait("conectado", || {
        s.svc.devices().unwrap()[0].connected_here == 1
    });
    wait("aviso da entrada", || devices_events() > before);
    let after_admit = devices_events();
    s.svc.drop_device(&client_id).unwrap();
    wait("caiu", || s.svc.devices().unwrap()[0].connected_here == 0);
    wait("aviso da queda", || devices_events() > after_admit);
}

/// G: com a janela aberta e parada, um nó de outra conta barrado no
/// portão acaba a tentativa com o motivo e fecha a janela.
#[test]
fn another_account_at_the_gate_ends_an_idle_window_with_the_reason() {
    let a = side("nA", None, None);
    running(&a);
    let (_, gate_a, _) = a.svc.parts();
    let id = a.svc.pair_open().unwrap();
    let mut other = whois("nX", "tyba-xxx");
    other.login = Some("someone-else@example.com".into());
    other.user_id = 7;
    let (_ours, theirs) = UnixStream::pair().unwrap();
    assert!(gate_a.incoming(other, OwnedFd::from(theirs)).is_err());
    let end = wait_phase(&a.events, |p| matches!(p, Phase::Failed { .. }));
    assert_eq!(
        (end.attempt, end.phase),
        (
            id,
            Phase::Failed {
                code: "refused:other_user".into()
            }
        )
    );
    // A janela fechou: outra pode abrir.
    let again = a.svc.pair_open().unwrap();
    a.svc.pair_cancel(again).unwrap();
}

/// H: quem confirma depois vê que o outro lado já confirmou; quem confirmou
/// primeiro não recebe esse aviso.
#[test]
fn the_side_that_has_not_confirmed_sees_the_peer_did() {
    let a = side("nA", None, None);
    let b = side("nB", None, None);
    running(&a);
    running(&b);
    let (_, gate_a, _) = a.svc.parts();
    b.svc.set_dialer(pair_dialer(gate_a));
    let wa = a.svc.pair_open().unwrap();
    let wb = b.svc.pair_dial("tyba-aaa").unwrap();
    wait_phase(&a.events, |p| matches!(p, Phase::Sas { .. }));
    wait_phase(&b.events, |p| matches!(p, Phase::Sas { .. }));
    a.svc.pair_confirm(wa).unwrap();
    let seen = wait_phase(&b.events, |p| matches!(p, Phase::PeerConfirmed));
    assert_eq!((seen.attempt, seen.side), (wb, Side::Initiate));
    b.svc.pair_confirm(wb).unwrap();
    wait_phase(&a.events, |p| matches!(p, Phase::Paired { .. }));
    wait_phase(&b.events, |p| matches!(p, Phase::Paired { .. }));
    assert!(!pairing(&a.events)
        .iter()
        .any(|p| matches!(p.phase, Phase::PeerConfirmed)));
}

/// Um nó cujo `dial` fica preso até o teste soltar (o auxiliar esperando
/// um aparelho que não responde).
struct SlowDial {
    me: SelfInfo,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    /// As outras pontas das conexões entregues, para ver o que chegou nelas.
    far: Mutex<Vec<UnixStream>>,
}

impl Dialer for SlowDial {
    fn me(&self) -> Option<SelfInfo> {
        Some(self.me.clone())
    }
    fn dial(&self, _host: &str, _port: u16) -> Result<(PeerInfo, OwnedFd), String> {
        let _ = self.release.lock().unwrap().recv();
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        self.far.lock().unwrap().push(theirs);
        Ok((whois("nA", "tyba-aaa"), OwnedFd::from(ours)))
    }
}

/// Gate do T7a: "Cancelar" de quem pede durante o `dial` acaba a tentativa
/// na hora (a tela não espera o prazo do `dial`), outra pode começar, e a
/// conexão que o `dial` entrega depois sai sem um byte.
#[test]
fn cancel_during_the_dial_ends_at_once_and_the_late_connection_is_dropped() {
    let b = side("nB", None, None);
    running(&b);
    let (release, rx) = std::sync::mpsc::channel();
    let slow = Arc::new(SlowDial {
        me: self_info("nB"),
        release: Mutex::new(rx),
        far: Mutex::default(),
    });
    b.svc.set_dialer(slow.clone());
    let id = b.svc.pair_dial("tyba-aaa").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let t = Instant::now();
    b.svc.pair_cancel(id).unwrap();
    let end = wait_phase(&b.events, |p| matches!(p, Phase::Failed { .. }));
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert_eq!(
        (end.attempt, end.phase),
        (
            id,
            Phase::Failed {
                code: "cancelled".into()
            }
        )
    );
    // O lugar ficou livre: outra tentativa começa (e é cancelada também).
    let again = b.svc.pair_dial("tyba-aaa").unwrap();
    assert_ne!(again, id);
    b.svc.pair_cancel(again).unwrap();
    // Os dois `dial` voltam agora: nenhum byte vai ao outro lado e nada
    // mais aparece sobre as duas tentativas.
    release.send(()).unwrap();
    release.send(()).unwrap();
    let deadline = Instant::now() + WAIT;
    while slow.far.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "os dois dial voltaram");
        std::thread::sleep(Duration::from_millis(10));
    }
    // As duas conexões atrasadas fecham sem um byte.
    for far in std::mem::take(&mut *slow.far.lock().unwrap()) {
        // No macOS dá EINVAL com o outro lado já fechado (a leitura volta EOF).
        let _ = far.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8];
        assert_eq!(std::io::Read::read(&mut &far, &mut buf).unwrap(), 0);
    }
    std::thread::sleep(Duration::from_millis(100));
    let ends = pairing(&b.events)
        .into_iter()
        .filter(|p| matches!(p.phase, Phase::Failed { .. } | Phase::Paired { .. }))
        .count();
    assert_eq!(ends, 2, "um fim por tentativa: {:?}", pairing(&b.events));
}

/// T8: a rajada de mudanças do portão (o laço `Attach`/`Detach`) vira um
/// aviso por janela, e a mudança de depois da janela arma outro.
#[test]
fn here_notices_from_the_gate_are_coalesced() {
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    let notify = coalesced(Duration::from_millis(150), move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    for _ in 0..200 {
        notify();
    }
    assert_eq!(n.load(Ordering::SeqCst), 0, "na janela");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(n.load(Ordering::SeqCst), 1, "um só");
    notify();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(n.load(Ordering::SeqCst), 2, "a de depois");
}

// --- CLI remota: o modo completo (fatia 7) -----------------------------------

/// Chaves sintéticas no formato do `host_id` (`tailnet:<64 hex>`).
fn relay_host(byte: &str) -> String {
    format!("tailnet:{}", byte.repeat(32))
}

fn relay_device(id: &str, access: Access, needs_repair: bool) -> DeviceView {
    DeviceView {
        id: id.into(),
        name: Some("tyba-000001".into()),
        label: None,
        stable_node_id: "nX".into(),
        login: "dono@example.com".into(),
        created_at: 1,
        last_used_at: None,
        needs_repair,
        connected_here: 0,
        access,
    }
}

/// O modo com a flag ligada e o tailnet neste estado.
fn mode_with(host: &str, serving: Serving, devices: &[DeviceView]) -> RelayMode {
    relay_mode(true, host, || Some((serving, devices.to_vec())))
}

/// Modo completo só com TUDO valendo: a flag, aparelho do tailnet, este
/// TYBA servindo, o aparelho na lista sem `needs_repair`, e com entrada.
#[test]
fn relay_mode_is_full_only_for_a_device_that_can_open_sessions_here() {
    let host = relay_host("a1");
    for access in [Access::Incoming, Access::Both] {
        let devices = [relay_device(&host, access, false)];
        assert_eq!(
            mode_with(&host, Serving::Listening, &devices),
            RelayMode::Full,
            "{access:?}"
        );
    }
}

/// A flag `[experimental] remote_cli_full` desligada (o padrão): restrito
/// mesmo com todas as outras condições valendo, e o tailnet nem é
/// consultado. Só `"true"` liga.
#[test]
fn relay_mode_is_scoped_with_the_flag_off_without_asking_the_tailnet() {
    let host = relay_host("a1");
    let devices = vec![relay_device(&host, Access::Both, false)];
    assert_eq!(
        relay_mode(true, &host, || Some((Serving::Listening, devices))),
        RelayMode::Full,
        "com a flag, este mesmo estado é o completo"
    );
    let asked = std::cell::Cell::new(false);
    let mode = relay_mode(false, &host, || {
        asked.set(true);
        Some((
            Serving::Listening,
            vec![relay_device(&host, Access::Both, false)],
        ))
    });
    assert_eq!(mode, RelayMode::Scoped);
    assert!(!asked.get(), "flag desligada: o tailnet nem é consultado");
    assert!(relay_full_flag(Some("true")));
    for off in [None, Some("false"), Some(""), Some("1"), Some("TRUE")] {
        assert!(!relay_full_flag(off), "{off:?}");
    }
}

/// Só `Outgoing` (este TYBA acessa o aparelho, mas ele não acessa este):
/// restrito.
#[test]
fn relay_mode_is_scoped_for_an_outgoing_only_pairing() {
    let host = relay_host("a1");
    let devices = [relay_device(&host, Access::Outgoing, false)];
    assert_eq!(
        mode_with(&host, Serving::Listening, &devices),
        RelayMode::Scoped
    );
}

/// Este TYBA não está servindo (portão desligado, `listen` que falhou):
/// o aparelho não abre sessão aqui agora, então restrito. Sem estado do
/// tailnet (desligado, erro de leitura), também.
#[test]
fn relay_mode_is_scoped_when_this_tyba_is_not_serving() {
    let host = relay_host("a1");
    let devices = [relay_device(&host, Access::Both, false)];
    let failed = Serving::Failed {
        reason: "listen".into(),
    };
    for serving in [Serving::No, failed] {
        assert_eq!(
            mode_with(&host, serving.clone(), &devices),
            RelayMode::Scoped,
            "{serving:?}"
        );
    }
    assert_eq!(relay_mode(true, &host, || None), RelayMode::Scoped);
}

/// O nó de um dos lados mudou (`needs_repair`): restrito até parear de novo.
#[test]
fn relay_mode_is_scoped_for_a_device_that_needs_repairing() {
    let host = relay_host("a1");
    for access in [Access::Incoming, Access::Both] {
        let devices = [relay_device(&host, access, true)];
        assert_eq!(
            mode_with(&host, Serving::Listening, &devices),
            RelayMode::Scoped
        );
    }
}

/// Aparelho desconhecido (revogado, nunca pareado, lista vazia) e a chave
/// de OUTRO aparelho pareado: restrito.
#[test]
fn relay_mode_is_scoped_for_an_unknown_device() {
    let host = relay_host("a1");
    let other = [relay_device(&relay_host("b2"), Access::Both, false)];
    assert_eq!(
        mode_with(&host, Serving::Listening, &other),
        RelayMode::Scoped
    );
    assert_eq!(mode_with(&host, Serving::Listening, &[]), RelayMode::Scoped);
}

/// Todo SSH é restrito, e um `host_id` que só parece do tailnet também,
/// mesmo que a lista tivesse uma linha com o mesmo texto. E sem consultar
/// o tailnet: um `tyba ls` numa sessão SSH não abre o núcleo dele.
#[test]
fn relay_mode_is_scoped_for_ssh_and_malformed_ids_without_asking_the_tailnet() {
    for host in [
        "h1",
        "ssh:servidor",
        "",
        "tailnet:",
        "tailnet:aaaa",
        // Maiúsculas e tamanho errado não são uma chave.
        &format!("tailnet:{}", "A1".repeat(32)),
        &format!("tailnet:{}", "a1".repeat(33)),
        &format!("x{}", relay_host("a1")),
    ] {
        let asked = std::cell::Cell::new(false);
        let mode = relay_mode(true, host, || {
            asked.set(true);
            Some((
                Serving::Listening,
                vec![relay_device(host, Access::Both, false)],
            ))
        });
        assert_eq!(mode, RelayMode::Scoped, "{host:?}");
        assert!(!asked.get(), "{host:?}");
    }
}

/// O `Service::relay_mode` de verdade (nó falso, pareamento real em disco):
/// o `host_id` do link de um aparelho é o `id` do `DeviceView` dele
/// ([`device_id`]), e o modo acompanha o estado a cada chamada — a flag, o
/// pareamento, a revogação e o nó parando de servir.
#[test]
fn the_service_gives_full_mode_only_to_a_paired_device_while_serving() {
    let s = side("nA", None, None);
    let peer_key = DeviceKey::generate().unwrap().public();
    let host = device_id(&peer_key);
    // Nó parado: nada serve.
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Scoped);
    running(&s);
    assert_eq!(s.svc.status().serving, Serving::Listening);
    // Servindo, mas o aparelho ainda não está pareado.
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Scoped);
    let (pairings, _, _) = s.svc.parts();
    let peer = check_peer(&self_info("nA"), &whois("nPEER", "tyba-ppp")).unwrap();
    pairings.pair(&peer_key, &peer).unwrap();
    let listed = s.svc.devices().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, host, "o id da tela é o host_id do link");
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Full);
    // A flag desligada vence tudo; SSH e outro aparelho seguem restritos.
    assert_eq!(s.svc.relay_mode(false, &host), RelayMode::Scoped);
    assert_eq!(s.svc.relay_mode(true, "h1"), RelayMode::Scoped);
    let stranger = device_id(&DeviceKey::generate().unwrap().public());
    assert_eq!(s.svc.relay_mode(true, &stranger), RelayMode::Scoped);
    // Revogado: restrito no pedido seguinte.
    assert_eq!(s.svc.revoke(&host), Ok(true));
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Scoped);
    // Pareado de novo, mas o nó parou: não serve mais.
    pairings.pair(&peer_key, &peer).unwrap();
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Full);
    s.svc.stop().unwrap();
    assert_eq!(s.svc.relay_mode(true, &host), RelayMode::Scoped);
}
