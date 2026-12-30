//! O cliente do tailnet de ponta a ponta, dois "aparelhos" no mesmo
//! processo: de um lado o portão real do T5 diante do `tyba-ptyd` de verdade
//! numa pasta temporária; do outro o `RemoteLink` do R2 pelo
//! [`TailnetDial`]. O nó é um falso que entrega a cada `dial` um
//! `socketpair`, com uma ponta para o portão (`Gate::incoming`, como o
//! auxiliar faz) e a outra para o cliente. Chaves geradas, WhoIs e
//! `StableNodeID` inventados: nada toca o Keychain, o nó real nem a rede.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;

use portable_pty::{MasterPty, PtySize};
use uuid::Uuid;

use crate::daemon::client::{DaemonClient, Failure, RemoteSpawn};
use crate::daemon::endpoint::publish;
use crate::daemon::host::Host;
use crate::daemon::server::Server;
use crate::remote::hooks::HookSet;
use crate::remote::link::{LinkEnv, LinkEvent, LinkState, Links};
use crate::remote::spawn::RemotePasswd;
use crate::tailnet::gate::{self, ensure_agent_dir, Config, Gate, LocalAgent};
use crate::tailnet::state::NodeState;
use crate::tailnet::GATE_PORT;

const OWNER: &str = "dono@example.com";
const SERVER_NODE: &str = "nSERVER";
const CLIENT_NODE: &str = "nCLIENT";
const SERVER_HOST: &str = "tyba-srv001";
const HOST_ID: &str = "tailnet:nSERVER";
const WAIT: Duration = Duration::from_secs(15);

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

fn whois(node: &str) -> PeerInfo {
    PeerInfo {
        login: Some(OWNER.into()),
        user_id: 42,
        stable_node_id: Some(node.into()),
        node_name: Some("tyba-peer01".into()),
        tags: vec![],
        tagged: false,
        shared: false,
        addr: None,
    }
}

/// Pasta curta (o caminho do socket tem teto) e só do dono.
fn tmp() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("tc").tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

// --- o nó falso --------------------------------------------------------------

/// Entrega cada `dial` ao portão de agora. Guarda a ponta do cliente de
/// cada conexão para o teste derrubar a ponte ("o tailnet caiu").
struct FakeNode {
    gate: Mutex<Option<Arc<Gate>>>,
    /// O WhoIs que o `dial` devolve (o do servidor, salvo para desviar).
    answers_as: Mutex<String>,
    conns: Mutex<Vec<UnixStream>>,
    dials: AtomicUsize,
    /// Em vez de entregar a ponta ao portão, guarda-a: o teste confere que
    /// nada chegou ao "portão".
    captured: Mutex<Option<Vec<UnixStream>>>,
}

impl FakeNode {
    fn new(gate: Arc<Gate>) -> Arc<FakeNode> {
        Arc::new(FakeNode {
            gate: Mutex::new(Some(gate)),
            answers_as: Mutex::new(SERVER_NODE.into()),
            conns: Mutex::new(Vec::new()),
            dials: AtomicUsize::new(0),
            captured: Mutex::new(None),
        })
    }

    /// A ponte cai: cada conexão aberta até aqui é derrubada.
    fn cut(&self) {
        for c in self.conns.lock().unwrap().drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    fn swap(&self, gate: Arc<Gate>) {
        *self.gate.lock().unwrap() = Some(gate);
    }
}

impl Dialer for FakeNode {
    fn me(&self) -> Option<SelfInfo> {
        Some(self_info(CLIENT_NODE))
    }

    fn dial(&self, host: &str, port: u16) -> Result<(PeerInfo, OwnedFd), String> {
        assert_eq!((host, port), (SERVER_HOST, GATE_PORT));
        self.dials.fetch_add(1, Ordering::SeqCst);
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        if let Some(held) = self.captured.lock().unwrap().as_mut() {
            held.push(theirs);
        } else {
            let gate = self.gate.lock().unwrap().clone().ok_or("dial_failed")?;
            // O portão recusa fechando o fd: o cliente vê EOF no handshake.
            let _ = gate.incoming(whois(CLIENT_NODE), OwnedFd::from(theirs));
        }
        self.conns.lock().unwrap().push(ours.try_clone().unwrap());
        let node = self.answers_as.lock().unwrap().clone();
        Ok((whois(&node), OwnedFd::from(ours)))
    }
}

// --- os dois aparelhos -------------------------------------------------------

struct Daemon {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    server: Arc<Server>,
}

impl Daemon {
    fn start() -> Daemon {
        Self::start_with(false)
    }

    /// `registry`: o daemon guarda o registro de sessões (S6), sem a redação
    /// do app (o piso de padrões só).
    fn start_with(registry: bool) -> Daemon {
        let dir = tmp();
        let socket = dir.path().join("d.sock");
        let published = publish(&socket).unwrap();
        let setup = registry.then(|| tyba_ptyd::registry_host::RegistrySetup {
            dir: dir.path().join("registry"),
            redact: Arc::new(|s: &str| s.to_string()),
        });
        let server = Server::with_registry(Arc::new(Host::new()), setup);
        let serving = server.clone();
        std::thread::spawn(move || serving.serve(&published.listener));
        Daemon {
            _dir: dir,
            socket,
            server,
        }
    }

    fn dial(&self) -> gate::DaemonDial {
        let socket = self.socket.clone();
        Arc::new(move || UnixStream::connect(&socket))
    }

    /// Uma sessão viva no daemon, perguntada direto a ele (o lado que serve).
    fn alive(&self, id: Uuid) -> bool {
        let local = DaemonClient::connect(&self.socket).unwrap();
        let alive = local
            .list()
            .unwrap()
            .iter()
            .any(|p| p.id == id && p.exited.is_none());
        local.close_control();
        alive
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.stop(&self.socket);
    }
}

/// O agente da sessão do lado que serve: a pasta de shims de verdade, um
/// `tyba-ptyd` falso e um socket qualquer (o guarda-corpo por texto é do T5).
fn fake_agent(base: &Path) -> LocalAgent {
    let bin = base.join("tyba-ptyd");
    crate::test_exec::write_exec(&bin, 0o700, "#!/bin/sh\necho \"PTYD $*\"\n");
    LocalAgent {
        bin,
        wrapper_dir: ensure_agent_dir(base).unwrap(),
        socket: base.join("ptyd.sock"),
    }
}

struct Rig {
    daemon: Daemon,
    server_base: tempfile::TempDir,
    _client_base: tempfile::TempDir,
    home: tempfile::TempDir,
    server_key: Arc<DeviceKey>,
    server_pairings: Pairings,
    client_key: Arc<DeviceKey>,
    client_pairings: Pairings,
    gate: Arc<Gate>,
    node: Arc<FakeNode>,
    links: Links,
    events: Arc<Mutex<Vec<LinkEvent>>>,
    _forward: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        Self::with(Daemon::start())
    }

    fn with(daemon: Daemon) -> Rig {
        let (server_base, client_base, home) = (tmp(), tmp(), tmp());
        let server_key = Arc::new(DeviceKey::generate().unwrap());
        let client_key = Arc::new(DeviceKey::generate().unwrap());
        // Pareados dos dois lados (o T4 fixou a chave e o nó de cada um).
        let server_pairings = Pairings::open(true, server_base.path()).unwrap();
        let client_pairings = Pairings::open(true, client_base.path()).unwrap();
        let as_seen = |me: &str, peer: &str| check_peer(&self_info(me), &whois(peer)).unwrap();
        server_pairings
            .pair(&client_key.public(), &as_seen(SERVER_NODE, CLIENT_NODE))
            .unwrap();
        client_pairings
            .pair(&server_key.public(), &as_seen(CLIENT_NODE, SERVER_NODE))
            .unwrap();
        let salt = gate::salt::pid_salt(true, server_base.path()).unwrap();
        let gate = Self::gate(
            daemon.dial(),
            server_base.path(),
            home.path(),
            &server_key,
            &server_pairings,
            salt,
        );
        let node = FakeNode::new(gate.clone());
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
        let events: Arc<Mutex<Vec<LinkEvent>>> = Arc::default();
        let log = events.clone();
        let links = Links::new(env, move |e| log.lock().unwrap().push(e));
        Rig {
            daemon,
            server_base,
            _client_base: client_base,
            home,
            server_key,
            server_pairings,
            client_key,
            client_pairings,
            gate,
            node,
            links,
            events,
            _forward: forward,
        }
    }

    /// Um portão (o app que serve), ligado ao nó `Running`.
    fn gate(
        daemon: gate::DaemonDial,
        base: &Path,
        home: &Path,
        key: &Arc<DeviceKey>,
        pairings: &Pairings,
        pid_salt: [u8; 16],
    ) -> Arc<Gate> {
        let agent = fake_agent(base);
        Self::gate_with(daemon, base, home, key, pairings, pid_salt, agent)
    }

    /// [`Rig::gate`] com o agente da sessão dado (o `tyba-ptyd` de verdade
    /// na CLI remota).
    fn gate_with(
        daemon: gate::DaemonDial,
        base: &Path,
        home: &Path,
        key: &Arc<DeviceKey>,
        pairings: &Pairings,
        pid_salt: [u8; 16],
        agent: LocalAgent,
    ) -> Arc<Gate> {
        let hooks_dir = base.join("git-hooks");
        let gate = Gate::new(
            true,
            Config {
                key: key.clone(),
                pairings: pairings.clone(),
                daemon,
                account: RemotePasswd {
                    user: "dev".into(),
                    home: home.to_str().unwrap().into(),
                    shell: "/bin/sh".into(),
                },
                hooks: Arc::new(move || {
                    crate::agent::git_hooks::ensure_hooks(&hooks_dir).map_err(|e| e.to_string())?;
                    Ok(hooks_dir.clone())
                }),
                agent: Arc::new(move || Ok(agent.clone())),
                limits: gate::Limits::default(),
                pid_salt,
                base: base.to_path_buf(),
                registry: Arc::new(|| true),
            },
        )
        .unwrap();
        gate.set_node(&NodeState::Running {
            me: self_info(SERVER_NODE),
        });
        gate
    }

    /// O app que serve "reiniciou": outro portão, com o sal guardado na
    /// pasta (`pid_salt`) ou com `salt`.
    fn restart_gate(&mut self, salt: Option<[u8; 16]>) {
        self.restart_gate_with(salt, self.daemon.dial());
    }

    /// [`Rig::restart_gate`] com o daemon visto por `dial`.
    fn restart_gate_with(&mut self, salt: Option<[u8; 16]>, dial: gate::DaemonDial) {
        let salt =
            salt.unwrap_or_else(|| gate::salt::pid_salt(true, self.server_base.path()).unwrap());
        self.node.cut();
        self.gate = Self::gate(
            dial,
            self.server_base.path(),
            self.home.path(),
            &self.server_key,
            &self.server_pairings,
            salt,
        );
        self.node.swap(self.gate.clone());
    }

    fn dial_with(&self, key: Arc<DeviceKey>, device: PublicKey) -> Arc<TailnetDial> {
        Arc::new(TailnetDial {
            node: self.node.clone(),
            key,
            pairings: self.client_pairings.clone(),
            device,
            host: SERVER_HOST.into(),
            port: GATE_PORT,
            limits: Limits::default(),
        })
    }

    fn dial(&self) -> Arc<TailnetDial> {
        self.dial_with(self.client_key.clone(), self.server_key.public())
    }

    fn connect(&self) -> Result<Arc<crate::remote::link::Link>, String> {
        self.links
            .connect_tailnet(HOST_ID, self.dial())
            .map_err(|e| e.to_string())
    }

    fn wait_state(&self, want: LinkState) {
        let until = Instant::now() + WAIT;
        while self.links.state(HOST_ID) != Some(want) {
            assert!(Instant::now() < until, "{:?}", self.links.state(HOST_ID));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn states(&self) -> Vec<LinkState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.state)
            .collect()
    }
}

/// A saída de um PTY numa fila.
fn pump(master: &dyn MasterPty) -> mpsc::Receiver<Vec<u8>> {
    let mut reader = master.try_clone_reader().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    rx
}

/// Junta a saída até `needle` aparecer, com prazo.
fn wait_for(rx: &mpsc::Receiver<Vec<u8>>, seen: &mut Vec<u8>, needle: &str) {
    let until = Instant::now() + WAIT;
    while !String::from_utf8_lossy(seen).contains(needle) {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(chunk) => seen.extend(chunk),
            Err(_) => panic!("{needle} não chegou: {:?}", String::from_utf8_lossy(seen)),
        }
    }
}

fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// A fila acaba (a ponte caiu) dentro do prazo.
fn wait_eof(rx: &mpsc::Receiver<Vec<u8>>) {
    let until = Instant::now() + WAIT;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("a saída não acabou"),
        }
    }
}

// --- criar, digitar, ver, redimensionar --------------------------------------

#[test]
fn a_session_through_the_tailnet_types_shows_and_resizes() {
    let r = Rig::new();
    let link = r.connect().unwrap();
    assert_eq!(link.via(), None, "sem via do SSH");
    assert!(!link.replaced());
    assert_eq!(r.states(), vec![LinkState::Connecting, LinkState::Up]);

    let id = Uuid::new_v4();
    let (master, _child) = link
        .client()
        .spawn_tailnet(id, size(24, 80), Some("aba".into()))
        .unwrap();
    assert!(r.daemon.alive(id), "a sessão mora no daemon de lá");
    // O processo é de outra máquina: nenhum pid sai do cliente.
    assert_eq!(master.process_group_leader(), None);
    let rx = pump(&*master);
    let mut writer = master.take_writer().unwrap();
    let mut seen = Vec::new();
    writer.write_all(b"echo TYBA_$((40+2))\n").unwrap();
    wait_for(&rx, &mut seen, "TYBA_42");

    master.resize(size(40, 100)).unwrap();
    writer.write_all(b"stty size\n").unwrap();
    wait_for(&rx, &mut seen, "40 100");

    // A lista do outro lado mostra a sessão, sem pid.
    let listed = link.client().list().unwrap();
    let info = listed.iter().find(|p| p.id == id).expect("listada");
    assert_eq!(info.pid, None);
    assert_eq!((info.rows, info.cols), (40, 100));

    link.client().kill(id).unwrap();
    wait_eof(&rx);
}

/// O spawn com `argv`/`env` deste lado nunca sai pelo tailnet, e o do
/// tailnet não sai por outro conector.
#[test]
fn spawn_routes_are_not_interchangeable() {
    let r = Rig::new();
    let link = r.connect().unwrap();
    let remote = RemoteSpawn {
        argv: vec!["/bin/sh".into()],
        ..Default::default()
    };
    match link.client().spawn_remote(
        Uuid::new_v4(),
        remote,
        size(24, 80),
        tyba_ptyd::protocol::Sweep::Never,
    ) {
        Err(Failure::Refused(_)) => {}
        other => panic!("{:?}", other.map(|_| ())),
    }
    let local = DaemonClient::connect(&r.daemon.socket).unwrap();
    match local.spawn_tailnet(Uuid::new_v4(), size(24, 80), None) {
        Err(Failure::Refused(_)) => {}
        other => panic!("{:?}", other.map(|_| ())),
    }
    local.close_control();
}

// --- queda e volta ----------------------------------------------------------

/// A ponte cai: o link fica `Down`, a saída do PTY acaba sem dar o processo
/// por encerrado, e a volta acha o mesmo daemon (não `Gone`) e religa a
/// sessão pelo id, com a tela de antes.
#[test]
fn the_bridge_drops_and_comes_back_to_the_same_session() {
    let r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    let (master, _child) = link.client().spawn_tailnet(id, size(24, 80), None).unwrap();
    let rx = pump(&*master);
    let mut writer = master.take_writer().unwrap();
    let mut seen = Vec::new();
    writer.write_all(b"echo ANTES_$((1+1))\n").unwrap();
    wait_for(&rx, &mut seen, "ANTES_2");

    r.node.cut();
    r.wait_state(LinkState::Down);
    wait_eof(&rx);
    assert!(r.daemon.alive(id), "a queda não mata a sessão lá");

    let back = r.connect().unwrap();
    assert!(!back.replaced(), "mesmo daemon: não é Gone");
    assert!(!r.states().contains(&LinkState::Gone), "{:?}", r.states());
    let info = back
        .client()
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == id)
        .expect("a sessão segue listada");
    let again = back.client().reattach(&info).unwrap();
    let rx = pump(&*again.pair.0);
    let mut seen = Vec::new();
    // O anel traz a tela de antes.
    wait_for(&rx, &mut seen, "ANTES_2");
    let mut writer = again.pair.0.take_writer().unwrap();
    writer.write_all(b"echo VOLTOU_$((2+3))\n").unwrap();
    wait_for(&rx, &mut seen, "VOLTOU_5");
    back.client().kill(id).unwrap();
}

/// O app que serve reinicia (portão novo, o mesmo `tyba-ptyd`): com o sal
/// guardado, o pid mascarado é o mesmo e a volta religa a sessão (`list` e
/// `reattach`, com a tela de antes); o mesmo cliente reabre a conexão de
/// controle sozinho (o `reopen` do R2). Com um sal novo, o R2 daria tudo por
/// perdido (`Gone`): é por isso que o sal é guardado.
#[test]
fn a_restarted_gate_keeps_the_masked_pid_so_nothing_is_lost() {
    let mut r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    let (master, _child) = link.client().spawn_tailnet(id, size(24, 80), None).unwrap();
    let rx = pump(&*master);
    let mut writer = master.take_writer().unwrap();
    let mut seen = Vec::new();
    writer.write_all(b"echo ANTES_$((3+4))\n").unwrap();
    wait_for(&rx, &mut seen, "ANTES_7");

    r.restart_gate(None);
    r.wait_state(LinkState::Down);
    wait_eof(&rx);
    // O cliente de antes reabre no mesmo daemon (pid mascarado igual).
    assert!(link.client().list().unwrap().iter().any(|p| p.id == id));
    let back = r.connect().unwrap();
    assert!(!back.replaced());
    assert!(!r.states().contains(&LinkState::Gone), "{:?}", r.states());
    // A volta religa a sessão de antes, com a tela de antes.
    let info = back
        .client()
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == id)
        .expect("a sessão segue listada depois do reinício");
    let again = back.client().reattach(&info).unwrap();
    let rx = pump(&*again.pair.0);
    let mut seen = Vec::new();
    wait_for(&rx, &mut seen, "ANTES_7");
    let mut writer = again.pair.0.take_writer().unwrap();
    writer.write_all(b"echo DEPOIS_$((4+4))\n").unwrap();
    wait_for(&rx, &mut seen, "DEPOIS_8");
    drop(again);

    // Contraprova: o sal que muda a cada subida vira "outro daemon".
    r.restart_gate(Some([9; 16]));
    let until = Instant::now() + WAIT;
    while !back.client().is_closed() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(back.client().list().is_err(), "o reopen recusa outro pid");
    let other = r.connect().unwrap();
    assert!(other.replaced());
    assert!(r.states().contains(&LinkState::Gone));
    // O portão novo só deixa tocar o que mostrou numa lista.
    assert!(other.client().kill(id).is_err());
    assert!(other.client().list().unwrap().iter().any(|p| p.id == id));
    other.client().kill(id).unwrap();
}

// --- revogação e recusas ----------------------------------------------------

/// Revogar o aparelho no lado que serve derruba o cliente na hora, mata a
/// sessão que ele abriu, e a volta não passa mais do handshake.
#[test]
fn revoking_on_the_serving_side_drops_the_client() {
    let r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    let (master, _child) = link.client().spawn_tailnet(id, size(24, 80), None).unwrap();
    let rx = pump(&*master);

    assert_eq!(r.gate.revoke(&r.client_key.public()), Ok(true));
    r.wait_state(LinkState::Down);
    wait_eof(&rx);
    assert!(!r.daemon.alive(id), "a sessão do aparelho revogado morre");
    let err = r.connect().unwrap_err();
    assert!(err.contains("handshake"), "{err}");
}

/// Revogar o outro aparelho deste lado derruba as conexões vivas e nada
/// mais disca.
#[test]
fn revoking_on_the_client_side_drops_and_stops_dialing() {
    let r = Rig::new();
    let _link = r.connect().unwrap();
    assert_eq!(r.client_pairings.revoke(&r.server_key.public()), Ok(true));
    r.wait_state(LinkState::Down);
    let dials = r.node.dials.load(Ordering::SeqCst);
    assert!(r.connect().unwrap_err().contains("not_paired"));
    assert_eq!(r.node.dials.load(Ordering::SeqCst), dials, "nem disca");
}

/// Um aparelho que o lado que serve não pareou não abre o canal (e nada
/// chega ao daemon); um que este lado não pareou nem é discado.
#[test]
fn an_unpaired_device_does_not_connect() {
    let r = Rig::new();
    let stranger = Arc::new(DeviceKey::generate().unwrap());
    let dial = r.dial_with(stranger, r.server_key.public());
    let err = r
        .links
        .connect_tailnet(HOST_ID, dial)
        .unwrap_err()
        .to_string();
    assert!(err.contains("handshake"), "{err}");

    let unknown = DeviceKey::generate().unwrap().public();
    let dials = r.node.dials.load(Ordering::SeqCst);
    let err = r
        .links
        .connect_tailnet(HOST_ID, r.dial_with(r.client_key.clone(), unknown))
        .unwrap_err()
        .to_string();
    assert!(err.contains("not_paired"), "{err}");
    assert_eq!(r.node.dials.load(Ordering::SeqCst), dials);
}

/// Mão única: com o cliente `Outgoing` (pediu) e o portão `Incoming`
/// (deixou), a ponte sobe. Com o cliente só `Incoming` (este deixou o outro
/// acessar), o cliente daqui nem disca o outro.
#[test]
fn a_one_way_pairing_only_dials_from_the_side_that_asked() {
    use super::super::pairing::Access;
    let r = Rig::new();
    let as_seen = |me: &str, peer: &str| check_peer(&self_info(me), &whois(peer)).unwrap();
    let (ck, sk) = (r.client_key.public(), r.server_key.public());
    r.server_pairings.revoke(&ck).unwrap();
    r.server_pairings
        .pair_labeled(
            &ck,
            &as_seen(SERVER_NODE, CLIENT_NODE),
            None,
            Access::Incoming,
        )
        .unwrap();
    r.client_pairings.revoke(&sk).unwrap();
    r.client_pairings
        .pair_labeled(
            &sk,
            &as_seen(CLIENT_NODE, SERVER_NODE),
            None,
            Access::Outgoing,
        )
        .unwrap();
    let _link = r.connect().unwrap();
    _link.client().list().unwrap();

    r.client_pairings.revoke(&sk).unwrap();
    r.wait_state(LinkState::Down);
    r.client_pairings
        .pair_labeled(
            &sk,
            &as_seen(CLIENT_NODE, SERVER_NODE),
            None,
            Access::Incoming,
        )
        .unwrap();
    let dials = r.node.dials.load(Ordering::SeqCst);
    let err = r.connect().unwrap_err();
    assert!(err.contains("not_paired"), "{err}");
    assert_eq!(r.node.dials.load(Ordering::SeqCst), dials, "nem disca");
}

/// O "último uso" do aparelho, dos dois lados.
fn last_used(p: &Pairings, key: &PublicKey) -> Option<i64> {
    p.list()
        .into_iter()
        .find(|d| d.device_pubkey == *key)
        .expect("pareado")
        .last_used_at
}

/// O `dial` chegou a outro nó (o coordenador desviou): recusado pelo WhoIs,
/// antes de qualquer byte do Noise. Nada chega ao outro lado, e nada é
/// anotado como uso.
#[test]
fn a_dial_that_lands_on_another_node_is_refused() {
    let r = Rig::new();
    *r.node.captured.lock().unwrap() = Some(Vec::new());
    *r.node.answers_as.lock().unwrap() = "nOUTRO".into();
    let err = r.connect().unwrap_err();
    assert!(err.contains("other_device"), "{err}");
    let held = r.node.captured.lock().unwrap().take().unwrap();
    assert_eq!(held.len(), 1, "o dial aconteceu");
    for conn in &held {
        conn.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 64];
        match (&*conn).read(&mut buf) {
            Ok(0) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            other => panic!("chegou algo ao outro nó: {other:?}"),
        }
    }
    assert_eq!(last_used(&r.client_pairings, &r.server_key.public()), None);
    assert_eq!(last_used(&r.server_pairings, &r.client_key.public()), None);
}

/// O coordenador comprometido: o WhoIs diz o nó e o login pareados, mas
/// quem atende é outro portão, com outra chave estática (um aparelho da
/// mesma conta que pareou com este cliente). O IK com a chave fixada falha:
/// nenhum `admit` (nem "último uso") de nenhum dos lados.
#[test]
fn the_right_whois_with_another_static_key_is_refused() {
    let r = Rig::new();
    let impostor_base = tmp();
    let impostor_key = Arc::new(DeviceKey::generate().unwrap());
    let impostor_pairings = Pairings::open(true, impostor_base.path()).unwrap();
    let seen = check_peer(&self_info(SERVER_NODE), &whois(CLIENT_NODE)).unwrap();
    impostor_pairings
        .pair(&r.client_key.public(), &seen)
        .unwrap();
    let impostor = Rig::gate(
        r.daemon.dial(),
        impostor_base.path(),
        r.home.path(),
        &impostor_key,
        &impostor_pairings,
        [7; 16],
    );
    r.node.swap(impostor.clone());
    let err = r.connect().unwrap_err();
    assert!(err.contains("handshake"), "{err}");
    assert_eq!(last_used(&r.client_pairings, &r.server_key.public()), None);
    assert_eq!(last_used(&impostor_pairings, &r.client_key.public()), None);
    assert_eq!(impostor_pairings.live_count(&r.client_key.public()), 0);
    assert_eq!(r.server_pairings.live_count(&r.client_key.public()), 0);
}

// --- gate do T6a ------------------------------------------------------------

/// O daemon como o portão o vê, por um intermediário que chama `on_spawn`
/// quando um `Spawn` passa (antes de entregá-lo) e avisa em `spawned` cada
/// `Spawned` que o daemon devolve.
fn spying_dial(
    socket: PathBuf,
    on_spawn: Arc<dyn Fn() + Send + Sync>,
    spawned: Arc<AtomicUsize>,
) -> gate::DaemonDial {
    use tyba_ptyd::protocol::{read_frame, write_frame, Reply, Request};
    Arc::new(move || {
        let daemon = UnixStream::connect(&socket)?;
        let (gate_end, ours) = UnixStream::pair()?;
        let (up_in, mut up_out) = (ours.try_clone()?, daemon.try_clone()?);
        let on_spawn = on_spawn.clone();
        std::thread::spawn(move || {
            let mut input = io::BufReader::new(up_in);
            while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                if matches!(f.header, Request::Spawn { .. }) {
                    on_spawn();
                }
                if write_frame(&mut up_out, &f).is_err() {
                    break;
                }
            }
            let _ = up_out.shutdown(Shutdown::Write);
        });
        let (down_in, mut down_out) = (daemon, ours);
        let spawned = spawned.clone();
        std::thread::spawn(move || {
            let mut input = io::BufReader::new(down_in);
            while let Ok(Some(f)) = read_frame::<Reply>(&mut input) {
                if matches!(f.header, Reply::Spawned { .. }) {
                    spawned.fetch_add(1, Ordering::SeqCst);
                }
                if write_frame(&mut down_out, &f).is_err() {
                    break;
                }
            }
            let _ = down_out.shutdown(Shutdown::Both);
        });
        Ok(gate_end)
    })
}

/// A ponte cai entre o `Spawn` e o `Spawned`: o daemon de lá cria a sessão
/// (`Sweep::Never`), o `Spawned` não chega ao cliente, e o `Kill` dele seria
/// recusado pelo filtro (o id nunca chegou ao `Known`). O portão mata a
/// sessão que nasceu sem dono: nenhuma sobra viva.
#[test]
fn a_bridge_that_drops_between_spawn_and_spawned_leaves_nothing_alive() {
    let mut r = Rig::new();
    let node = r.node.clone();
    let spawned = Arc::new(AtomicUsize::new(0));
    let cut: Arc<dyn Fn() + Send + Sync> = Arc::new(move || node.cut());
    let dial = spying_dial(r.daemon.socket.clone(), cut, spawned.clone());
    r.restart_gate_with(None, dial);
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    assert!(link.client().spawn_tailnet(id, size(24, 80), None).is_err());
    // O daemon criou a sessão (o `Spawned` voltou ao portão)...
    let until = Instant::now() + WAIT;
    while spawned.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "o spawn não chegou ao daemon");
        std::thread::sleep(Duration::from_millis(10));
    }
    // ...e ela não fica viva (nem na tabela do portão).
    while r.daemon.alive(id) || !r.gate.sessions().is_empty() {
        assert!(Instant::now() < until, "a sessão ficou viva sem dono");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Gate do T6a: o app que serve reinicia e o portão novo ainda sabe de quem
/// é cada sessão de antes; revogar o aparelho a mata.
#[test]
fn revoking_after_a_restart_kills_the_sessions_from_before() {
    let mut r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    let (_master, _child) = link.client().spawn_tailnet(id, size(24, 80), None).unwrap();
    r.restart_gate(None);
    assert_eq!(r.gate.sessions(), vec![(id, r.client_key.public())]);
    assert!(r.daemon.alive(id));
    assert_eq!(r.gate.revoke(&r.client_key.public()), Ok(true));
    assert!(!r.daemon.alive(id), "a sessão de antes do reinício morre");
}

/// A recusa do filtro do portão (id fora do alcance) não é "não havia o
/// que matar": o `close_control` devolve o id para o próximo cliente.
#[test]
fn a_gate_refusal_is_not_taken_as_nothing_to_kill() {
    let r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    link.client().lose_spawn_answer(id);
    assert_eq!(link.client().close_control(), vec![id]);
    // O daemon local que diz "não existe" é "não havia".
    let local = DaemonClient::connect(&r.daemon.socket).unwrap();
    local.lose_spawn_answer(id);
    assert!(local.close_control().is_empty());
}

/// O `host_id` do tailnet tem espaço de nomes próprio: o caminho do SSH
/// nunca devolve o link do tailnet (nem o contrário), e um id sem o
/// prefixo não abre link do tailnet.
#[test]
fn tailnet_host_ids_have_their_own_namespace() {
    use crate::remote::link::{is_tailnet_id, TAILNET_PREFIX};
    let r = Rig::new();
    assert!(HOST_ID.starts_with(TAILNET_PREFIX) && is_tailnet_id(HOST_ID));
    let link = r.connect().unwrap();
    assert!(Arc::ptr_eq(&r.links.live(HOST_ID).unwrap(), &link));
    assert!(
        r.links.connect(HOST_ID, "alias").is_err(),
        "o SSH não reusa o link do tailnet"
    );
    let dials = r.node.dials.load(Ordering::SeqCst);
    assert!(r.links.connect_tailnet(SERVER_NODE, r.dial()).is_err());
    assert_eq!(r.node.dials.load(Ordering::SeqCst), dials, "nem disca");
    assert!(Arc::ptr_eq(&r.links.live(HOST_ID).unwrap(), &link));
}

// --- o registro pelo tailnet (S6) --------------------------------------------

/// `tyba session ls -S`: o cliente lê, pelo portão de lá, a lista de sessões
/// do registro do outro aparelho. Só a grade (o PTY do Orbit e a aba dele
/// saem), o rótulo redigido com a redação do app que serve (o literal do
/// Orbit carregado ali; o daemon do teste não redige nada além do piso) e
/// nada da pasta. A leitura não muda o registro de lá.
#[test]
fn a_paired_device_lists_the_sessions_of_the_other_one() {
    use crate::daemon::client::{Connector, RegistryBase};
    use portable_pty::CommandBuilder;
    use tyba_ptyd::protocol::Sweep;
    use tyba_registry::{Layout, Session, Tab};

    let r = Rig::with(Daemon::start_with(true));
    let local = DaemonClient::connect(&r.daemon.socket).unwrap();
    let sleeper = || {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "sleep 30"]);
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        cmd
    };
    let (grid, orbit) = (Uuid::new_v4(), Uuid::new_v4());
    local
        .spawn(grid, &sleeper(), size(24, 80), Sweep::Never, None)
        .unwrap();
    local
        .spawn(orbit, &sleeper(), size(24, 80), Sweep::OnKill, None)
        .unwrap();
    let slot = "s6-connect-literal";
    let literal = "s6-synthetic-orbit-value-Wm3";
    let mut tab = Tab::from_pty(grid);
    tab.title = Some("build".into());
    let mut session = Session::new(
        &format!("api {literal}"),
        Some("/home/dev/secret-project".into()),
        tab,
        Default::default(),
    );
    session.tabs.push(Tab::from_pty(orbit));
    let layout = Layout {
        active_session: Some(session.id),
        sessions: vec![session],
    };
    // Gravado antes do literal existir nesta execução (a ordem do boot).
    let written = local
        .registry_replace(&layout, RegistryBase::Migrate)
        .unwrap();
    crate::session::redact::set_literal(slot, literal);

    let client =
        DaemonClient::connect_via(Connector::Tailnet(r.dial()), Duration::from_secs(5)).unwrap();
    // O que sai do portão, antes de qualquer redação deste lado: o
    // `registry_get` do cliente só lê o JSON. O literal já não está ali (o
    // daemon do teste gravou e respondeu com ele cru).
    let raw = client.registry_get().map(|(_, l)| l);
    let stored = local.registry_get().map(|(_, l)| l);
    let listing = crate::tailnet::cli::remote_listing(&client);
    crate::session::redact::forget_literal(slot);
    let stored = serde_json::to_string(&stored.unwrap()).unwrap();
    assert!(stored.contains(literal), "o daemon do teste guarda cru");
    let raw = serde_json::to_string(&raw.unwrap()).unwrap();
    assert!(!raw.contains(literal), "saiu do portão sem redação: {raw}");
    assert!(!raw.contains("secret-project"), "{raw}");
    let listing = listing.unwrap();
    assert_eq!(listing.workspaces.len(), 1);
    let ws = &listing.workspaces[0];
    assert!(!ws.label.contains(literal), "{}", ws.label);
    assert!(ws.label.starts_with("api "), "{}", ws.label);
    assert_eq!(ws.tabs.len(), 1, "a aba do Orbit saiu");
    assert_eq!(ws.tabs[0].label, "build");
    assert_eq!(ws.panes.len(), 1);
    assert_eq!(ws.panes[0].id, grid.to_string());
    let json = serde_json::to_string(&listing).unwrap();
    assert!(!json.contains("secret-project"), "{json}");
    assert!(!json.contains(&orbit.to_string()), "{json}");
    drop(client);

    // Só leitura: o registro de lá segue na mesma versão.
    let (now, _) = local.registry_get().unwrap();
    assert_eq!(now, written);
    let _ = local.kill(grid);
    let _ = local.kill(orbit);
}

/// S6b, ponta a ponta (daemon real com registro, portão real, cliente pelo
/// tailnet): `capture -S` e `wait -S` num pane da grade do outro aparelho.
/// A tela chega redigida deste lado; o `wait` vê o comando de lá fechar
/// pelo OSC 133; o pane do Orbit não se alcança (nem pela lista, nem por
/// `Attach` direto, que o portão recusa); e nada muda lá: o registro segue
/// na mesma versão e o PTY segue vivo.
#[test]
fn a_paired_device_captures_and_waits_on_a_pane_of_the_other_one() {
    use crate::cli::{CaptureResult, ControlRequest, HostRef, WaitResult, EXIT_TARGET};
    use crate::daemon::client::{Connector, RegistryBase};
    use crate::tailnet::cli::{capture_on, wait_on};
    use portable_pty::CommandBuilder;
    use tyba_ptyd::protocol::Sweep;
    use tyba_registry::{Layout, Session, Tab};

    let r = Rig::with(Daemon::start_with(true));
    let local = DaemonClient::connect(&r.daemon.socket).unwrap();
    let shell = |script: &str| {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        cmd
    };
    let (grid, orbit) = (Uuid::new_v4(), Uuid::new_v4());
    // Um "shell integrado" de mentira: prompt, um comando que imprime uma
    // chave inventada e só fecha (`D;5`) dali a 3 s.
    local
        .spawn(
            grid,
            &shell(
                "printf '\\033]133;A\\007$ \\033]133;C\\007key AKIAZZZZEXAMPLE00000\\r\\n'; \
                 sleep 3; printf '\\033]133;D;5\\007\\033]133;A\\007$ '; sleep 30",
            ),
            size(24, 80),
            Sweep::Never,
            None,
        )
        .unwrap();
    local
        .spawn(
            orbit,
            &shell("printf 'orbit screen\\r\\n'; sleep 30"),
            size(24, 80),
            Sweep::OnKill,
            None,
        )
        .unwrap();
    let mut session = Session::new("api", None, Tab::from_pty(grid), Default::default());
    session.tabs.push(Tab::from_pty(orbit));
    let layout = Layout {
        active_session: Some(session.id),
        sessions: vec![session],
    };
    let written = local
        .registry_replace(&layout, RegistryBase::Migrate)
        .unwrap();
    let host = HostRef {
        id: HOST_ID.into(),
        name: Some(SERVER_HOST.into()),
    };
    let request = |op: &str, target: &str| ControlRequest {
        v: crate::cli::PROTOCOL_VERSION,
        op: op.into(),
        target: Some(target.into()),
        server: Some(SERVER_HOST.into()),
        ..Default::default()
    };
    let tailnet = || Connector::Tailnet(r.dial());
    // A saída do printf chega ao anel.
    let deadline = std::time::Instant::now() + WAIT;
    let captured = loop {
        let response = capture_on(
            tailnet(),
            host.clone(),
            &request("capture", &grid.to_string()),
        );
        let result: CaptureResult =
            serde_json::from_value(response.result.clone().expect("capture")).unwrap();
        if result.lines.iter().any(|l| l.contains("key")) {
            break result;
        }
        assert!(std::time::Instant::now() < deadline, "{result:?}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(captured.host, Some(host.clone()));
    let text = captured.lines.join("\n");
    assert!(text.contains("key "), "{text:?}");
    assert!(!text.contains("AKIAZZZZ"), "sem redação: {text:?}");

    // O comando ainda roda: o `wait` espera o `D;5` ao vivo.
    let connected = || true;
    let response = wait_on(tailnet(), host.clone(), &request("wait", "1"), &connected);
    let waited: WaitResult = serde_json::from_value(response.result.expect("wait")).unwrap();
    assert_eq!((waited.exit_code, waited.waited), (Some(5), true));
    assert_eq!(waited.pane, grid.to_string());
    // De novo: já no prompt, responde na hora com o último código.
    let response = wait_on(tailnet(), host.clone(), &request("wait", "1"), &connected);
    let again: WaitResult = serde_json::from_value(response.result.expect("wait")).unwrap();
    assert_eq!((again.exit_code, again.waited), (Some(5), false));

    // O Orbit: fora da lista de lá, e o `Attach` direto é recusado no
    // portão (o id não foi listado ao par).
    let refused = capture_on(
        tailnet(),
        host.clone(),
        &request("capture", &orbit.to_string()),
    );
    assert_eq!(refused.code, Some(EXIT_TARGET), "{refused:?}");
    let client = DaemonClient::connect_via(tailnet(), Duration::from_secs(5)).unwrap();
    client.list().unwrap();
    let direct = client.observe(orbit, &mut |_| false);
    assert!(direct.is_err(), "o portão deixou ler o Orbit");

    // Nada mudou lá.
    let (now, _) = local.registry_get().unwrap();
    assert_eq!(now, written);
    let alive = local.list().unwrap();
    assert!(alive.iter().any(|p| p.id == grid && p.exited.is_none()));
    let _ = local.kill(grid);
    let _ = local.kill(orbit);
}

/// Gate do T8b, C4, ponta a ponta (daemon real, portão real, cliente pelo
/// tailnet): o `observe` do `capture|wait -S` não mexe no "visto" do daemon
/// de lá, nem quando acaba normal (`Detach`) nem quando a ponte cai no meio.
#[test]
fn observing_through_the_tailnet_never_moves_what_the_daemon_counts_as_seen() {
    use crate::daemon::client::{Connector, Seen};
    use portable_pty::CommandBuilder;
    use tyba_ptyd::protocol::Sweep;

    let r = Rig::with(Daemon::start_with(true));
    let local = DaemonClient::connect(&r.daemon.socket).unwrap();
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.args(["-c", "printf 'OBSERVED_OUT\\r\\n'; sleep 30"]);
    cmd.env_clear();
    cmd.env("PATH", "/usr/bin:/bin");
    let grid = Uuid::new_v4();
    // A aba daqui fica ligada (largá-la contaria como visto o que levou).
    let _tab = local
        .spawn(grid, &cmd, size(24, 80), Sweep::Never, None)
        .unwrap();
    // O `seen` que um `Attach` novo daqui recebe, sem mexer nele (sai com
    // `Detach { processed: 0 }` e espera o `Ok`).
    let socket = r.daemon.socket.clone();
    let seen_here = move || {
        use tyba_ptyd::protocol::{read_frame, write_frame, Frame, Reply, Request};
        let conn = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        conn.set_read_timeout(Some(WAIT)).unwrap();
        let mut out = conn.try_clone().unwrap();
        let mut input = std::io::BufReader::new(conn);
        let v = tyba_ptyd::protocol::PROTOCOL_VERSION;
        write_frame(&mut out, &Frame::new(Request::Hello { v })).unwrap();
        write_frame(
            &mut out,
            &Frame::new(Request::Attach {
                seq: 1,
                id: grid,
                relay: false,
            }),
        )
        .unwrap();
        let mut seen = None;
        while seen.is_none() {
            if let Reply::Attached { seen: s, .. } =
                read_frame::<Reply>(&mut input).unwrap().unwrap().header
            {
                seen = Some(s);
            }
        }
        let detach = Request::Detach {
            seq: 2,
            id: grid,
            processed: Some(0),
        };
        write_frame(&mut out, &Frame::new(detach)).unwrap();
        while !matches!(
            read_frame::<Reply>(&mut input).unwrap().unwrap().header,
            Reply::Ok { seq: 2 }
        ) {}
        seen.unwrap()
    };
    let client =
        DaemonClient::connect_via(Connector::Tailnet(r.dial()), Duration::from_secs(5)).unwrap();
    // O `List` filtrado põe o id entre os que o par pode tocar.
    assert!(client.list().unwrap().iter().any(|p| p.id == grid));

    // Até a saída chegar e, depois, um fim normal (`Detach`).
    let observe_until_output = |cut: bool| {
        let mut got = Vec::new();
        let until = Instant::now() + WAIT;
        let _ = client.observe(grid, &mut |s| {
            // O `observe` só acaba pela saída ou pela queda da ponte: se
            // nenhuma das duas chegar, falha em vez de girar para sempre.
            assert!(Instant::now() < until, "o observe não acabou");
            match s {
                Seen::Ring { bytes, .. } | Seen::Output(bytes) => got.extend_from_slice(bytes),
                _ => {}
            }
            if String::from_utf8_lossy(&got).contains("OBSERVED_OUT") {
                if cut {
                    // A ponte cai sem `Detach`.
                    r.node.cut();
                    return true;
                }
                return false;
            }
            true
        });
        assert!(String::from_utf8_lossy(&got).contains("OBSERVED_OUT"));
    };
    observe_until_output(false);
    assert_eq!(seen_here(), 0, "o fim normal do observe");
    observe_until_output(true);
    let until = Instant::now() + WAIT;
    while !r.gate.presence().is_empty() {
        assert!(Instant::now() < until, "a ponte não acabou");
        std::thread::sleep(Duration::from_millis(10));
    }
    // O daemon solta a conexão do portão logo depois da presença sair.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(seen_here(), 0, "a queda do observe");
    let _ = local.kill(grid);
}

// --- CLI remota (fatia 7) -----------------------------------------------------

/// O app falso atrás da CLI remota do lado que mostra a sessão: a sessão de
/// quem chama (do aparelho) e um pane daqui; o modo é o que o teste puser.
struct RelayApp {
    caller: Uuid,
    local: Uuid,
    mode: Mutex<crate::cli::relay_policy::RelayMode>,
    dispatched: Mutex<Vec<(String, Option<String>, String)>>,
}

impl crate::remote::relay::Backend for RelayApp {
    fn snapshot(&self) -> (Vec<crate::session::Session>, crate::cli::Listing) {
        use crate::cli::{Listing, PaneEntry, TabEntry, WorkspaceEntry};
        use crate::session::{SessionKind, SessionStatus};
        let mut sessions = Vec::new();
        let remote = SessionKind::Remote {
            host_id: HOST_ID.into(),
        };
        for (id, kind, title) in [
            (self.local, SessionKind::Shell, "local-editor"),
            (self.caller, remote, "server"),
        ] {
            let mut s = crate::session::tests::make(kind, SessionStatus::Running);
            s.id = id;
            s.title = title.into();
            sessions.push(s);
        }
        let pane = |id: Uuid, label: &str, position| PaneEntry {
            id: id.to_string(),
            position,
            tab: "t-1".into(),
            label: label.into(),
            kind: "shell".into(),
            agent: None,
        };
        let listing = Listing {
            workspaces: vec![WorkspaceEntry {
                id: "aaaaaaaa-0000-4000-8000-000000000001".into(),
                label: "work".into(),
                name: "work".into(),
                short_id: "aaaaaa1".into(),
                tabs: vec![TabEntry {
                    id: "t-1".into(),
                    short_id: "t1".into(),
                    position: 1,
                    label: "work".into(),
                    active: true,
                    panes: vec![self.local.to_string(), self.caller.to_string()],
                    titled: true,
                }],
                panes: vec![
                    pane(self.local, "local-editor", 1),
                    pane(self.caller, "server", 2),
                ],
                ..Default::default()
            }],
        };
        (sessions, listing)
    }

    fn mode(&self, _host_id: &str) -> crate::cli::relay_policy::RelayMode {
        *self.mode.lock().unwrap()
    }

    fn dispatch(
        &self,
        request: &crate::cli::ControlRequest,
        origin: crate::cli::idempotency::Origin<'_>,
        _connected: &dyn Fn() -> bool,
    ) -> crate::cli::ControlResponse {
        self.dispatched.lock().unwrap().push((
            request.op.clone(),
            request.target.clone(),
            format!("{origin:?}"),
        ));
        crate::cli::ControlResponse::error(7, "dispatched by the test app")
    }
}

/// Fatia 7, ponta a ponta com dois "aparelhos" no mesmo processo: a sessão
/// aberta pelo portão (com o `tyba-ptyd` de verdade como agente) leva o
/// token; o `tyba` da pasta do agente → `tyba-ptyd _cli` → `Relay` no
/// daemon → `RelayAsk` pela ponte do portão (Noise) → o cliente (anexado
/// com relay) → `remote::relay` → `RelayReply` de volta pelo portão. No
/// modo restrito, o `ls` só mostra a sessão do aparelho e um pane daqui
/// sai como um que não existe; no completo, o mesmo pedido chega ao app,
/// com a origem do relay.
#[test]
fn the_remote_cli_crosses_the_gate_and_follows_the_mode() {
    use crate::cli::relay_policy::RelayMode;
    let mut r = Rig::new();
    let tools = tmp();
    let agent = LocalAgent {
        bin: crate::remote::link::tests::real_ptyd(tools.path()),
        wrapper_dir: ensure_agent_dir(r.server_base.path()).unwrap(),
        socket: r.daemon.socket.clone(),
    };
    let salt = gate::salt::pid_salt(true, r.server_base.path()).unwrap();
    r.node.cut();
    r.gate = Rig::gate_with(
        r.daemon.dial(),
        r.server_base.path(),
        r.home.path(),
        &r.server_key,
        &r.server_pairings,
        salt,
        agent,
    );
    r.node.swap(r.gate.clone());

    let link = r.connect().unwrap();
    let caller = Uuid::new_v4();
    let app = Arc::new(RelayApp {
        caller,
        local: Uuid::new_v4(),
        mode: Mutex::new(RelayMode::Scoped),
        dispatched: Mutex::default(),
    });
    let backend: Arc<dyn crate::remote::relay::Backend> = app.clone();
    link.client().set_relay_sink(crate::remote::relay::sink(
        backend,
        HOST_ID.into(),
        Arc::downgrade(link.client()),
    ));
    let (master, _child) = link
        .client()
        .spawn_tailnet(caller, size(24, 200), Some("aba".into()))
        .unwrap();
    let rx = pump(&*master);
    let mut writer = master.take_writer().unwrap();
    let mut seen = Vec::new();
    let tyba = "\"$TYBA_WRAPPER_DIR/tyba\"";

    // Restrito: só a sessão do aparelho aparece; o pane daqui "não existe".
    let line = format!(
        "{tyba} pane ls --json; echo \"[l\"\"s:$?]\"; \
         {tyba} capture {local} 2>/dev/null; echo \"[ca\"\"p:$?]\"\n",
        local = app.local
    );
    writer.write_all(line.as_bytes()).unwrap();
    wait_for(&rx, &mut seen, "[cap:");
    let screen = String::from_utf8_lossy(&seen).into_owned();
    assert!(screen.contains("[ls:0]"), "{screen}");
    assert!(screen.contains(&format!("\"{caller}\"")), "{screen}");
    assert!(!screen.contains("local-editor"), "{screen}");
    assert!(screen.contains("[cap:3]"), "{screen}");
    assert!(app.dispatched.lock().unwrap().is_empty(), "{screen}");

    // Completo (o app diz, a cada pedido): o mesmo `capture` chega ao app.
    *app.mode.lock().unwrap() = RelayMode::Full;
    let line = format!(
        "{tyba} capture {local} 2>/dev/null; echo \"[fu\"\"ll:$?]\"; \
         {tyba} hosts 2>/dev/null; echo \"[ho\"\"sts:$?]\"\n",
        local = app.local
    );
    writer.write_all(line.as_bytes()).unwrap();
    wait_for(&rx, &mut seen, "[hosts:");
    let screen = String::from_utf8_lossy(&seen).into_owned();
    assert!(screen.contains("[full:7]"), "{screen}");
    // O que nunca atravessa segue recusado no completo, sem despacho.
    assert!(screen.contains("[hosts:1]"), "{screen}");
    assert_eq!(
        *app.dispatched.lock().unwrap(),
        vec![(
            "capture".to_string(),
            Some(app.local.to_string()),
            format!("Relay {{ host_id: {HOST_ID:?} }}"),
        )]
    );
    link.client().kill(caller).unwrap();
    wait_eof(&rx);
}
