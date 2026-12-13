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
}

impl FakeNode {
    fn new(gate: Arc<Gate>) -> Arc<FakeNode> {
        Arc::new(FakeNode {
            gate: Mutex::new(Some(gate)),
            answers_as: Mutex::new(SERVER_NODE.into()),
            conns: Mutex::new(Vec::new()),
            dials: AtomicUsize::new(0),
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
        let gate = self.gate.lock().unwrap().clone().ok_or("dial_failed")?;
        // O portão recusa fechando o fd: o cliente vê EOF no handshake.
        let _ = gate.incoming(whois(CLIENT_NODE), OwnedFd::from(theirs));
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
    std::fs::write(&bin, "#!/bin/sh\necho \"PTYD $*\"\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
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
        let daemon = Daemon::start();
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
        let salt = gate::salt::pid_salt(server_base.path()).unwrap();
        let gate = Self::gate(
            &daemon,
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
        daemon: &Daemon,
        base: &Path,
        home: &Path,
        key: &Arc<DeviceKey>,
        pairings: &Pairings,
        pid_salt: [u8; 16],
    ) -> Arc<Gate> {
        let socket = daemon.socket.clone();
        let hooks_dir = base.join("git-hooks");
        let agent = fake_agent(base);
        let gate = Gate::new(
            true,
            Config {
                key: key.clone(),
                pairings: pairings.clone(),
                daemon: Arc::new(move || UnixStream::connect(&socket)),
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
        let salt = salt.unwrap_or_else(|| gate::salt::pid_salt(self.server_base.path()).unwrap());
        self.node.cut();
        self.gate = Self::gate(
            &self.daemon,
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
/// guardado, o pid mascarado é o mesmo e a volta religa a sessão; o mesmo
/// cliente reabre a conexão de controle sozinho (o `reopen` do R2). Com um
/// sal novo, o R2 daria tudo por perdido (`Gone`): é por isso que o sal é
/// guardado.
#[test]
fn a_restarted_gate_keeps_the_masked_pid_so_nothing_is_lost() {
    let mut r = Rig::new();
    let link = r.connect().unwrap();
    let id = Uuid::new_v4();
    let (master, _child) = link.client().spawn_tailnet(id, size(24, 80), None).unwrap();
    let rx = pump(&*master);

    r.restart_gate(None);
    r.wait_state(LinkState::Down);
    wait_eof(&rx);
    // O cliente de antes reabre no mesmo daemon (pid mascarado igual).
    assert!(link.client().list().unwrap().iter().any(|p| p.id == id));
    let back = r.connect().unwrap();
    assert!(!back.replaced());
    assert!(!r.states().contains(&LinkState::Gone), "{:?}", r.states());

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

/// O `dial` chegou a outro nó (o coordenador desviou): recusado pelo WhoIs,
/// antes de qualquer byte do Noise.
#[test]
fn a_dial_that_lands_on_another_node_is_refused() {
    let r = Rig::new();
    *r.node.answers_as.lock().unwrap() = "nOUTRO".into();
    let err = r.connect().unwrap_err();
    assert!(err.contains("other_device"), "{err}");
}
