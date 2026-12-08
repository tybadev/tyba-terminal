//! `tyba-ptyd _hook --observe` de ponta a ponta: o binário de verdade, com
//! payloads sintéticos de `PreToolUse` no stdin.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::Write;
use std::process::{Command, Stdio};

use tyba_ptyd::guard_rail::{HOOK_BYPASS_MESSAGE, PR_APPROVE_MESSAGE, PR_MERGE_MESSAGE};

/// Roda o hook com `stdin` e devolve o stdout; confere que saiu com 0.
fn run_hook(stdin: Vec<u8>) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tyba-ptyd"))
        .args(["_hook", "--observe"])
        .env_remove(tyba_ptyd::hook::SOCKET_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("roda o tyba-ptyd");
    let mut pipe = child.stdin.take().unwrap();
    // Numa thread: com payload acima do teto o hook sai sem ler tudo, e a
    // escrita leva EPIPE — o que importa é o hook, não o envio.
    let writer = std::thread::spawn(move || {
        let _ = pipe.write_all(&stdin);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {:?}", out.stderr);
    String::from_utf8(out.stdout).unwrap()
}

fn bash(command: &str) -> Vec<u8> {
    serde_json::json!({
        "session_id": "00000000-0000-4000-8000-000000000000",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": command },
    })
    .to_string()
    .into_bytes()
}

#[test]
fn guarded_commands_get_the_deny_json() {
    for (command, reason) in [
        ("gh pr merge 1", PR_MERGE_MESSAGE),
        ("gh pr review --approve", PR_APPROVE_MESSAGE),
        ("gh api repos/x/y/pulls/1/merge -X PUT", PR_MERGE_MESSAGE),
        ("glab mr merge", PR_MERGE_MESSAGE),
        ("git push --no-verify", HOOK_BYPASS_MESSAGE),
        ("git -c core.hooksPath=/dev/null push", HOOK_BYPASS_MESSAGE),
        ("GIT_CONFIG_COUNT=1 git push", HOOK_BYPASS_MESSAGE),
    ] {
        let payload = bash(command);
        let stdout = run_hook(payload.clone());
        assert_eq!(stdout.lines().count(), 1, "{command}: {stdout:?}");
        let out: serde_json::Value = serde_json::from_str(stdout.trim_end()).unwrap();
        assert_eq!(
            out,
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }),
            "{command}"
        );
        // O mesmo JSON que o app produz (`guard_rail_output`).
        assert_eq!(
            Some(stdout.trim_end().to_string()),
            tyba_ptyd::hook::observe(&payload),
            "{command}"
        );
    }
}

#[test]
fn everything_else_gets_empty_stdout() {
    let too_big = bash(&format!(
        "gh pr merge 1 # {}",
        "x".repeat(tyba_ptyd::hook::MAX_PAYLOAD_BYTES as usize)
    ));
    for (name, payload) in [
        ("ls", bash("ls")),
        (
            "json inválido",
            b"{\"hook_event_name\": \"PreToolUse\",".to_vec(),
        ),
        ("stdin vazio", Vec::new()),
        ("acima do teto", too_big),
    ] {
        assert_eq!(run_hook(payload), "", "{name}");
    }
}
