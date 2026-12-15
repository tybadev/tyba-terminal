//! Integração com o `tyba-tailnet` de verdade, compilado aqui com as mesmas
//! tags do CI (`TAILNET_TAGS` em `.github/workflows/gates.yml`). Sem `go` no
//! PATH, os testes que precisam do binário avisam e saem sem rodar — **menos**
//! com `TYBA_REQUIRE_TAILNET_HELPER=1` (o job `rust` do CI no Ubuntu, que
//! instala o Go do `go.mod`): aí build que falha é teste que falha. Nada aqui
//! usa rede nem login, menos o `#[ignore]` do fim.
//!
//! O ciclo do nó (`Node`) roda também contra um auxiliar falso: um processo
//! qualquer no papel do filho e uma thread do teste falando o protocolo pelo
//! socketpair.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;

const TAILNET_TAGS: &str = "ts_omit_logtail,ts_omit_peerapiserver,ts_omit_debug,ts_omit_c2n,ts_omit_netlog,ts_omit_serve,ts_omit_webclient,ts_omit_ssh,ts_omit_taildrop,ts_omit_drive,ts_omit_relayserver,ts_omit_portlist,ts_omit_capture";

fn build() -> Result<(PathBuf, [u8; 32]), String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tailnet");
    let out = std::env::temp_dir().join(format!("tyba-tailnet-test-{}", std::process::id()));
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let bin = out.join(helper::BINARY);
    let status = std::process::Command::new("go")
        .current_dir(&src)
        .env("CGO_ENABLED", "0")
        .args(["build", "-trimpath", "-tags", TAILNET_TAGS, "-o"])
        .arg(&bin)
        .arg(".")
        .status()
        .map_err(|e| format!("go: {e}"))?;
    if !status.success() {
        return Err(format!("go build: {status}"));
    }
    let sha: [u8; 32] = Sha256::digest(std::fs::read(&bin).map_err(|e| e.to_string())?).into();
    Ok((bin, sha))
}

/// `(binário, sha256)`, compilado uma vez por processo de teste.
fn built() -> Option<&'static (PathBuf, [u8; 32])> {
    static BIN: OnceLock<Option<(PathBuf, [u8; 32])>> = OnceLock::new();
    BIN.get_or_init(|| match build() {
        Ok(b) => Some(b),
        Err(e) if std::env::var("TYBA_REQUIRE_TAILNET_HELPER").as_deref() == Ok("1") => {
            panic!("TYBA_REQUIRE_TAILNET_HELPER=1 e o tyba-tailnet não compilou: {e}")
        }
        Err(e) => {
            eprintln!("tyba-tailnet real pulado ({e})");
            None
        }
    })
    .as_ref()
}

pub(super) fn private_base() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

#[test]
fn real_helper_hello_status_and_clean_stop() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let s = Session::open(Some(bin), Some(*sha), base.path(), &|_| {}, None).expect("hello");
    // Sem `up` não há nó: o auxiliar responde e o canal segue.
    assert_eq!(s.status().unwrap_err(), "not_up");
    assert_eq!(s.login_url_raw().unwrap_err(), "not_up");
    assert!(s.closed().is_none());
    // EOF no canal: o auxiliar sai sozinho com 0.
    assert_eq!(s.stop(), Some(0));
    // A pasta do nó ficou 0700 e só com a trava (sem `up`, nada gravado).
    let node = base.path().join("tailnet/node");
    assert_eq!(
        std::fs::metadata(&node).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let names: Vec<_> = std::fs::read_dir(&node)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![statedir::LOCK_FILE]);
}

#[test]
fn real_helper_refuses_ts_env_and_child_end_is_closed() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let dir = statedir::prepare(base.path()).unwrap();
    let bin = &helper::verify(bin, Some(*sha)).unwrap();
    let (h, mut stream) =
        helper::spawn_with(bin, dir.path(), &[("TS_AUTHKEY", "tskey-synthetic")], true).unwrap();
    // Se a ponta do filho ficasse aberta no core, este read nunca veria EOF.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut buf = [0u8; 1];
    assert_eq!(stream.read(&mut buf).unwrap(), 0);
    assert_eq!(h.stop(Duration::from_secs(5)), Some(6));
    // Pelo caminho do `Session`, o motivo vira `ts_env`.
    let (h, stream) =
        helper::spawn_with(bin, dir.path(), &[("TS_AUTHKEY", "tskey-synthetic")], true).unwrap();
    assert_eq!(
        Session::attach(h, stream, dir, &|_| {}, None)
            .err()
            .as_deref(),
        Some("ts_env")
    );
}

#[test]
fn real_helper_is_killed_with_its_group() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let s = Session::open(Some(bin), Some(*sha), base.path(), &|_| {}, None).unwrap();
    let pid = s.pid().expect("vivo");
    // SAFETY: só consulta.
    assert_eq!(unsafe { libc::getpgid(pid) }, pid, "grupo próprio");
    s.stop();
    // SAFETY: só consulta.
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "o auxiliar sobreviveu ao stop");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn wrong_hash_or_missing_binary_never_executes() {
    let base = private_base();
    let d = private_base();
    let fake = d.path().join(helper::BINARY);
    // Executaria e deixaria rastro, se chegasse a rodar.
    let marker = d.path().join("ran");
    std::fs::write(&fake, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = Session::open(Some(&fake), Some([7; 32]), base.path(), &|_| {}, None).err();
    assert_eq!(err.as_deref(), Some("integrity"));
    let err = Session::open(Some(&fake), None, base.path(), &|_| {}, None).err();
    assert_eq!(err.as_deref(), Some("no_hash"));
    let err = Session::open(
        Some(&d.path().join("nope")),
        Some([7; 32]),
        base.path(),
        &|_| {},
        None,
    )
    .err();
    assert_eq!(err.as_deref(), Some("missing"));
    assert!(!marker.exists());
    // E a pasta do nó nem foi criada.
    assert!(!base.path().join("tailnet").exists());
}

fn wait_for(node: &Node, pred: impl Fn(&NodeState) -> bool) -> NodeState {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let st = node.state();
        if pred(&st) || Instant::now() > deadline {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn flag_off_never_starts_anything() {
    let base = private_base();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let node = Node::start(
        Options {
            enabled: false,
            base: base.path().to_path_buf(),
            hostname: random_hostname(),
            incoming: None,
        },
        move |s| log.lock().unwrap().push(s.clone()),
    );
    assert_eq!(node.state(), NodeState::Off);
    drop(node);
    assert!(seen.lock().unwrap().is_empty());
    assert!(!base.path().join("tailnet").exists());
    assert!(!enabled(None));
    assert!(!enabled(Some("false")));
    assert!(!enabled(Some("1")));
    assert!(enabled(Some("true")));
}

#[test]
fn flag_on_without_bundled_binary_fails_missing_and_stop_turns_off() {
    // Em teste, ao lado do executável (target/.../deps) não há `tyba-tailnet`.
    let base = private_base();
    let node = Node::start(
        Options {
            enabled: true,
            base: base.path().to_path_buf(),
            hostname: random_hostname(),
            incoming: None,
        },
        |_| {},
    );
    let st = wait_for(&node, |s| matches!(s, NodeState::Failed { .. }));
    assert_eq!(st, NodeState::failed("missing"));
    node.stop();
    assert_eq!(node.state(), NodeState::Off);
}

#[test]
fn random_hostname_is_a_short_label() {
    let h = random_hostname();
    assert_eq!(h.len(), 11);
    assert!(h.starts_with("tyba-"));
    assert!(h[5..]
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
}

/// `up` contata o coordenador (rede) e grava a chave da máquina na pasta
/// temporária, mas **não** faz login: para em `NeedsLogin` com a URL, que
/// passa pela validação. Nenhum nó entra no tailnet.
#[test]
#[ignore = "rede: o `up` contata login.tailscale.com"]
fn real_helper_up_reaches_needs_login_with_valid_url() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let s = Session::open(Some(bin), Some(*sha), base.path(), &|_| {}, None).unwrap();
    s.up(&random_hostname()).unwrap();
    let mut tracker = state::Tracker::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    let url = loop {
        let st = s.status().unwrap();
        let raw = if st.state == "NeedsLogin" {
            Some(s.login_url_raw().unwrap())
        } else {
            None
        };
        let step = tracker.step(&st, raw.as_deref());
        if step.request_login {
            s.login().unwrap();
        }
        if let NodeState::NeedsLogin { url: Some(u) } = step.state {
            break u;
        }
        assert!(Instant::now() < deadline, "sem URL: {:?}", step.state);
        std::thread::sleep(Duration::from_millis(500));
    };
    assert!(url.starts_with("https://login.tailscale.com/"));
    assert_eq!(s.stop(), Some(0));
}

// --- ciclo do nó contra um auxiliar falso ---

/// O que o roteiro do auxiliar falso faz com um pedido.
pub(super) enum Reply {
    /// Responde com este corpo (o `id` do pedido é posto aqui).
    Send(Value),
    /// Não responde (um `up` lento).
    Silent,
    /// Fecha o canal e sai (o processo sai com o código do falso).
    Hangup,
}

pub(super) fn ok(v: Value) -> Reply {
    let mut v = v;
    v["ok"] = json!(true);
    Reply::Send(v)
}

pub(super) fn err(code: &str) -> Reply {
    Reply::Send(json!({"ok": false, "error": code}))
}

fn running() -> Reply {
    ok(json!({"status": {"state": "Running", "self": {
        "login": "owner@example.com", "user_id": 7, "stable_node_id": "nSynth1",
        "dns_name": "tyba-abc123.example.ts.net.", "ips": ["100.64.0.1"],
        "key_expiry": null
    }}}))
}

/// `hello` e `up` respondidos; o resto vai para `rest`.
fn script(
    mut rest: impl FnMut(&str) -> Reply + Send + 'static,
) -> impl FnMut(&Value) -> Reply + Send + 'static {
    move |req| match req["op"].as_str().unwrap_or("") {
        "hello" => ok(json!({"proto": proto::PROTO_VERSION})),
        "up" => ok(json!({})),
        op => rest(op),
    }
}

/// O auxiliar falso: o processo é um `cat` em grupo próprio, preso a um pipe
/// que a thread do roteiro segura; quando o roteiro acaba (EOF do core ou
/// `Hangup`) o pipe fecha e o processo sai com `code`. O pid sai por `pid`.
fn fake(
    base: PathBuf,
    code: i32,
    script: impl FnMut(&Value) -> Reply + Send + 'static,
    pid: mpsc::Sender<i32>,
) -> Opener {
    fake_with(base, code, script, pid, None)
}

/// [`fake`] com um portão (`incoming`): o nó escuta em `Running`.
pub(super) fn fake_with(
    base: PathBuf,
    code: i32,
    mut script: impl FnMut(&Value) -> Reply + Send + 'static,
    pid: mpsc::Sender<i32>,
    incoming: Option<Incoming>,
) -> Opener {
    Box::new(move |register| {
        let dir = statedir::prepare(&base)?;
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("cat >/dev/null; exit {code}")])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let _ = pid.send(child.id() as i32);
        let stdin = child.stdin.take().unwrap();
        let (core, mut side) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let _stdin = stdin;
            loop {
                let mut len = [0u8; 4];
                if side.read_exact(&mut len).is_err() {
                    return;
                }
                let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
                if side.read_exact(&mut body).is_err() {
                    return;
                }
                let req: Value = serde_json::from_slice(&body).unwrap();
                match script(&req) {
                    Reply::Send(mut v) => {
                        v["id"] = req["id"].clone();
                        let out = serde_json::to_vec(&v).unwrap();
                        let mut frame = (out.len() as u32).to_be_bytes().to_vec();
                        frame.extend(out);
                        if side.write_all(&frame).is_err() {
                            return;
                        }
                    }
                    Reply::Silent => {}
                    Reply::Hangup => return,
                }
            }
        });
        Session::attach(
            helper::Helper::from_child(child),
            core,
            dir,
            register,
            incoming,
        )
    })
}

pub(super) const FAST: Duration = Duration::from_millis(20);

fn on(base: &Path) -> Options {
    Options {
        enabled: true,
        base: base.to_path_buf(),
        hostname: random_hostname(),
        incoming: None,
    }
}

type Seen = Arc<Mutex<Vec<NodeState>>>;

fn recorder() -> (Seen, impl Fn(&NodeState) + Send + Sync + 'static) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    (seen, move |s: &NodeState| {
        log.lock().unwrap().push(s.clone())
    })
}

fn gone(pid: i32) -> bool {
    // SAFETY: só pergunta se o pid existe.
    unsafe { libc::kill(pid, 0) != 0 }
}

fn wait_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gone(pid) {
        assert!(Instant::now() < deadline, "o auxiliar sobreviveu");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn stop_interrupts_a_slow_up_at_once() {
    let base = private_base();
    let (pid_tx, pid_rx) = mpsc::channel();
    let (up_tx, up_rx) = mpsc::channel();
    let s = move |req: &Value| match req["op"].as_str().unwrap() {
        "hello" => ok(json!({"proto": proto::PROTO_VERSION})),
        _ => {
            let _ = up_tx.send(());
            Reply::Silent
        }
    };
    let (seen, log) = recorder();
    let node = Node::start_with(
        on(base.path()),
        log,
        fake(base.path().into(), 0, s, pid_tx),
        FAST,
    );
    up_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("up chegou");
    let pid = pid_rx.recv().unwrap();
    let t = Instant::now();
    node.stop();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert_eq!(node.state(), NodeState::Off);
    assert!(gone(pid));
    let seen = seen.lock().unwrap();
    assert!(
        !seen.iter().any(|s| matches!(s, NodeState::Failed { .. })),
        "parar não é falhar: {seen:?}"
    );
}

/// "Sair do tailnet" (T7): o `logout` vai ao auxiliar, que sai sozinho
/// (aqui fechando o canal no meio): o nó fica `Off`, o auxiliar some e a
/// saída não vira `Failed`.
#[test]
fn logout_reaches_the_helper_and_its_exit_is_not_a_failure() {
    let base = private_base();
    let (pid_tx, pid_rx) = mpsc::channel();
    let (seen, log) = recorder();
    let s = script(|op| match op {
        "logout" => Reply::Hangup,
        _ => running(),
    });
    let node = Node::start_with(
        on(base.path()),
        log,
        fake(base.path().into(), 0, s, pid_tx),
        FAST,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while node.me().is_none() {
        assert!(Instant::now() < deadline, "Running");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = pid_rx.recv().unwrap();
    assert_eq!(node.logout().unwrap_err(), "closed");
    assert_eq!(node.state(), NodeState::Off);
    wait_gone(pid);
    let seen = seen.lock().unwrap();
    assert!(
        !seen.iter().any(|s| matches!(s, NodeState::Failed { .. })),
        "sair não é cair: {seen:?}"
    );
}

/// Gate do T7a: com o coordenador lento, o `Logout` espera, e a sondagem
/// de estado não pode derrubar o auxiliar no meio dele. Aqui o `logout`
/// nunca responde e todo `status` depois dele falharia: o auxiliar segue
/// vivo, nenhum `status` sai durante o `Logout`, e o `stop` encerra.
#[test]
fn a_slow_logout_is_not_killed_by_the_status_poll() {
    let base = private_base();
    let (pid_tx, pid_rx) = mpsc::channel();
    let (logout_tx, logout_rx) = mpsc::channel();
    let after = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let polled = after.clone();
    let mut out = false;
    let s = script(move |op| match op {
        "logout" => {
            out = true;
            let _ = logout_tx.send(());
            Reply::Silent
        }
        _ if out => {
            polled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            err("status_failed")
        }
        _ => running(),
    });
    let node = Arc::new(Node::start_with(
        on(base.path()),
        |_| {},
        fake(base.path().into(), 0, s, pid_tx),
        FAST,
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while node.me().is_none() {
        assert!(Instant::now() < deadline, "Running");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = pid_rx.recv().unwrap();
    let n = node.clone();
    let out = std::thread::spawn(move || n.logout());
    logout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("o logout chegou ao auxiliar");
    // Antes da correção, 4 `status_failed` (20 ms cada) derrubavam o
    // auxiliar em bem menos que isso.
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !gone(pid),
        "a sondagem derrubou o auxiliar no meio do Logout"
    );
    assert!(!out.is_finished(), "o Logout ainda espera o coordenador");
    assert_eq!(
        after.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nenhuma sondagem durante o Logout"
    );
    node.stop();
    assert_eq!(out.join().unwrap().unwrap_err(), "closed");
    wait_gone(pid);
}

#[test]
fn panic_in_on_change_does_not_leave_the_helper_alive() {
    let base = private_base();
    let (pid_tx, pid_rx) = mpsc::channel();
    let node = Node::start_with(
        on(base.path()),
        |s: &NodeState| {
            if matches!(s, NodeState::Running { .. }) {
                panic!("on_change estourou (de propósito)");
            }
        },
        fake(base.path().into(), 0, script(|_| running()), pid_tx),
        FAST,
    );
    let pid = pid_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    wait_gone(pid);
    drop(node);
}

/// Com portão, o nó escuta a porta do portão uma vez, ao chegar a
/// `Running`; sem portão, nada escuta. O `dial` só sai em `Running`.
#[test]
fn with_a_gate_the_node_listens_once_and_dials_only_when_running() {
    let off = Node::start(
        Options {
            enabled: false,
            base: private_base().path().to_path_buf(),
            hostname: random_hostname(),
            incoming: None,
        },
        |_| {},
    );
    assert_eq!(off.dial("x", 1).unwrap_err(), "not_running");

    for serving in [true, false] {
        let base = private_base();
        let (pid_tx, _p) = mpsc::channel();
        let (port_tx, port_rx) = mpsc::channel();
        let s = move |req: &Value| match req["op"].as_str().unwrap_or("") {
            "hello" => ok(json!({"proto": proto::PROTO_VERSION})),
            "up" => ok(json!({})),
            "listen" => {
                let _ = port_tx.send(req["port"].as_u64());
                ok(json!({}))
            }
            "dial" => err("dial_failed"),
            _ => running(),
        };
        let incoming: Option<Incoming> =
            serving.then(|| Arc::new(|_: PeerInfo, fd: std::os::fd::OwnedFd| drop(fd)) as Incoming);
        let node = Node::start_with(
            on(base.path()),
            |_| {},
            fake_with(base.path().into(), 0, s, pid_tx, incoming),
            FAST,
        );
        wait_for(&node, |s| matches!(s, NodeState::Running { .. }));
        // Várias leituras de estado depois.
        std::thread::sleep(FAST * 10);
        let ports: Vec<_> = port_rx.try_iter().collect();
        if serving {
            assert_eq!(ports, vec![Some(u64::from(GATE_PORT))]);
        } else {
            assert!(ports.is_empty(), "{ports:?}");
        }
        assert_eq!(node.dial("tyba-x", GATE_PORT).unwrap_err(), "dial_failed");
        assert!(node.me().is_some());
    }
}

#[test]
fn second_node_on_the_same_dir_is_busy() {
    let base = private_base();
    let (pid_tx, _p) = mpsc::channel();
    let first = Node::start_with(
        on(base.path()),
        |_| {},
        fake(base.path().into(), 0, script(|_| running()), pid_tx.clone()),
        FAST,
    );
    wait_for(&first, |s| matches!(s, NodeState::Running { .. }));
    let second = Node::start_with(
        on(base.path()),
        |_| {},
        fake(base.path().into(), 0, script(|_| running()), pid_tx),
        FAST,
    );
    assert_eq!(
        wait_for(&second, |s| matches!(s, NodeState::Failed { .. })),
        NodeState::failed("busy")
    );
    assert!(matches!(first.state(), NodeState::Running { .. }));
}

#[test]
fn isolated_status_failed_is_retried_then_fails_when_it_persists() {
    let base = private_base();
    let (pid_tx, _p) = mpsc::channel();
    let mut n = 0;
    let (seen, log) = recorder();
    let node = Node::start_with(
        on(base.path()),
        log,
        fake(
            base.path().into(),
            0,
            script(move |_| {
                n += 1;
                if n <= 3 {
                    err("status_failed")
                } else {
                    running()
                }
            }),
            pid_tx.clone(),
        ),
        FAST,
    );
    assert!(matches!(
        wait_for(&node, |s| matches!(s, NodeState::Running { .. })),
        NodeState::Running { .. }
    ));
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|s| matches!(s, NodeState::Failed { .. })));
    drop(node);

    let base = private_base();
    let node = Node::start_with(
        on(base.path()),
        |_| {},
        fake(
            base.path().into(),
            0,
            script(|_| err("status_failed")),
            pid_tx,
        ),
        FAST,
    );
    assert_eq!(
        wait_for(&node, |s| matches!(s, NodeState::Failed { .. })),
        NodeState::failed("status:status_failed")
    );
}

#[test]
fn login_answered_not_needs_login_is_not_an_error() {
    let base = private_base();
    let (pid_tx, _p) = mpsc::channel();
    let logins = Arc::new(Mutex::new(0));
    let l = logins.clone();
    let mut polls = 0;
    let (seen, log) = recorder();
    let node = Node::start_with(
        on(base.path()),
        log,
        fake(
            base.path().into(),
            0,
            script(move |op| match op {
                "status" => {
                    polls += 1;
                    // Running → NeedsLogin (chave venceu) → Running de novo.
                    if polls == 2 {
                        ok(json!({"status": {"state": "NeedsLogin"}}))
                    } else {
                        running()
                    }
                }
                "login-url" => ok(json!({"url": ""})),
                "login" => {
                    *l.lock().unwrap() += 1;
                    err("not_needs_login")
                }
                _ => err("unknown_op"),
            }),
            pid_tx,
        ),
        FAST,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while *logins.lock().unwrap() == 0 {
        assert!(Instant::now() < deadline, "login não foi pedido");
        std::thread::sleep(FAST);
    }
    assert!(matches!(
        wait_for(&node, |s| matches!(s, NodeState::Running { .. })),
        NodeState::Running { .. }
    ));
    std::thread::sleep(FAST * 5);
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| matches!(s, NodeState::Failed { .. })),
        "{:?}",
        seen.lock().unwrap()
    );
}

#[test]
fn exit_code_after_hello_is_not_a_startup_reason() {
    let base = private_base();
    let (pid_tx, _p) = mpsc::channel();
    // Código 2 depois do `hello` é o panic do Go, não "usage".
    let node = Node::start_with(
        on(base.path()),
        |_| {},
        fake(base.path().into(), 2, script(|_| Reply::Hangup), pid_tx),
        FAST,
    );
    assert_eq!(
        wait_for(&node, |s| matches!(s, NodeState::Failed { .. })),
        NodeState::failed("exited:2")
    );
}

#[test]
fn wrong_version_fails_as_version() {
    for hello in [
        json!({"ok": true, "proto": proto::PROTO_VERSION + 1}),
        json!({"ok": false, "error": "unsupported_version", "proto": proto::PROTO_VERSION + 1}),
    ] {
        let base = private_base();
        let (pid_tx, _p) = mpsc::channel();
        let s = move |_: &Value| {
            let h = hello.clone();
            Reply::Send(h)
        };
        // O auxiliar de verdade sai com 1 (`protocol`) depois disso.
        let node = Node::start_with(
            on(base.path()),
            |_| {},
            fake(base.path().into(), 1, s, pid_tx),
            FAST,
        );
        assert_eq!(
            wait_for(&node, |s| matches!(s, NodeState::Failed { .. })),
            NodeState::failed("version")
        );
    }
}

#[test]
fn needs_machine_auth_shows_as_needs_approval() {
    let base = private_base();
    let (pid_tx, _p) = mpsc::channel();
    let node = Node::start_with(
        on(base.path()),
        |_| {},
        fake(
            base.path().into(),
            0,
            script(|_| ok(json!({"status": {"state": "NeedsMachineAuth"}}))),
            pid_tx,
        ),
        FAST,
    );
    assert_eq!(
        wait_for(&node, |s| *s == NodeState::NeedsApproval),
        NodeState::NeedsApproval
    );
}

#[test]
fn reasons_after_the_fact() {
    use session::reason;
    assert_eq!(reason(Some("recv"), Some(1), true, "x"), "recv");
    assert_eq!(reason(Some("ctrunc"), None, true, "x"), "protocol:ctrunc");
    assert_eq!(reason(None, Some(2), true, "x"), "exited:2");
    assert_eq!(reason(None, Some(2), false, "x"), "usage");
    assert_eq!(
        reason(None, Some(0), true, "status:closed"),
        "status:closed"
    );
    assert_eq!(reason(None, None, true, "status:closed"), "status:closed");
}

/// O prazo do `dial` no core é maior que o do auxiliar inteiro (status +
/// dial + WhoIs)
/// com folga: quem faz o trabalho desiste primeiro (T8). Lê as constantes do
/// Go, para os dois lados não se desalinharem de novo.
#[test]
fn dial_deadline_outlasts_the_helper() {
    let src =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tailnet/server.go"))
            .unwrap();
    let secs = |name: &str| -> u64 {
        let line = src
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with(name) && l.contains("* time.Second"))
            .unwrap_or_else(|| panic!("{name} em server.go"));
        let n = line.split('=').nth(1).unwrap().split('*').next().unwrap();
        n.trim().parse().unwrap()
    };
    // O `case "dial"` faz o `Status` (statusTimeout) antes da vaga, depois o
    // dial e o WhoIs.
    let helper =
        Duration::from_secs(secs("statusTimeout") + secs("dialTimeout") + secs("whoisTimeout"));
    assert!(
        DIAL_TIMEOUT >= helper + Duration::from_secs(5),
        "core {DIAL_TIMEOUT:?} × auxiliar {helper:?}"
    );
}
