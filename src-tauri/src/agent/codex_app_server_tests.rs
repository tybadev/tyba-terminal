//! Testes do spike da proposta 13 com um app-server FALSO: um stub em processo
//! que fala WebSocket + JSON-RPC num socket Unix, e um `codex` de mentira no
//! PATH (script que só grava argv/env e dorme). Nunca o codex ou o claude
//! reais: o `claude` do PATH isolado sai com 97.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

const APPROVAL_CMD_ID: &str = "srv-approval-cmd";
const APPROVAL_FILE_ID: &str = "srv-approval-file";

/// O que o stub faz no handshake e no `initialize`.
#[derive(Clone, Copy, PartialEq)]
enum StubMode {
    Ok,
    RefuseWebSocket,
    InitializeWithoutUserAgent,
    /// `thread/resume` com política mais frouxa que a do argv do TUI.
    LooseResume,
}

#[derive(Default)]
struct Seen {
    messages: Vec<Value>,
    pongs: usize,
}

/// Escuta em `socket` — só depois que `after` (o pid do codex de mentira)
/// existir, como o app-server de verdade, que cria o socket depois do spawn —
/// e atende UMA conexão.
fn stub_server(socket: &Path, after: &Path, mode: StubMode) -> (Arc<Mutex<Seen>>, JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let out = Arc::clone(&seen);
    let socket = socket.to_path_buf();
    let after = after.to_path_buf();
    let handle = std::thread::spawn(move || {
        // Sem cliente em 10 s, desiste: teste que falha não trava no join.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !after.exists() {
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(_) => return,
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read_exact(&mut b).is_err() {
                return;
            }
            head.push(b[0]);
        }
        if mode == StubMode::RefuseWebSocket {
            let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
            return;
        }
        stream
            .write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                  Sec-WebSocket-Accept: x\r\n\r\n",
            )
            .unwrap();
        let send = |s: &mut UnixStream, v: Value| {
            ws::write_frame(s, ws::OP_TEXT, v.to_string().as_bytes(), None)
        };
        loop {
            let Ok(frame) = ws::read_frame(&mut stream) else {
                return;
            };
            // Cliente tem de mascarar (RFC 6455): o stub confere.
            if frame.opcode == ws::OP_PONG {
                seen.lock().pongs += 1;
                continue;
            }
            if frame.opcode == ws::OP_CLOSE {
                return;
            }
            let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
            seen.lock().messages.push(msg.clone());
            let id = msg.get("id").cloned();
            let reply = match msg.get("method").and_then(Value::as_str) {
                Some("initialize") => {
                    let result = if mode == StubMode::InitializeWithoutUserAgent {
                        json!({ "platformOs": "macos" })
                    } else {
                        json!({ "userAgent": "codex_stub/0.0.0", "platformOs": "macos" })
                    };
                    send(&mut stream, json!({ "id": id, "result": result }))
                }
                Some("thread/loaded/list") => send(
                    &mut stream,
                    json!({ "id": id, "result": { "data": ["thr-1"], "nextCursor": null } }),
                ),
                Some("thread/resume") => {
                    let mut r = send(
                        &mut stream,
                        json!({ "id": id, "result": {
                            "thread": { "id": "thr-1" },
                            "model": "gpt-stub",
                            "modelProvider": "openai",
                            "sandbox": if mode == StubMode::LooseResume {
                                json!({ "type": "dangerFullAccess" })
                            } else {
                                json!({ "type": "workspaceWrite", "writableRoots": [],
                                        "networkAccess": false })
                            },
                            "approvalPolicy": if mode == StubMode::LooseResume {
                                "never"
                            } else {
                                "on-request"
                            },
                        }}),
                    );
                    // Os dois pedidos de aprovação: o cliente tem de ignorar.
                    for (rid, method) in [
                        (APPROVAL_CMD_ID, "item/commandExecution/requestApproval"),
                        (APPROVAL_FILE_ID, "item/fileChange/requestApproval"),
                    ] {
                        r = r.and_then(|_| {
                            send(
                                &mut stream,
                                json!({ "id": rid, "method": method, "params": {
                                    "threadId": "thr-1", "turnId": "t1", "itemId": "i1"
                                }}),
                            )
                        });
                    }
                    r.and_then(|_| ws::write_frame(&mut stream, ws::OP_PING, b"hi", None))
                        .and_then(|_| {
                            send(
                                &mut stream,
                                json!({ "method": "thread/tokenUsage/updated", "params": {
                                    "threadId": "thr-1", "turnId": "t1",
                                    "tokenUsage": {
                                        "total": { "totalTokens": 1500, "inputTokens": 1000,
                                                   "cachedInputTokens": 200,
                                                   "cacheWriteInputTokens": 0,
                                                   "outputTokens": 500,
                                                   "reasoningOutputTokens": 50 },
                                        "last": { "totalTokens": 300, "inputTokens": 200,
                                                  "cachedInputTokens": 0,
                                                  "outputTokens": 100,
                                                  "reasoningOutputTokens": 10 },
                                        "modelContextWindow": 272000
                                    }
                                }}),
                            )
                        })
                        .and_then(|_| {
                            send(
                                &mut stream,
                                json!({ "method": "account/rateLimits/updated", "params": {
                                    "rateLimits": {
                                        "limitId": "codex",
                                        "primary": { "usedPercent": 42,
                                                     "windowDurationMins": 300,
                                                     "resetsAt": 1_800_000_000 },
                                        "secondary": null
                                    }
                                }}),
                            )
                        })
                        .and_then(|_| {
                            // Fragmentado em dois frames, para exercitar a
                            // montagem.
                            let body = json!({ "method": "turn/diff/updated", "params": {
                                "threadId": "thr-1", "turnId": "t1",
                                "diff": "diff --git a/x b/x\n+oi\n"
                            }})
                            .to_string();
                            let (a, b) = body.as_bytes().split_at(10);
                            let mut first = vec![ws::OP_TEXT];
                            first.push(a.len() as u8);
                            first.extend_from_slice(a);
                            stream.write_all(&first)?;
                            ws::write_frame(&mut stream, ws::OP_CONT, b, None)
                        })
                }
                _ => Ok(()),
            };
            if reply.is_err() {
                return;
            }
        }
    });
    (out, handle)
}

struct Fixture {
    _dir: tempfile::TempDir,
    runtime: PathBuf,
    bin: PathBuf,
    argv_file: PathBuf,
    env_file: PathBuf,
    pid_file: PathBuf,
}

/// PATH isolado: `codex` de mentira (grava argv/env/pid; `exit_code` 0 =
/// dorme até ser morto, senão sai com ele) e `claude` que sai com 97.
fn fixture(exit_code: i32) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("rt");
    std::fs::create_dir(&runtime).unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let argv_file = dir.path().join("argv");
    let env_file = dir.path().join("env");
    let pid_file = dir.path().join("pid");
    let tail = if exit_code == 0 {
        "exec /bin/sleep 30".to_string()
    } else {
        format!("exit {exit_code}")
    };
    let codex = format!(
        "#!/bin/sh\necho $$ > '{}'\nfor a in \"$@\"; do echo \"$a\"; done > '{}'\n/usr/bin/env > '{}'\n{tail}\n",
        pid_file.display(),
        argv_file.display(),
        env_file.display(),
    );
    for (name, body) in [
        ("codex", codex.as_str()),
        ("claude", "#!/bin/sh\nexit 97\n"),
    ] {
        let p = bin.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    Fixture {
        _dir: dir,
        runtime,
        bin,
        argv_file,
        env_file,
        pid_file,
    }
}

/// O argv/env que o `CodexRunner` monta hoje (forma, não o runner inteiro).
fn tui(f: &Fixture) -> CommandBuilder {
    let mut cmd = CommandBuilder::new("codex");
    for a in [
        "--sandbox",
        "workspace-write",
        "--ask-for-approval",
        "on-request",
        "--config",
        "hooks.x=1",
        "--config",
        "shell_environment_policy.set.GIT_CONFIG_KEY_0=\"core.hooksPath\"",
    ] {
        cmd.arg(a);
    }
    cmd.cwd(&f.runtime);
    cmd.env_clear();
    cmd.env("PATH", &f.bin);
    cmd.env("GIT_CONFIG_COUNT", "1");
    cmd.env("GIT_CONFIG_KEY_0", "core.hooksPath");
    cmd.env("GIT_CONFIG_VALUE_0", "/tmp/tyba-hooks");
    cmd.env("TYBA_HOOK_SOCKET", "/tmp/hook.sock");
    cmd
}

fn same(a: &CommandBuilder, b: &CommandBuilder) -> bool {
    let env = |c: &CommandBuilder| {
        c.iter_full_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>()
    };
    a.get_argv() == b.get_argv() && a.get_cwd() == b.get_cwd() && env(a) == env(b)
}

fn passthrough(c: CommandBuilder) -> Result<CommandBuilder, String> {
    use crate::sandbox::Sandbox;
    let spec = crate::sandbox::SandboxSpec {
        writable_root: PathBuf::from("/w"),
        readable_root: PathBuf::from("/w"),
        allow_network: true,
        repo_git_dir: PathBuf::new(),
        worktree_git_dir: PathBuf::new(),
        runtime_dir: PathBuf::from("/r"),
        hook_socket: PathBuf::from("/r/hook.sock"),
        tyba_exe: PathBuf::from("/bin/tyba"),
        tyba_data_dir: PathBuf::new(),
        home: PathBuf::new(),
        tmpdir: None,
        exec_path_dirs: Vec::new(),
        agent: Default::default(),
        read_allow_extra: Vec::new(),
        data_dir_reads: Vec::new(),
    };
    crate::sandbox::passthrough::PassthroughSandbox.wrap(c, &spec)
}

/// Todo teste que registra observador (ou chama `stop_all`) segura isto.
fn serial() -> parking_lot::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = parking_lot::const_mutex(());
    SERIAL.lock()
}

fn pid_alive(pid_file: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(pid_file) else {
        return false;
    };
    let pid: libc::pid_t = text.trim().parse().unwrap();
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "esperando {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn flag_reads_only_true() {
    assert!(enabled(Some("true")));
    for off in [None, Some("false"), Some(""), Some("TRUE"), Some("on")] {
        assert!(!enabled(off), "{off:?}");
    }
}

/// Condição do dono: flag desligada, NADA muda — mesmo argv, env e cwd,
/// nenhum processo, nenhum arquivo, nenhum observador.
#[test]
fn flag_off_changes_nothing_and_starts_nothing() {
    let f = fixture(0);
    let id = SessionId::new_v4();
    let before = tui(&f);
    let after = attach(false, id, tui(&f), &f.runtime, |_| {
        panic!("flag desligada não pode nem montar o comando do app-server")
    });
    assert!(same(&before, &after));
    assert!(!after.get_argv().iter().any(|a| a == "--remote"));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!f.pid_file.exists(), "o codex de mentira rodou");
    assert!(!f.runtime.join(SOCKET_FILE).exists());
    assert_eq!(std::fs::read_dir(&f.runtime).unwrap().count(), 0);
    assert!(snapshot(id).is_none());
    // `stop` de sessão sem observador é no-op.
    stop(id);
}

#[test]
fn app_server_argv_keeps_config_and_env_and_drops_tui_flags() {
    let f = fixture(0);
    let socket = f.runtime.join(SOCKET_FILE);
    let tui = tui(&f);
    let server = app_server_command(&tui, &socket);
    let listen = format!("unix://{}", socket.display());
    let argv: Vec<String> = server
        .get_argv()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        [
            "codex",
            "--config",
            "hooks.x=1",
            "--config",
            "shell_environment_policy.set.GIT_CONFIG_KEY_0=\"core.hooksPath\"",
            "app-server",
            "--listen",
            listen.as_str(),
        ]
    );
    assert_eq!(server.get_cwd(), tui.get_cwd());
    assert_eq!(
        server.get_env("GIT_CONFIG_KEY_0"),
        Some(std::ffi::OsStr::new("core.hooksPath"))
    );
    let remote = tui_command(tui.clone(), &socket);
    let mut want = tui.get_argv().clone();
    want.push("--remote".into());
    want.push(listen.into());
    assert_eq!(remote.get_argv(), &want);
}

#[test]
fn outgoing_has_only_read_methods_and_no_overrides() {
    let all = [
        Outgoing::Initialize,
        Outgoing::Initialized,
        Outgoing::LoadedList,
        Outgoing::Resume {
            thread_id: "t".into(),
        },
    ];
    for (msg, want) in all.iter().zip(SENT_METHODS) {
        assert_eq!(msg.method(), *want);
        let text = msg.to_json(Some(1)).to_string();
        for banned in [
            "turn/start",
            "approvalPolicy",
            "sandbox",
            "decision",
            "requiredHumanApproval",
        ] {
            assert!(!text.contains(banned), "{text}");
        }
    }
    let resume = Outgoing::Resume {
        thread_id: "thr".into(),
    }
    .to_json(Some(7));
    let keys: Vec<&String> = resume["params"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["excludeTurns", "threadId"]);
    assert!(Outgoing::Initialized.to_json(None).get("id").is_none());
}

#[test]
fn apply_reads_the_three_events_and_ignores_server_requests() {
    let mut state = ObserverState {
        expected: Policy {
            sandbox: 1,
            approval: 1,
        },
        ..ObserverState::default()
    };
    let mut pending = HashMap::from([(3, Pending::LoadedList), (4, Pending::Resume("a".into()))]);
    let mut known = HashSet::new();
    let logs = std::cell::RefCell::new(Vec::<String>::new());
    let mut log = |m: String| logs.borrow_mut().push(m);
    let f = apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"id":3,"result":{"data":["a","a","bad id"]}}"#,
        &mut log,
    );
    assert_eq!(f.subscribe, ["a"]);
    apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"id":4,"result":{"model":"gpt-x","sandbox":{"type":"readOnly"},"approvalPolicy":"untrusted"}}"#,
        &mut log,
    );
    assert_eq!(state.model.as_deref(), Some("gpt-x"));
    assert_eq!(state.threads, ["a"]);
    for req in [
        r#"{"id":"r1","method":"item/commandExecution/requestApproval","params":{}}"#,
        r#"{"id":9,"method":"item/fileChange/requestApproval","params":{}}"#,
        r#"{"id":10,"method":"item/commandExecution/requestApproval","params":{}}"#,
    ] {
        let f = apply(&mut state, &mut pending, &mut known, req, &mut log);
        assert_eq!(f, Followups::default());
    }
    assert_eq!(
        state.ignored_server_requests["item/commandExecution/requestApproval"],
        2
    );
    assert_eq!(
        state.ignored_server_requests["item/fileChange/requestApproval"],
        1
    );
    apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"a","turnId":"t",
            "tokenUsage":{"total":{"totalTokens":10,"inputTokens":6,"cachedInputTokens":1,"outputTokens":4},
            "last":{"totalTokens":2,"inputTokens":1,"cachedInputTokens":0,"outputTokens":1},
            "modelContextWindow":null}}}"#,
        &mut log,
    );
    let u = state.token_usage.clone().unwrap();
    assert_eq!(
        (u.total_tokens, u.last_total_tokens, u.model_context_window),
        (10, 2, None)
    );
    // Schema diferente: conta, não derruba e não apaga o último bom.
    apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"a","usage":1}}"#,
        &mut log,
    );
    assert_eq!(state.schema_mismatches, 1);
    assert_eq!(state.token_usage, Some(u));
    apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":7}}}}"#,
        &mut log,
    );
    assert_eq!(
        state
            .rate_limits
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        7
    );
    apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"method":"turn/diff/updated","params":{"threadId":"a","turnId":"t","diff":"abc"}}"#,
        &mut log,
    );
    assert_eq!((state.diff_bytes, state.diff_events), (3, 1));
    // O diff nunca vai ao log.
    assert!(!logs.borrow().iter().any(|l| l.contains("abc")));
    // Thread nova anunciada vira assinatura.
    let f = apply(
        &mut state,
        &mut pending,
        &mut known,
        r#"{"method":"thread/started","params":{"thread":{"id":"b"}}}"#,
        &mut log,
    );
    assert_eq!(f.subscribe, ["b"]);
}

/// Flag ligada, app-server (falso) de pé: o TUI ganha `--remote`, o core lê
/// os três eventos, ignora os pedidos de aprovação sem responder, nunca manda
/// `turn/start`, e o app-server recebe o env e as `--config` do agente.
#[test]
fn flag_on_connects_reads_events_and_never_answers_or_starts_turns() {
    let _serial = serial();
    let f = fixture(0);
    let id = SessionId::new_v4();
    let socket = f.runtime.join(SOCKET_FILE);
    let (seen, server) = stub_server(&socket, &f.pid_file, StubMode::Ok);
    let before = tui(&f);
    let after = attach(true, id, tui(&f), &f.runtime, passthrough);

    let mut want = before.get_argv().clone();
    want.push("--remote".into());
    want.push(format!("unix://{}", socket.display()).into());
    assert_eq!(after.get_argv(), &want);

    wait_for("os três eventos", || {
        snapshot(id).is_some_and(|s| {
            s.token_usage.is_some()
                && s.rate_limits.is_some()
                && s.diff.is_some()
                && s.ignored_server_requests.len() == 2
        })
    });
    wait_for("o pong", || seen.lock().pongs >= 1);
    // Folga para uma resposta indevida, se houvesse, chegar ao stub.
    std::thread::sleep(Duration::from_millis(300));
    let s = snapshot(id).unwrap();
    assert_eq!(s.user_agent.as_deref(), Some("codex_stub/0.0.0"));
    assert_eq!(s.model.as_deref(), Some("gpt-stub"));
    assert_eq!(s.threads, ["thr-1"]);
    let u = s.token_usage.unwrap();
    assert_eq!(
        (
            u.total_tokens,
            u.cached_input_tokens,
            u.model_context_window
        ),
        (1500, 200, Some(272000))
    );
    assert_eq!(s.rate_limits.unwrap().primary.unwrap().used_percent, 42);
    assert_eq!(s.diff.as_deref(), Some("diff --git a/x b/x\n+oi\n"));
    assert_eq!(s.schema_mismatches, 0);

    // O app-server subiu com as `--config` e o env do agente.
    let argv = std::fs::read_to_string(&f.argv_file).unwrap();
    assert!(argv.starts_with("--config\nhooks.x=1\n--config\nshell_environment_policy"));
    assert!(argv.contains("app-server\n--listen\nunix://"));
    assert!(!argv.contains("--sandbox") && !argv.contains("--ask-for-approval"));
    let env = std::fs::read_to_string(&f.env_file).unwrap();
    assert!(env.contains("GIT_CONFIG_KEY_0=core.hooksPath"));
    assert!(env.contains("GIT_CONFIG_VALUE_0=/tmp/tyba-hooks"));
    assert!(pid_alive(&f.pid_file));

    stop(id);
    assert!(snapshot(id).is_none());
    assert!(!pid_alive(&f.pid_file), "stop não matou o app-server");
    server.join().unwrap();

    let seen = seen.lock();
    assert!(!seen.messages.is_empty());
    for msg in &seen.messages {
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("o cliente respondeu algo: {msg}"));
        assert!(SENT_METHODS.contains(&method), "{method}");
        let text = msg.to_string();
        assert!(!text.contains(APPROVAL_CMD_ID) && !text.contains(APPROVAL_FILE_ID));
        assert!(!text.contains("approvalPolicy") && !text.contains("\"sandbox\""));
    }
    assert_eq!(
        seen.messages
            .iter()
            .filter(|m| m["method"] == "thread/resume")
            .count(),
        1
    );
}

fn assert_falls_back(f: &Fixture, id: SessionId, timeout: Duration) {
    let before = tui(f);
    let after = attach_with_timeout(true, id, tui(f), &f.runtime, passthrough, timeout);
    assert!(same(&before, &after), "não caiu para o fluxo normal");
    assert!(snapshot(id).is_none());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!pid_alive(&f.pid_file), "o app-server ficou de pé");
}

/// Codex sem `app-server --listen` (aqui: sai com 97 na hora).
#[test]
fn app_server_that_exits_falls_back() {
    let f = fixture(97);
    assert_falls_back(&f, SessionId::new_v4(), STARTUP_TIMEOUT);
    assert!(std::fs::read_to_string(&f.argv_file)
        .unwrap()
        .contains("app-server"));
}

#[test]
fn socket_that_never_appears_falls_back() {
    let f = fixture(0);
    assert_falls_back(&f, SessionId::new_v4(), Duration::from_millis(400));
}

#[test]
fn refused_websocket_falls_back() {
    let f = fixture(0);
    let (_seen, server) = stub_server(
        &f.runtime.join(SOCKET_FILE),
        &f.pid_file,
        StubMode::RefuseWebSocket,
    );
    assert_falls_back(&f, SessionId::new_v4(), STARTUP_TIMEOUT);
    server.join().unwrap();
}

#[test]
fn unexpected_initialize_schema_falls_back() {
    let f = fixture(0);
    let (seen, server) = stub_server(
        &f.runtime.join(SOCKET_FILE),
        &f.pid_file,
        StubMode::InitializeWithoutUserAgent,
    );
    assert_falls_back(&f, SessionId::new_v4(), STARTUP_TIMEOUT);
    server.join().unwrap();
    let methods: Vec<Value> = seen
        .lock()
        .messages
        .iter()
        .map(|m| m["method"].clone())
        .collect();
    assert_eq!(methods, [json!("initialize")]);
}

#[test]
fn spawn_failure_falls_back() {
    let f = fixture(0);
    let id = SessionId::new_v4();
    let mut cmd = tui(&f);
    cmd.get_argv_mut()[0] = f.bin.join("nao-existe").into_os_string();
    let before = cmd.clone();
    let after = attach(true, id, cmd, &f.runtime, passthrough);
    assert!(same(&before, &after));
    assert!(snapshot(id).is_none());
}

#[test]
fn policy_from_argv_reads_the_tui_flags() {
    let argv = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(
        policy_from_argv(&argv(&[
            "codex",
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "on-request"
        ])),
        Some(Policy {
            sandbox: 1,
            approval: 1
        })
    );
    assert_eq!(
        policy_from_argv(&argv(&["codex", "--sandbox", "read-only"])),
        None
    );
    assert_eq!(
        policy_from_argv(&argv(&[
            "codex",
            "--sandbox",
            "x",
            "--ask-for-approval",
            "never"
        ])),
        None
    );
}

/// Item 1 do gate: a política que a thread tem de fato (resposta do
/// `thread/resume`) não pode ser mais frouxa que a do argv do TUI; ausente ou
/// desconhecida também derruba.
#[test]
fn resume_with_looser_or_unknown_policy_aborts() {
    let expected = Policy {
        sandbox: 1,
        approval: 1,
    };
    let ok = [
        json!({"sandbox": {"type": "workspaceWrite"}, "approvalPolicy": "on-request"}),
        json!({"sandbox": {"type": "readOnly"}, "approvalPolicy": "untrusted"}),
    ];
    for r in ok {
        assert_eq!(looser_policy(&expected, &r), None, "{r}");
    }
    let bad = [
        json!({"sandbox": {"type": "dangerFullAccess"}, "approvalPolicy": "on-request"}),
        json!({"sandbox": {"type": "workspaceWrite"}, "approvalPolicy": "never"}),
        json!({"sandbox": {"type": "externalSandbox"}, "approvalPolicy": "on-request"}),
        json!({"sandbox": {"type": "workspaceWrite"}, "approvalPolicy": {"granular": {}}}),
        json!({"sandbox": {"type": "workspaceWrite"}}),
        json!({"approvalPolicy": "on-request"}),
        json!({}),
    ];
    for r in bad {
        assert!(looser_policy(&expected, &r).is_some(), "{r}");
    }
    let mut state = ObserverState {
        expected,
        ..ObserverState::default()
    };
    let mut pending = HashMap::from([(1, Pending::Resume("a".into()))]);
    let f = apply(
        &mut state,
        &mut pending,
        &mut HashSet::new(),
        r#"{"id":1,"result":{"model":"m","sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never"}}"#,
        &mut |_| {},
    );
    assert!(f.abort.is_some());
    assert!(
        state.threads.is_empty(),
        "thread frouxa não conta como assinada"
    );
}

/// Ponta a ponta: resposta frouxa derruba o app-server (o TUI remoto perde a
/// conexão e a sessão termina — ver o comentário do módulo).
#[test]
fn looser_resume_kills_the_app_server() {
    let _serial = serial();
    let f = fixture(0);
    let id = SessionId::new_v4();
    let socket = f.runtime.join(SOCKET_FILE);
    let (_seen, server) = stub_server(&socket, &f.pid_file, StubMode::LooseResume);
    let after = attach(true, id, tui(&f), &f.runtime, passthrough);
    assert!(after.get_argv().iter().any(|a| a == "--remote"));
    wait_for("o app-server morrer", || !pid_alive(&f.pid_file));
    stop(id);
    server.join().unwrap();
}

/// Item 2 do gate: erro depois do `attach` (o `HookServer::bind`, o spawn do
/// TUI) não deixa o app-server órfão — a guarda o derruba ao sair do escopo.
#[test]
fn stop_guard_kills_the_observer_unless_disarmed() {
    let _serial = serial();
    for disarm in [false, true] {
        let f = fixture(0);
        let id = SessionId::new_v4();
        let socket = f.runtime.join(SOCKET_FILE);
        let (_seen, server) = stub_server(&socket, &f.pid_file, StubMode::Ok);
        let guard = StopGuard::new(id);
        attach(true, id, tui(&f), &f.runtime, passthrough);
        assert!(snapshot(id).is_some());
        wait_for("o pid do app-server", || pid_alive(&f.pid_file));
        if disarm {
            guard.disarm();
            assert!(snapshot(id).is_some(), "desarmada não pode derrubar");
            assert!(pid_alive(&f.pid_file));
            stop(id);
        } else {
            drop(guard);
            assert!(snapshot(id).is_none());
            assert!(!pid_alive(&f.pid_file), "app-server órfão");
        }
        server.join().unwrap();
    }
}

/// Item 3a do gate: o ⌘Q (`RunEvent::Exit`) derruba todo app-server.
#[test]
fn stop_all_kills_every_observer() {
    let _serial = serial();
    let fixtures = [fixture(0), fixture(0)];
    let mut ids = Vec::new();
    let mut servers = Vec::new();
    for f in &fixtures {
        let id = SessionId::new_v4();
        let (_seen, server) = stub_server(&f.runtime.join(SOCKET_FILE), &f.pid_file, StubMode::Ok);
        attach(true, id, tui(f), &f.runtime, passthrough);
        wait_for("o pid do app-server", || pid_alive(&f.pid_file));
        ids.push(id);
        servers.push(server);
    }
    stop_all();
    for (f, id) in fixtures.iter().zip(&ids) {
        assert!(snapshot(*id).is_none());
        assert!(
            !pid_alive(&f.pid_file),
            "app-server órfão depois do stop_all"
        );
    }
    for s in servers {
        s.join().unwrap();
    }
}

/// Item 3b do gate: socket com listener vivo (um app-server órfão de outra
/// vida, ou qualquer outro processo) nunca recebe a conexão do TYBA: cai no
/// fluxo normal sem nem subir o filho, e o listener não recebe nenhum byte.
#[test]
fn live_socket_in_the_way_falls_back_without_talking_to_it() {
    let f = fixture(0);
    let socket = f.runtime.join(SOCKET_FILE);
    let listener = UnixListener::bind(&socket).unwrap();
    let id = SessionId::new_v4();
    let before = tui(&f);
    let after = attach(true, id, tui(&f), &f.runtime, passthrough);
    assert!(
        same(&before, &after),
        "conectou num socket que não era dele"
    );
    assert!(snapshot(id).is_none());
    assert!(
        !f.pid_file.exists(),
        "subiu o app-server com o socket em uso"
    );
    listener.set_nonblocking(true).unwrap();
    while let Ok((mut conn, _)) = listener.accept() {
        // A sonda já fechou: no macOS o setsockopt num par fechado dá EINVAL.
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_read_timeout(Some(Duration::from_millis(200)));
        let mut buf = [0u8; 16];
        assert!(
            !matches!(conn.read(&mut buf), Ok(n) if n > 0),
            "o TYBA mandou bytes ao socket alheio"
        );
    }
}

/// Socket morto (arquivo sobrando de outra vida, sem listener): sai antes do
/// spawn, e a conexão vai ao socket novo do filho.
#[test]
fn dead_socket_is_replaced_by_the_new_one() {
    let _serial = serial();
    let f = fixture(0);
    let socket = f.runtime.join(SOCKET_FILE);
    drop(UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());
    let (_seen, server) = stub_server(&socket, &f.pid_file, StubMode::Ok);
    let id = SessionId::new_v4();
    let after = attach(true, id, tui(&f), &f.runtime, passthrough);
    assert!(after.get_argv().iter().any(|a| a == "--remote"));
    assert!(snapshot(id).is_some());
    stop(id);
    server.join().unwrap();
}

/// Item 4 do gate: o app-server recebe o env FINAL do TUI, inclusive o que o
/// `prepare_env` do `SessionManager` acrescenta no spawn do pane.
#[test]
fn app_server_gets_the_pane_spawn_env() {
    let _serial = serial();
    let f = fixture(0);
    let id = SessionId::new_v4();
    let manager = crate::session::SessionManager::new(Arc::new(
        crate::session::store::Store::open_in_memory().unwrap(),
    ));
    let mut cmd = tui(&f);
    manager.apply_spawn_env(&mut cmd, id);
    let token = cmd.get_env("TYBA_PANE_TOKEN").unwrap().to_owned();
    let (_seen, server) = stub_server(&f.runtime.join(SOCKET_FILE), &f.pid_file, StubMode::Ok);
    let after = attach(true, id, cmd.clone(), &f.runtime, passthrough);
    wait_for("o env do app-server", || {
        std::fs::read_to_string(&f.env_file).is_ok_and(|e| e.contains("TYBA_PANE_TOKEN="))
    });
    let env = std::fs::read_to_string(&f.env_file).unwrap();
    let has = |k: &str, v: &str| env.lines().any(|l| l == format!("{k}={v}"));
    let id_s = id.to_string();
    for (k, v) in [
        ("TYBA", "1"),
        ("TYBA_SESSION_ID", id_s.as_str()),
        ("TYBA_SESSION", id_s.as_str()),
        ("TYBA_PANE", id_s.as_str()),
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
    ] {
        assert!(has(k, v), "{k} faltando no env do app-server");
    }
    // As condicionais (TYBA_BIN, TYBA_WRAPPER_DIR, TYBA_REAL_CODEX, EDITOR,
    // VISUAL) e o token: se o TUI tem, o app-server tem igual.
    for k in [
        "TYBA_PANE_TOKEN",
        "TYBA_BIN",
        "TYBA_WRAPPER_DIR",
        "TYBA_REAL_CODEX",
        "EDITOR",
        "VISUAL",
    ] {
        if let Some(v) = cmd.get_env(k) {
            assert!(has(k, &v.to_string_lossy()), "{k} diferente no app-server");
        }
    }
    assert!(cmd.get_env("TYBA_BIN").is_some());
    // O spawn do pane aplica o `prepare_env` de novo no comando do TUI: o
    // token tem de continuar o mesmo (é o que o app-server recebeu).
    let mut again = after.clone();
    manager.apply_spawn_env(&mut again, id);
    assert_eq!(again.get_env("TYBA_PANE_TOKEN"), Some(token.as_os_str()));
    stop(id);
    server.join().unwrap();
}
