//! E2E do runner OpenCode contra o binário `opencode` real (b6, PR 2).
//!
//! Ignorado por padrão: exige `opencode` no PATH (ou em `~/.opencode/bin`) e
//! o binário do TYBA compilado (`cargo build`; o hook é o próprio executável
//! em modo `_hook --observe`). Rodar à mão:
//!
//! ```text
//! cd src-tauri && cargo build && \
//!   cargo test --lib opencode_e2e -- --ignored --nocapture
//! ```
//!
//! O agente sobe como o nó Agente sobe — TUI, `--prompt=`, plugin do TYBA
//! somado ao `OPENCODE_CONFIG_CONTENT` que já está no env, `tyba _hook
//! --observe` falando com um `HookServer` —, e o modelo é um servidor local
//! no formato OpenAI (provider `@ai-sdk/openai-compatible` do próprio
//! OpenCode) que pede a ferramenta `bash` e, depois, responde texto. Sem
//! conta nem quota. HOME e XDG_* numa pasta temporária: a config, os plugins
//! e as chaves do dono nunca carregam. O que trava: o plugin carrega sem
//! `npm install`, o turno fecha (`Stop`), o guarda-corpo recusa o comando
//! antes de ele rodar, e o pedido de permissão chega ao core.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::{HookSetup, OpencodeRunner};
use crate::hook_ipc::{HookAction, HookEvent, HookServer};

/// O evento que chegou ao core e a ferramenta dele.
type Seen = (String, Option<String>);

fn tyba_binary() -> PathBuf {
    std::env::current_exe()
        .expect("exe de teste")
        .parent()
        .expect("dir do exe")
        .parent()
        .expect("target/debug")
        .join("tyba")
}

/// Uma chamada ao modelo: a resposta é em SSE, no formato do
/// `chat.completion.chunk`. Com ferramentas e sem resultado de ferramenta:
/// pede o `bash`; senão, texto.
fn answer(mut stream: TcpStream, command: &str, requests: &Mutex<Vec<Value>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let Ok(n) = stream.read(&mut chunk) else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body: Value = serde_json::from_slice(&buf[header_end..]).unwrap_or(Value::Null);
    requests.lock().unwrap().push(body.clone());
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let tool_done = messages.iter().any(|m| m["role"] == "tool");
    let sse = |delta: Value, finish: Value| {
        let c = json!({"id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        format!("data: {c}\n\n")
    };
    let events = if body.get("tools").is_some() && !tool_done {
        let args = json!({"command": command, "description": "rodar"}).to_string();
        sse(
            json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "bash", "arguments": args}}]}),
            Value::Null,
        ) + &sse(json!({}), json!("tool_calls"))
    } else {
        sse(
            json!({"role": "assistant", "content": "feito"}),
            Value::Null,
        ) + &sse(json!({}), json!("stop"))
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{events}data: [DONE]\n\n"
    );
    let _ = stream.write_all(response.as_bytes());
}

fn fake_model(command: &'static str) -> (u16, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("porta do modelo");
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || answer(stream, command, &log));
        }
    });
    (port, requests)
}

fn opencode_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    format!("{home}/.opencode/bin:{path}")
}

/// O que uma rodada do `opencode` real deixou: eventos no core, chamadas ao
/// modelo e se o comando rodou.
struct Run {
    events: Vec<Seen>,
    requests: Vec<Value>,
    ran: bool,
}

/// Sobe o `opencode` real como o nó Agente, com o modelo local pedindo
/// `bash` com `command`, até `until` aparecer no core (ou 120 s).
fn run_opencode(command: &'static str, permission: Value, until: &str) -> Run {
    let tyba = tyba_binary();
    assert!(
        tyba.exists(),
        "compile o binário primeiro: cargo build (esperado em {})",
        tyba.display()
    );
    let dir = tempfile::TempDir::new().unwrap();
    let work = dir.path().join("work");
    let runtime = dir.path().join("rt");
    let plugin_dir = dir.path().join("plugin");
    let home = dir.path().join("home");
    for d in [&work, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    for d in [&runtime, &plugin_dir] {
        crate::session::create_private_dir(d).unwrap();
    }
    let (port, requests) = fake_model(command);

    let socket = runtime.join("h.sock");
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let server = HookServer::bind(
        &socket,
        Arc::new(move |e: HookEvent| {
            sink.lock()
                .unwrap()
                .push((e.hook_event_name.clone(), e.tool_name.clone()));
            HookAction::Ack
        }),
    )
    .expect("hook server");

    let hooks = HookSetup {
        settings_path: runtime.join("hooks.json"),
        hook_command: crate::agent::hooks_settings::observer_hook_command(&tyba),
    };
    // A config do "dono" (o provider local) já no env: o plugin soma a ela.
    let config = json!({
        "model": "fake/m",
        "small_model": "fake/m",
        "permission": permission,
        "provider": {"fake": {
            "npm": "@ai-sdk/openai-compatible",
            "name": "Fake",
            "options": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "x"},
            "models": {"m": {"name": "m", "tool_call": true}},
        }},
    });
    let mut env = HashMap::new();
    env.insert("PATH".into(), opencode_path());
    env.insert("TERM".into(), "xterm-256color".into());
    if let Ok(user) = std::env::var("USER") {
        env.insert("USER".into(), user);
    }
    // Tudo do OpenCode dentro da pasta do teste: nada do dono carrega.
    env.insert("HOME".into(), home.display().to_string());
    env.insert("TMPDIR".into(), dir.path().display().to_string());
    for (key, sub) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
    ] {
        env.insert(key.into(), home.join(sub).display().to_string());
    }
    env.insert(
        crate::agent::opencode_hooks::CONFIG_CONTENT_ENV.into(),
        config.to_string(),
    );
    env.insert("OPENCODE_PURE".into(), "1".into());
    // O que o spawn do nó faz (`opencode_hooks::prepare`), com o plugin na
    // pasta do teste.
    let plugin = crate::agent::opencode_hooks::install_in(&plugin_dir, &tyba).expect("plugin");
    crate::agent::opencode_hooks::apply_env(&mut env, &plugin).expect("env do plugin");
    let built = crate::agent::session::build_free_command(
        &OpencodeRunner,
        &work,
        &env,
        &hooks,
        &socket,
        &runtime,
        &tyba,
        "rode o comando",
        &[],
        None,
    )
    .expect("argv do nó");

    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut child = pair.slave.spawn_command(built.cmd).expect("spawn opencode");
    let mut reader = pair.master.try_clone_reader().unwrap();
    std::thread::spawn(move || {
        let mut sink = [0u8; 8192];
        while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
    });

    let deadline = Instant::now() + Duration::from_secs(120);
    let arrived = || seen.lock().unwrap().iter().any(|(e, _)| e == until);
    while !arrived() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    // A fila do plugin: o que vem logo depois do evento esperado.
    std::thread::sleep(Duration::from_secs(1));
    let _ = child.kill();
    server.shutdown();

    // O plugin carregou direto do arquivo: nada instalado ao lado dele.
    let beside: Vec<_> = std::fs::read_dir(&plugin_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(beside, vec![plugin.file_name().unwrap().to_owned()]);

    let events = seen.lock().unwrap().clone();
    eprintln!("eventos no core: {events:?}");
    let requests = requests.lock().unwrap().clone();
    Run {
        events,
        requests,
        ran: work.join("RODOU").exists(),
    }
}

#[test]
#[ignore = "exige o binário opencode e ./target/debug/tyba compilado"]
fn opencode_real_fecha_o_turno_e_recusa_merge_pelo_guarda_corpo() {
    let run = run_opencode(
        "touch RODOU && gh pr merge 1 --merge",
        json!({"bash": "allow"}),
        "Stop",
    );
    let events = &run.events;
    let names: Vec<&str> = events.iter().map(|(e, _)| e.as_str()).collect();
    for name in ["SessionStart", "UserPromptSubmit", "PreToolUse", "Stop"] {
        assert!(names.contains(&name), "{name} não chegou: {names:?}");
    }
    assert!(
        events
            .iter()
            .any(|(e, t)| e == "PreToolUse" && t.as_deref() == Some("bash")),
        "{events:?}"
    );
    // A ordem do turno: abre, ferramenta, fecha — e nada reabre depois.
    let at = |n: &str| names.iter().position(|e| *e == n).unwrap();
    assert!(at("UserPromptSubmit") < at("PreToolUse") && at("PreToolUse") < at("Stop"));
    assert_eq!(names.last(), Some(&"Stop"), "{names:?}");
    assert!(!run.ran, "o comando rodou: o guarda-corpo não recusou");
    let tool_results: Vec<String> = run
        .requests
        .iter()
        .flat_map(|r| r["messages"].as_array().cloned().unwrap_or_default())
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].to_string())
        .collect();
    assert!(
        tool_results
            .iter()
            .any(|c| c.contains("merge de PR/MR por agente é recusado")),
        "o modelo não recebeu a recusa: {tool_results:?}"
    );
}

/// Comando que o guarda-corpo deixa passar e a config do dono manda
/// perguntar: o pedido chega ao core como o do Claude, e ninguém responde
/// por ele — o comando não roda.
#[test]
#[ignore = "exige o binário opencode e ./target/debug/tyba compilado"]
fn opencode_real_avisa_o_pedido_de_permissao_sem_responder() {
    let run = run_opencode("touch RODOU", json!({"bash": "ask"}), "PermissionRequest");
    let names: Vec<&str> = run.events.iter().map(|(e, _)| e.as_str()).collect();
    assert!(
        run.events
            .iter()
            .any(|(e, t)| e == "PermissionRequest" && t.as_deref() == Some("bash")),
        "{names:?}"
    );
    assert!(!names.contains(&"Stop"), "{names:?}");
    assert!(!run.ran, "o comando rodou sem o dono responder");
}
