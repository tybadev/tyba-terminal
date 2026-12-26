//! SSH fase 2, bloco 6: o `tyba-ptyd _jail` e o `_codex` de verdade, com
//! `sh` real e um `claude`/`codex` FALSO (script que imprime o argv e o
//! `TYBA_HOSTED`, uma linha cada). Na frente do `PATH`, pastas de agente do
//! TYBA cujo `claude` seria o shim: o `_jail` tem de pulá-las.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use tyba_ptyd::jail::{observer_settings, GUARD_MATCHER, HOSTED_ENV};

const FAKE: &str = "#!/bin/sh\n\
echo \"HOSTED=${TYBA_HOSTED:-}\"\n\
for a in \"$@\"; do printf 'ARG=%s\\n' \"$a\"; done\n";

/// Um shim de pasta de agente que, se rodasse, denunciaria.
const TRAP: &str = "#!/bin/sh\necho SHIM-DO-AGENTE\nexit 99\n";

/// Grava o executável falso por um `sh` filho, nunca por este processo: com
/// `std::fs::write`, o `fork` de outro teste em paralelo herdava o fd de
/// escrita até o `exec` dele, e o `exec` do script falhava com `ETXTBSY`
/// ("Text file busy"). O corpo vai como argumento, não por pipe (ver
/// `test_exec` no crate do app).
fn exe(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            "printf '%s' \"$2\" > \"$1\" && chmod 755 \"$1\"",
            "sh",
        ])
        .arg(path)
        .arg(body)
        .status()
        .unwrap();
    assert!(status.success(), "executável {}", path.display());
}

struct World {
    _dir: tempfile::TempDir,
    path: std::ffi::OsString,
}

/// `PATH` = duas pastas de agente (com `claude` e `codex` armadilha) +
/// `bin` com os falsos (se `with_real`).
fn world(with_real: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("home/.tyba/remote-server/agent-aaaa");
    let b = dir.path().join("outro/.tyba/remote-server/agent-bbbb");
    let bin = dir.path().join("bin");
    for d in [&a, &b] {
        exe(&d.join("claude"), TRAP);
        exe(&d.join("codex"), TRAP);
    }
    std::fs::create_dir_all(&bin).unwrap();
    if with_real {
        exe(&bin.join("claude"), FAKE);
        exe(&bin.join("codex"), FAKE);
    }
    let path = std::env::join_paths([a, b, bin, PathBuf::from("/usr/bin"), "/bin".into()]).unwrap();
    World { _dir: dir, path }
}

fn run(
    world: &World,
    mode: &str,
    args: &[&str],
    nested: bool,
) -> (Option<i32>, Vec<String>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"));
    cmd.arg(mode)
        .arg("--")
        .args(args)
        .env("PATH", &world.path)
        .env_remove(HOSTED_ENV);
    if nested {
        cmd.env(HOSTED_ENV, "1");
    }
    let out = cmd.output().unwrap();
    let lines = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    (
        out.status.code(),
        lines,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn bin() -> PathBuf {
    std::fs::canonicalize(env!("CARGO_BIN_EXE_tyba-ptyd")).unwrap()
}

const USER_ARGS: &[&str] = &[
    "-p",
    "explica o diff",
    "aspas \"x\" e 'y'",
    "--model",
    "opus",
];

fn arg_lines(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| format!("ARG={a}")).collect()
}

#[test]
fn jail_finds_the_real_claude_past_agent_dirs_with_inline_settings() {
    let w = world(true);
    let (code, lines, err) = run(&w, "_jail", USER_ARGS, false);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(lines[0], "HOSTED=1");
    assert_eq!(lines[1], "ARG=--settings");
    let json = lines[2].strip_prefix("ARG=").unwrap();
    let settings: Value = serde_json::from_str(json).unwrap();
    // O hook é o próprio binário (o `current_exe` dele).
    let got = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let exe_path = got
        .strip_prefix('\'')
        .and_then(|c| c.strip_suffix("' _hook --observe"))
        .unwrap();
    assert_eq!(std::fs::canonicalize(exe_path).unwrap(), bin());
    assert_eq!(settings, observer_settings(Path::new(exe_path)));
    assert_eq!(lines[3..], arg_lines(USER_ARGS)[..]);
}

/// O comando de hook do `--settings`, rodado pelo `sh` como o claude roda:
/// o guarda-corpo nega o merge (payload sintético).
#[test]
fn the_hook_command_of_the_settings_runs_the_guard_rail() {
    let w = world(true);
    let (_, lines, _) = run(&w, "_jail", &["-p", "x"], false);
    let settings: Value = serde_json::from_str(lines[2].strip_prefix("ARG=").unwrap()).unwrap();
    let command = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr merge 1" },
    })
    .to_string();
    let out = Command::new("/bin/sh")
        .args(["-c", &format!("printf '%s' \"$P\" | {command}")])
        .env("P", payload)
        .env_remove("TYBA_PTYD_SOCKET")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"deny\""));
}

#[test]
fn jail_refuses_bare_and_never_runs_claude() {
    let w = world(true);
    for args in [
        &["--bare", "-p", "x"][..],
        &["--settings", "{}"],
        &["--safe-mode"],
    ] {
        let (code, lines, err) = run(&w, "_jail", args, false);
        assert_eq!(code, Some(2), "{args:?}");
        assert!(lines.is_empty(), "{args:?}: {lines:?}");
        assert!(err.contains("desliga os hooks do TYBA"), "{err}");
    }
}

#[test]
fn a_nested_jail_gets_only_the_guard_rail() {
    let w = world(true);
    let (code, lines, err) = run(&w, "_jail", &["-p", "resume"], true);
    assert_eq!(code, Some(0), "{err}");
    // O env herdado segue (o aninhado já é hospedado), sem marca nova.
    assert_eq!(lines[0], "HOSTED=1");
    let settings: Value = serde_json::from_str(lines[2].strip_prefix("ARG=").unwrap()).unwrap();
    let hooks = settings["hooks"].as_object().unwrap();
    assert_eq!(hooks.keys().collect::<Vec<_>>(), ["PreToolUse"]);
    assert_eq!(hooks["PreToolUse"][0]["matcher"], GUARD_MATCHER);
    assert!(hooks["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .ends_with("' _hook --guard-only"));
    assert_eq!(lines[3..], arg_lines(&["-p", "resume"])[..]);
}

#[test]
fn passthrough_runs_claude_with_the_args_intact() {
    let w = world(true);
    let (code, lines, _) = run(&w, "_jail", &["mcp", "list"], false);
    assert_eq!(code, Some(0));
    assert_eq!(lines, ["HOSTED=", "ARG=mcp", "ARG=list"]);
}

#[test]
fn codex_passes_through_past_agent_dirs() {
    let w = world(true);
    let (code, lines, err) = run(&w, "_codex", USER_ARGS, false);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(lines[0], "HOSTED=");
    assert_eq!(lines[1..], arg_lines(USER_ARGS)[..]);
}

/// Um `export CLAUDE_CODE_SIMPLE=1` (ou `CLAUDE_CODE_SAFE_MODE=1`) no rc
/// do servidor poria o claude em modo bare, sem os hooks do `--settings`:
/// o claude hospedado não as recebe.
#[test]
fn the_hosted_claude_never_gets_the_hook_disabling_env() {
    let w = world(true);
    let printenv = "#!/bin/sh\n\
echo \"SIMPLE=${CLAUDE_CODE_SIMPLE-ausente}\"\n\
echo \"SAFE=${CLAUDE_CODE_SAFE_MODE-ausente}\"\n\
echo \"OUTRA=${TYBA_TESTE_OUTRA-ausente}\"\n";
    exe(&w._dir.path().join("bin/claude"), printenv);
    let out = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
        .args(["_jail", "--", "-p", "x"])
        .env("PATH", &w.path)
        .env_remove(HOSTED_ENV)
        .env("CLAUDE_CODE_SIMPLE", "1")
        .env("CLAUDE_CODE_SAFE_MODE", "1")
        .env("TYBA_TESTE_OUTRA", "fica")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "SIMPLE=ausente\nSAFE=ausente\nOUTRA=fica\n"
    );
}

/// Decisão 11: sem o binário de verdade (só as pastas de agente), erro
/// claro e 127; o shim nunca roda.
#[test]
fn without_the_real_binary_it_fails_open_with_127() {
    let w = world(false);
    for (mode, name) in [("_jail", "claude"), ("_codex", "codex")] {
        let (code, lines, err) = run(&w, mode, &["-p", "x"], false);
        assert_eq!(code, Some(127), "{mode}");
        assert!(lines.is_empty(), "{mode}: {lines:?}");
        assert!(
            err.contains(&format!("{name} não encontrado no PATH")),
            "{err}"
        );
    }
}

/// O caminho inteiro no Linux: o daemon real, um PTY com o env que o
/// `remote_spawn` dá (`TYBA_PTYD_SOCKET`), o `_jail` dentro dele e um
/// `claude` falso que, no lugar da API, roda o comando de hook do `Stop` do
/// `--settings` com um payload sintético. O app anexado recebe o `Agent`.
#[cfg(target_os = "linux")]
#[test]
fn a_stop_from_the_jailed_claude_reaches_the_attached_app() {
    use std::io::BufReader;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tyba_ptyd::hook::SOCKET_ENV;
    use tyba_ptyd::host::Host;
    use tyba_ptyd::protocol::{
        read_frame, write_frame, AgentEvent, Frame, Reply, Request, Sweep, PROTOCOL_VERSION,
    };
    use tyba_ptyd::server::Server;
    use uuid::Uuid;

    // O claude falso: tira o comando do `Stop` do JSON (chaves em ordem
    // alfabética, o `serde_json` de sempre) e o roda pelo `sh`, como o claude.
    const STOP_CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --settings ] || { echo sem-settings; exit 1; }
cmd=$(printf '%s' "$2" | sed -n 's/.*"Stop":\[{"hooks":\[{"command":"\([^"]*\)".*/\1/p')
[ -n "$cmd" ] || { echo sem-stop; exit 1; }
printf '%s' '{"hook_event_name":"Stop","last_assistant_message":"pronto"}' | eval "$cmd"
echo hook-done
sleep 30
"#;

    let dir = tempfile::Builder::new()
        .prefix("thj")
        .tempdir_in("/tmp")
        .unwrap();
    let bin = dir.path().join("bin");
    exe(&bin.join("claude"), STOP_CLAUDE);
    let agent = dir.path().join("h/.tyba/remote-server/agent-aaaa");
    exe(&agent.join("claude"), TRAP);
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
    let path = format!("{}:{}:/usr/bin:/bin", agent.display(), bin.display());
    send(
        Request::Spawn {
            seq: 1,
            id,
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "read go; \"$TYBA_TEST_EXE\" _jail -- -p oi".into(),
            ],
            env: vec![
                ("PATH".into(), path),
                (SOCKET_ENV.into(), socket.display().to_string()),
                (
                    "TYBA_TEST_EXE".into(),
                    env!("CARGO_BIN_EXE_tyba-ptyd").into(),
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

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    let mut got = Vec::new();
    while !(text.contains("hook-done") && !got.is_empty()) {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(frame) = frames.recv_timeout(left) else {
            panic!("sem o Agent em 10 s: {text:?} {got:?}");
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
    assert!(!text.contains("SHIM-DO-AGENTE"), "{text:?}");
    assert_eq!(
        got,
        vec![(
            id,
            AgentEvent {
                hook_event_name: "Stop".into(),
                notification_type: None,
                tool_name: None,
                subagent: false,
                summary: Some("pronto".into()),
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
