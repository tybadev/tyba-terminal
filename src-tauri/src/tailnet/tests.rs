//! Integração com o `tyba-tailnet` de verdade, compilado aqui com as mesmas
//! tags do CI (`TAILNET_TAGS` em `.github/workflows/gates.yml`). Sem `go` no
//! PATH (o job de Rust do CI não tem), os testes que precisam do binário
//! avisam e saem sem rodar. Nada aqui usa rede nem login, menos o
//! `#[ignore]` do fim.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::*;

const TAILNET_TAGS: &str = "ts_omit_logtail,ts_omit_peerapiserver,ts_omit_debug,ts_omit_c2n,ts_omit_netlog,ts_omit_serve,ts_omit_webclient,ts_omit_ssh,ts_omit_taildrop,ts_omit_drive,ts_omit_relayserver,ts_omit_portlist,ts_omit_capture";

/// `(binário, sha256)`, compilado uma vez por processo de teste.
fn built() -> Option<&'static (PathBuf, [u8; 32])> {
    static BIN: OnceLock<Option<(PathBuf, [u8; 32])>> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tailnet");
        let out = std::env::temp_dir().join(format!("tyba-tailnet-test-{}", std::process::id()));
        std::fs::create_dir_all(&out).ok()?;
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700)).ok()?;
        let bin = out.join(helper::BINARY);
        let status = std::process::Command::new("go")
            .current_dir(&src)
            .env("CGO_ENABLED", "0")
            .args(["build", "-trimpath", "-tags", TAILNET_TAGS, "-o"])
            .arg(&bin)
            .arg(".")
            .status();
        match status {
            Ok(s) if s.success() => {}
            _ => {
                eprintln!("sem `go` (ou o build falhou): teste do tyba-tailnet real pulado");
                return None;
            }
        }
        let sha: [u8; 32] = Sha256::digest(std::fs::read(&bin).ok()?).into();
        Some((bin, sha))
    })
    .as_ref()
}

fn private_base() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

#[test]
fn real_helper_hello_status_and_clean_stop() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let s = Session::open(Some(bin), Some(*sha), base.path()).expect("hello");
    // Sem `up` não há nó: o auxiliar responde e o canal segue.
    assert_eq!(s.status().unwrap_err(), "not_up");
    assert_eq!(s.login_url_raw().unwrap_err(), "not_up");
    assert!(s.closed().is_none());
    // EOF no canal: o auxiliar sai sozinho com 0.
    assert_eq!(s.stop(), Some(0));
    // A pasta do nó ficou 0700 e vazia (sem `up`, nada gravado).
    let node = base.path().join("tailnet/node");
    assert_eq!(
        std::fs::metadata(&node).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(std::fs::read_dir(&node).unwrap().count(), 0);
}

#[test]
fn real_helper_refuses_ts_env_and_child_end_is_closed() {
    let Some((bin, _)) = built() else { return };
    let base = private_base();
    let dir = statedir::prepare(base.path()).unwrap();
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
        Session::attach(h, stream, dir).err().as_deref(),
        Some("ts_env")
    );
}

#[test]
fn real_helper_is_killed_with_its_group() {
    let Some((bin, sha)) = built() else { return };
    let base = private_base();
    let s = Session::open(Some(bin), Some(*sha), base.path()).unwrap();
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
    let err = Session::open(Some(&fake), Some([7; 32]), base.path()).err();
    assert_eq!(err.as_deref(), Some("integrity"));
    let err = Session::open(Some(&fake), None, base.path()).err();
    assert_eq!(err.as_deref(), Some("no_hash"));
    let err = Session::open(Some(&d.path().join("nope")), Some([7; 32]), base.path()).err();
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
    let s = Session::open(Some(bin), Some(*sha), base.path()).unwrap();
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
