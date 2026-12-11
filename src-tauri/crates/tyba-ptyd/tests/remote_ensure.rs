//! `tyba-ptyd _remote ensure` de ponta a ponta: o binário de verdade, numa
//! pasta temporária (`--socket`), nunca na pasta do TYBA do dono.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tyba_ptyd::protocol::PROTOCOL_VERSION;

/// A pasta do teste, privada (0700) como o `--socket` exige. Curta (o
/// `sun_path` tem ~104 bytes) e sob o `temp_dir()`. Ao sair, mata os
/// daemons que subiram e apaga a pasta.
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
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Sandbox {
            dir,
            pids: Vec::new(),
        }
    }

    /// O `ensure` da biblioteca, com o binário de verdade como daemon.
    fn ensure_lib(
        &mut self,
        socket: &Path,
        desktop: Option<&Path>,
    ) -> Result<tyba_ptyd::remote::Ensured, String> {
        let ensured = tyba_ptyd::remote::ensure(socket, desktop, false, &exe())?;
        if !self.pids.contains(&(ensured.pid as i32)) {
            self.pids.push(ensured.pid as i32);
        }
        Ok(ensured)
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

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tyba-ptyd"))
}

fn ensure_cli(socket: &Path) -> std::process::Output {
    Command::new(exe())
        .args(["_remote", "ensure", "--socket"])
        .arg(socket)
        .output()
        .unwrap()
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
    // A conta de lá (R2, decisão 9) vai junto quando o passwd se lê.
    assert_eq!(
        keys(&first),
        [
            "app",
            "home",
            "login_home",
            "pid",
            "shell",
            "socket",
            "user",
            "v"
        ]
    );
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
fn ensure_refuses_a_socket_dir_that_is_a_file() {
    // A pasta do socket é um arquivo: recusado antes de subir o daemon,
    // código diferente de zero e uma linha no stderr.
    let sandbox = Sandbox::new();
    std::fs::remove_dir(&sandbox.dir).unwrap();
    std::fs::write(&sandbox.dir, b"").unwrap();
    let out = ensure_cli(&sandbox.socket());
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("tyba-ptyd: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let _ = std::fs::remove_file(&sandbox.dir);
}

/// O daemon morre subindo (a trava é uma pasta): o `ensure` não espera os
/// 5 s inteiros e diz o motivo que o daemon escreveu.
#[test]
fn ensure_reports_why_the_daemon_died_without_waiting_the_timeout() {
    let sandbox = Sandbox::new();
    std::fs::create_dir(sandbox.socket().with_extension("lock")).unwrap();
    let started = Instant::now();
    let out = ensure_cli(&sandbox.socket());
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("o daemon não subiu"), "{stderr}");
    assert!(stderr.contains("tyba _daemon:"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

#[test]
fn relative_socket_is_refused() {
    let out = ensure_cli(Path::new("rel/daemon.sock"));
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("absoluto"), "{stderr}");
}

/// `--socket` numa pasta aberta: recusado, e a pasta NÃO é apertada.
#[test]
fn socket_in_a_dir_open_to_others_is_refused_without_chmod() {
    let sandbox = Sandbox::new();
    std::fs::set_permissions(&sandbox.dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = ensure_cli(&sandbox.socket());
    assert_eq!(out.status.code(), Some(2));
    let mode = std::fs::metadata(&sandbox.dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    assert!(!sandbox.socket().exists());
}

/// Um symlink no lugar do socket, apontando para um daemon vivo do mesmo
/// usuário (o `hello` passaria): recusado.
#[test]
fn symlink_to_a_live_daemon_is_refused() {
    let mut live = Sandbox::new();
    let target = live.socket();
    live.ensure_lib(&target, None)
        .expect("o daemon de verdade sobe");

    let mut trap = Sandbox::new();
    let socket = trap.socket();
    std::os::unix::fs::symlink(&target, &socket).unwrap();
    let err = trap.ensure_lib(&socket, None).unwrap_err();
    assert!(err.contains("não é um socket"), "{err}");
}

/// Um daemon vivo numa pasta que ficou aberta (0777): recusado, e a
/// conferência não aperta a pasta.
#[test]
fn live_daemon_in_a_dir_open_to_others_is_refused() {
    let mut sandbox = Sandbox::new();
    let socket = sandbox.socket();
    sandbox.ensure_lib(&socket, None).expect("o daemon sobe");
    std::fs::set_permissions(&sandbox.dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let err = sandbox.ensure_lib(&socket, None).unwrap_err();
    assert!(err.contains("acessível a outros usuários"), "{err}");
    let mode = std::fs::metadata(&sandbox.dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o777);
}

/// Linux sem linger: o daemon do TYBA de mesa vivo é usado, e nada sobe
/// na pasta da `/tmp`. Sem ele (ou com ele recusado), sobe na `/tmp`.
#[test]
fn ensure_reuses_a_live_desktop_daemon_before_starting_one() {
    let mut desktop = Sandbox::new();
    let desktop_socket = desktop.socket();
    let first = desktop.ensure_lib(&desktop_socket, None).unwrap();

    let mut fallback = Sandbox::new();
    let socket = fallback.socket();
    let reused = fallback.ensure_lib(&socket, Some(&desktop_socket)).unwrap();
    assert_eq!(reused, first);
    assert_eq!(reused.also, None, "nada vivo na /tmp");
    assert!(
        std::fs::symlink_metadata(&socket).is_err(),
        "nada subiu na /tmp"
    );

    // Pasta de mesa aberta: ignorada, e o daemon sobe no lugar de sempre.
    std::fs::set_permissions(&desktop.dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let started = fallback.ensure_lib(&socket, Some(&desktop_socket)).unwrap();
    assert_eq!(started.socket, socket.to_str().unwrap());
    assert_ne!(started.pid, first.pid);
}

/// O de mesa e o do remoto vivos ao mesmo tempo: o `ensure` devolve o de
/// mesa e diz do outro em `also` (o "Remover" encerra os dois).
#[test]
fn ensure_reports_the_remote_daemon_alive_beside_the_desktop_one() {
    let mut desktop = Sandbox::new();
    let desktop_socket = desktop.socket();
    let first = desktop.ensure_lib(&desktop_socket, None).unwrap();
    let mut remote = Sandbox::new();
    let socket = remote.socket();
    let own = remote.ensure_lib(&socket, None).unwrap();
    assert_ne!(own.pid, first.pid);

    let got = remote.ensure_lib(&socket, Some(&desktop_socket)).unwrap();
    assert_eq!(got.socket, desktop_socket.to_str().unwrap());
    assert_eq!(got.also.as_deref(), socket.to_str());

    // Pasta do remoto aberta: não passa pela conferência, não vai junto.
    std::fs::set_permissions(&remote.dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let got = remote.ensure_lib(&socket, Some(&desktop_socket)).unwrap();
    assert_eq!(got.also, None);
}

#[test]
fn unknown_arguments_print_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
        .arg("_remote")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

/// `_remote bridge --socket <s>` com stdin/stdout em pipe, como o `ssh`
/// deixa o exec.
fn bridge_cli(socket: &Path) -> std::process::Child {
    Command::new(exe())
        .args(["_remote", "bridge", "--socket"])
        .arg(socket)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// A ponte que saiu com erro: código, stdout vazio e o motivo.
fn bridge_refused(socket: &Path) -> (Option<i32>, String) {
    let out = bridge_cli(socket).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A ponte até um daemon de verdade: `hello` e `list` pelo stdin/stdout, e
/// o fim do stdin encerra a ponte com código 0.
#[test]
fn bridge_talks_to_a_real_daemon_over_stdio() {
    use tyba_ptyd::protocol::{read_frame, write_frame, Frame, Reply, Request};

    let mut sandbox = Sandbox::new();
    let socket = sandbox.socket();
    let ensured = sandbox.ensure_lib(&socket, None).expect("o daemon sobe");

    let mut child = bridge_cli(&socket);
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    write_frame(
        &mut stdin,
        &Frame::new(Request::Hello {
            v: PROTOCOL_VERSION,
        }),
    )
    .unwrap();
    match read_frame::<Reply>(&mut stdout).unwrap().unwrap().header {
        Reply::HelloOk { v, pid } => {
            assert_eq!(v, PROTOCOL_VERSION);
            assert_eq!(pid, ensured.pid);
        }
        other => panic!("{other:?}"),
    }
    write_frame(&mut stdin, &Frame::new(Request::List { seq: 7 })).unwrap();
    match read_frame::<Reply>(&mut stdout).unwrap().unwrap().header {
        Reply::Ptys { seq: 7, ptys } => assert!(ptys.is_empty()),
        other => panic!("{other:?}"),
    }

    drop(stdin);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a ponte não saiu com o fim do stdin"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status}");
}

/// Symlink no lugar do socket, apontando para um daemon vivo do mesmo
/// usuário: a ponte recusa sem conectar.
#[test]
fn bridge_refuses_a_symlink_to_a_live_daemon() {
    let mut live = Sandbox::new();
    let target = live.socket();
    live.ensure_lib(&target, None).expect("o daemon sobe");

    let trap = Sandbox::new();
    let socket = trap.socket();
    std::os::unix::fs::symlink(&target, &socket).unwrap();
    let (code, stderr) = bridge_refused(&socket);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("não é um socket"), "{stderr}");
}

/// Pasta aberta (0755): recusada, e nunca apertada.
#[test]
fn bridge_refuses_a_dir_open_to_others_without_chmod() {
    let mut sandbox = Sandbox::new();
    let socket = sandbox.socket();
    sandbox.ensure_lib(&socket, None).expect("o daemon sobe");
    std::fs::set_permissions(&sandbox.dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (code, stderr) = bridge_refused(&socket);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("acessível a outros usuários"), "{stderr}");
    let mode = std::fs::metadata(&sandbox.dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

/// `/` é do root: pasta de outro dono é recusada antes de conectar.
#[test]
fn bridge_refuses_a_dir_owned_by_someone_else() {
    if unsafe { libc::getuid() } == 0 {
        return;
    }
    let (code, stderr) = bridge_refused(Path::new("/tyba-ptyd-teste.sock"));
    assert_eq!(code, Some(2));
    assert!(stderr.contains("pertence a outro usuário"), "{stderr}");
}

#[test]
fn bridge_refuses_relative_missing_and_no_socket_flag() {
    let (code, stderr) = bridge_refused(Path::new("rel/daemon.sock"));
    assert_eq!(code, Some(2));
    assert!(stderr.contains("absoluto"), "{stderr}");

    let sandbox = Sandbox::new();
    let (code, stderr) = bridge_refused(&sandbox.socket());
    assert_eq!(code, Some(1));
    assert!(stderr.contains("não existe"), "{stderr}");

    let out = Command::new(exe())
        .args(["_remote", "bridge"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
