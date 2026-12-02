//! `tyba-ptyd _remote ensure` de ponta a ponta: o binário de verdade, numa
//! pasta temporária (`--socket`), nunca na pasta do TYBA do dono.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::PathBuf;
use std::process::Command;

use tyba_ptyd::protocol::PROTOCOL_VERSION;

/// A pasta do teste. Curta (o `sun_path` tem ~104 bytes) e sob o
/// `temp_dir()`. Ao sair, mata os daemons que subiram e apaga a pasta.
struct Sandbox {
    dir: PathBuf,
    pids: Vec<i32>,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = std::env::temp_dir().join(format!(
            "tpe-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        Sandbox {
            dir,
            pids: Vec::new(),
        }
    }

    fn socket(&self) -> PathBuf {
        tyba_ptyd::paths::daemon_socket(&self.dir)
    }

    fn ensure(&mut self) -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
            .args(["_remote", "ensure", "--socket"])
            .arg(self.socket())
            .output()
            .expect("roda o tyba-ptyd");
        assert!(
            out.status.success(),
            "ensure falhou: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "uma linha só: {stdout:?}");
        let line: serde_json::Value = serde_json::from_str(stdout.trim_end()).unwrap();
        let pid = line["pid"].as_u64().expect("pid numérico") as i32;
        if !self.pids.contains(&pid) {
            self.pids.push(pid);
        }
        line
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for pid in &self.pids {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn keys(line: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = line
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    keys
}

#[test]
fn ensure_starts_a_daemon_that_answers_hello_and_reuses_it() {
    let mut sandbox = Sandbox::new();
    let socket = sandbox.socket();

    let first = sandbox.ensure();
    assert_eq!(keys(&first), ["app", "pid", "socket", "v"]);
    assert_eq!(first["socket"], socket.to_str().unwrap());
    assert_eq!(first["v"], PROTOCOL_VERSION);
    assert_eq!(first["app"], tyba_ptyd::VERSION);
    let pid = first["pid"].as_u64().unwrap() as u32;
    assert_ne!(pid, std::process::id());
    assert_eq!(
        tyba_ptyd::remote::hello(&socket).expect("o daemon responde"),
        pid
    );

    let second = sandbox.ensure();
    assert_eq!(second, first, "a segunda chamada usa o mesmo daemon");
}

#[test]
fn ensure_fails_with_a_short_message_when_the_daemon_cannot_start() {
    // A pasta do socket é um arquivo: o daemon não publica, e o `ensure`
    // desiste com código diferente de zero e uma linha no stderr.
    let sandbox = Sandbox::new();
    std::fs::write(&sandbox.dir, b"").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
        .args(["_remote", "ensure", "--socket"])
        .arg(sandbox.socket())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("tyba-ptyd: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let _ = std::fs::remove_file(&sandbox.dir);
}

#[test]
fn unknown_arguments_print_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
        .arg("_remote")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
