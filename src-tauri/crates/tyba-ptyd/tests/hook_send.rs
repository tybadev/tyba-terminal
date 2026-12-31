//! SSH fase 2, bloco 4: o `tyba-ptyd _hook --observe` manda o estado do
//! agente ao daemon de `TYBA_PTYD_SOCKET` DEPOIS de escrever o `deny`.
//! Daemon fora do ar ou mudo não muda nem atrasa o `deny`; no Linux, o hook
//! rodando dentro de um PTY do daemon chega ao app anexado.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::Write;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tyba_ptyd::hook::SOCKET_ENV;

/// Payload sintético de um `PreToolUse` que o guarda-corpo nega.
fn merge_payload() -> Vec<u8> {
    serde_json::json!({
        "session_id": "00000000-0000-4000-8000-000000000000",
        "transcript_path": "/home/exemplo/.claude/projects/x/s.jsonl",
        "cwd": "/home/exemplo/repo",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr merge 1" },
    })
    .to_string()
    .into_bytes()
}

/// Pasta curta: o caminho do socket tem teto de ~104 bytes.
fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ths")
        .tempdir_in("/tmp")
        .unwrap()
}

/// Roda o hook com o env do socket; devolve o stdout e quanto levou.
fn run_hook(socket: Option<&Path>, stdin: Vec<u8>) -> (String, Duration) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"));
    command
        .args(["_hook", "--observe"])
        .env_remove(SOCKET_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(socket) = socket {
        command.env(SOCKET_ENV, socket);
    }
    let at = Instant::now();
    let mut child = command.spawn().expect("roda o tyba-ptyd");
    child.stdin.take().unwrap().write_all(&stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let took = at.elapsed();
    assert_eq!(out.status.code(), Some(0), "stderr: {:?}", out.stderr);
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
    (String::from_utf8(out.stdout).unwrap(), took)
}

#[test]
fn a_missing_daemon_changes_nothing_in_the_deny() {
    let (alone, _) = run_hook(None, merge_payload());
    assert!(alone.contains("\"deny\""), "{alone:?}");
    let dir = short_dir();
    let missing = dir.path().join("nao-existe.sock");
    let (stdout, took) = run_hook(Some(&missing), merge_payload());
    assert_eq!(stdout, alone);
    assert!(took < Duration::from_secs(1), "levou {took:?}");
}

/// Um daemon que aceita na fila e nunca responde: o hook desiste no prazo
/// curto, com o `deny` já escrito.
#[test]
fn a_silent_daemon_is_given_up_on_quickly() {
    let (alone, _) = run_hook(None, merge_payload());
    let dir = short_dir();
    let socket = dir.path().join("d.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let (stdout, took) = run_hook(Some(&socket), merge_payload());
    assert_eq!(stdout, alone);
    assert!(took < Duration::from_secs(1), "levou {took:?}");
}

/// O daemon real num socket temporário; o hook roda DENTRO de um PTY dele
/// (o `sh` do PTY o chama), e o app anexado recebe o `Agent` — só com os
/// campos da decisão 8.
#[cfg(target_os = "linux")]
#[test]
fn a_hook_inside_a_hosted_pty_reaches_the_attached_app() {
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use tyba_ptyd::host::Host;
    use tyba_ptyd::protocol::{
        read_frame, write_frame, AgentEvent, Frame, Reply, Request, Sweep, PROTOCOL_VERSION,
    };
    use tyba_ptyd::server::Server;
    use uuid::Uuid;

    let dir = short_dir();
    let socket = dir.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = Server::new(Arc::new(Host::new()));
    let serving = Arc::clone(&server);
    std::thread::spawn(move || serving.serve(&listener));

    let mut out = UnixStream::connect(&socket).unwrap();
    let mut input = BufReader::new(out.try_clone().unwrap());
    let (tx, frames) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(frame)) = read_frame::<Reply>(&mut input) {
            if tx.send(frame).is_err() {
                return;
            }
        }
    });
    let mut send = |request: Request, body: &[u8]| {
        write_frame(&mut out, &Frame::with_body(request, body.to_vec())).unwrap();
    };
    let next = || {
        frames
            .recv_timeout(Duration::from_secs(10))
            .expect("quadro do daemon")
            .header
    };
    send(
        Request::Hello {
            v: PROTOCOL_VERSION,
        },
        b"",
    );
    assert!(matches!(next(), Reply::HelloOk { .. }));

    let id = Uuid::new_v4();
    let script = "read go; printf '%s' \"$TYBA_TEST_PAYLOAD\" \
                  | \"$TYBA_TEST_EXE\" _hook --observe; echo hook-done; sleep 30";
    send(
        Request::Spawn {
            seq: 1,
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                (SOCKET_ENV.into(), socket.display().to_string()),
                (
                    "TYBA_TEST_EXE".into(),
                    env!("CARGO_BIN_EXE_tyba-ptyd").into(),
                ),
                (
                    "TYBA_TEST_PAYLOAD".into(),
                    String::from_utf8(merge_payload()).unwrap(),
                ),
            ],
            cwd: None,
            cols: 200,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
        },
        b"",
    );
    assert!(matches!(next(), Reply::Spawned { .. }));
    send(
        Request::Attach {
            seq: 2,
            id,
            relay: false,
        },
        b"",
    );
    assert!(matches!(next(), Reply::Attached { .. }));
    send(Request::Write { seq: 3, id }, b"\n");

    // O hook termina bem antes disso (o prazo dele é 250 ms). O `Agent` sai
    // antes do `Ok` ao hook, logo antes do `hook-done`; a folga depois do
    // `hook-done` só cobre a ordem entre as threads do daemon.
    let hook_deadline = Instant::now() + Duration::from_secs(5);
    let mut agent_deadline = None;
    let mut text = String::new();
    let mut got = Vec::new();
    while !(text.contains("hook-done") && !got.is_empty()) {
        if agent_deadline.is_none() && text.contains("hook-done") {
            agent_deadline = Some(Instant::now() + Duration::from_millis(500));
        }
        let deadline = agent_deadline.unwrap_or(hook_deadline);
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(frame) = frames.recv_timeout(left) else {
            assert!(
                agent_deadline.is_some(),
                "o hook não terminou em 5 s dentro do PTY: {text:?}"
            );
            panic!("o daemon não recebeu o evento dentro do prazo do hook: {text:?}");
        };
        match frame.header {
            Reply::Output { .. } => text.push_str(&String::from_utf8_lossy(&frame.body)),
            Reply::Agent {
                id: from,
                event,
                replay,
            } => got.push((from, event, replay)),
            _ => {}
        }
    }
    assert!(text.contains("\"deny\""), "o deny saiu no PTY: {text:?}");
    assert_eq!(
        got,
        vec![(
            id,
            AgentEvent {
                hook_event_name: "PreToolUse".into(),
                notification_type: None,
                tool_name: Some("Bash".into()),
                subagent: false,
                summary: None,
                has_background_tasks: false,
                has_session_crons: false,
                stop_hook_active: false,
            },
            false
        )]
    );
    send(Request::Kill { seq: 4, id }, b"");
    server.stop(&socket);
}
