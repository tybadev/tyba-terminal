//! `tyba-ptyd _hook --observe`: o hook do claude no servidor remoto. Aplica
//! o guarda-corpo fixo ([`guard_rail_output`], o mesmo do
//! `tyba _hook --observe` do app) e, DEPOIS de escrever o `deny`, manda o
//! estado do agente ao daemon ([`event_from_payload`], [`send_event`]).
//!
//! Sai sempre com 0 e nunca decide por falha: stdin ilegível, vazio, JSON
//! inválido ou payload acima de [`MAX_PAYLOAD_BYTES`] dão stdout vazio, que
//! para o Claude é "sem decisão". O hook nunca trava nem derruba o claude:
//! o `deny` é decidido e escrito antes de qualquer conexão, então daemon
//! fora do ar, lento ou que recusa nunca o muda nem o atrasa; um daemon mudo
//! só atrasa a saída do processo, em no máximo [`SEND_DEADLINE`].

use std::io::{Read, Write};
use std::path::Path;

use crate::guard_rail::guard_rail_output;

/// Teto do payload lido do stdin. Bem acima de um `PreToolUse` de verdade;
/// acima dele o hook não lê mais e sai sem decisão.
pub const MAX_PAYLOAD_BYTES: u64 = 4 * 1024 * 1024;

/// O env com o socket do daemon do servidor (o `remote_spawn` põe). Sem ele,
/// o hook só aplica o guarda-corpo.
pub const SOCKET_ENV: &str = "TYBA_PTYD_SOCKET";

/// Prazo TOTAL do envio ao daemon: conectar, escrever e ler a resposta.
pub const SEND_DEADLINE: std::time::Duration = std::time::Duration::from_millis(250);

/// O payload cru do hook → o JSON de `deny` do guarda-corpo, ou `None`.
pub fn observe(payload: &[u8]) -> Option<String> {
    let event: serde_json::Value = serde_json::from_slice(payload).ok()?;
    guard_rail_output(&event)
}

/// Lê o payload (com teto), escreve o `deny`, se houver, e só então manda o
/// evento ao daemon em `socket`, se houver. Devolve sempre 0.
pub fn run_observe<R: Read, W: Write>(stdin: R, mut stdout: W, socket: Option<&Path>) -> i32 {
    let mut buf = Vec::new();
    if stdin
        .take(MAX_PAYLOAD_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_PAYLOAD_BYTES
    {
        return 0;
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&buf) else {
        return 0;
    };
    if let Some(out) = guard_rail_output(&payload) {
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let (Some(socket), Some(event)) = (socket, event_from_payload(&payload)) {
        send_event(socket, event);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = socket;
    0
}

/// Todo nome de evento de hook de agente que o TYBA conhece: a lista única
/// que os testes de paridade percorrem — o do app (`status::agent_events`,
/// que soma os eventos internos do próprio TYBA) e o do `--settings` do
/// `_jail` ([`crate::jail::OBSERVED_EVENTS`]). Lista fixa porque não há enum
/// desses nomes: **tem de crescer junto** com [`changes_state`], o
/// `signal_for` do app e os eventos que o app registra. Um evento que o
/// `changes_state` aceite e que não esteja aqui não é visto por esses testes.
pub const KNOWN_HOOK_EVENTS: &[&str] = &[
    // Claude Code (code.claude.com/docs/en/hooks).
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Notification",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "Setup",
    "TeammateIdle",
    "TaskCompleted",
    "ConfigChange",
    "WorktreeCreate",
    "WorktreeRemove",
    "InstructionsLoaded",
    "Elicitation",
    "ElicitationResult",
    // Codex / opencode.
    "Interrupt",
];

/// Os eventos que mudam o estado da sessão no app: os mesmos do observador
/// local — os que têm sinal em `status::agent_events::signal_for` do app,
/// mais o `PermissionRequest`, que o app trata à parte (abre o prompt
/// nativo, `agent::session::hook_route`). Um teste do app confere a paridade.
pub fn changes_state(hook_event_name: &str, notification_type: Option<&str>) -> bool {
    match hook_event_name {
        "SessionStart" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
        | "UserPromptSubmit" | "Stop" | "StopFailure" | "SessionEnd" | "SubagentStart"
        | "SubagentStop" | "PreCompact" | "Interrupt" | "PermissionRequest" => true,
        "Notification" => matches!(notification_type, Some("idle_prompt" | "agent_needs_input")),
        _ => false,
    }
}

/// O payload do hook → o [`AgentEvent`](crate::protocol::AgentEvent) que vai
/// ao daemon, ou `None` quando o evento não muda estado no app. Só os campos
/// da decisão 8; nada de `transcript_path`, `cwd`, `tool_input` nem do
/// payload cru.
///
/// - `subagent`: o payload tem `agent_id` texto — a mesma regra do app
///   (`hook_ipc::protocol::hook_event_from_value` + `event.agent_id.is_some()`).
/// - `summary`: a mesma fonte de texto do app, por evento — a
///   `last_assistant_message` do `Stop`/`SubagentStop` (o resumo do turno e
///   do subagente), o `error` do `StopFailure` (só identificador, como
///   `agent::usage::stop_failure_error`) e a `message` do `Notification`.
///   Cortada por [`clip_summary`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn event_from_payload(payload: &serde_json::Value) -> Option<crate::protocol::AgentEvent> {
    use crate::protocol::{AgentEvent, MAX_AGENT_NAME_BYTES};

    let text = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
    // Nome fora do teto faria o daemon recusar o evento inteiro.
    let name = |key: &str| {
        text(key)
            .filter(|v| !v.is_empty() && v.len() <= MAX_AGENT_NAME_BYTES)
            .map(str::to_string)
    };
    let hook_event_name = name("hook_event_name")?;
    let notification_type = name("notification_type");
    if !changes_state(&hook_event_name, notification_type.as_deref()) {
        return None;
    }
    let summary = match hook_event_name.as_str() {
        "Stop" | "SubagentStop" => text("last_assistant_message").and_then(clip_summary),
        "StopFailure" => text("error")
            .filter(|e| {
                !e.is_empty()
                    && e.len() <= 40
                    && e.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            })
            .map(str::to_string),
        "Notification" => text("message").and_then(clip_summary),
        _ => None,
    };
    // As três marcas do `Stop` (dono, 2026-12-10): só sim/não, nunca a
    // lista de tarefas ou crons. A mesma leitura do `stop_outcome` do app.
    let is_stop = hook_event_name == "Stop";
    let pending = |key: &str| {
        is_stop
            && payload
                .get(key)
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| !a.is_empty())
    };
    Some(AgentEvent {
        has_background_tasks: pending("background_tasks"),
        has_session_crons: pending("session_crons"),
        stop_hook_active: is_stop
            && payload
                .get("stop_hook_active")
                .and_then(serde_json::Value::as_bool)
                == Some(true),
        hook_event_name,
        notification_type,
        tool_name: name("tool_name"),
        subagent: text("agent_id").is_some(),
        summary,
    })
}

/// O resumo em até [`MAX_AGENT_SUMMARY_BYTES`](crate::protocol::MAX_AGENT_SUMMARY_BYTES):
/// o texto como veio, só sem os brancos das pontas, e, quando passa do teto,
/// cortado numa fronteira de char UTF-8 e recuado até o último branco
/// (espaço ou `\n`). Quem redige é o app, DEPOIS do corte, e a redação
/// depende da forma do texto:
/// - os `\n` ficam: o bloco de chave PEM só casa com quebra de linha de
///   verdade entre as linhas, e juntar os brancos aqui deixaria o corpo da
///   chave passar sem marca (quem junta é o app, depois de redigir);
/// - nunca se corta no meio de uma palavra: sobraria meio segredo que a
///   redação já não reconhece — por isso uma palavra só maior que o teto dá
///   `None`.
///
/// Vazio também dá `None`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn clip_summary(text: &str) -> Option<String> {
    use crate::protocol::MAX_AGENT_SUMMARY_BYTES as MAX;

    let text = text.trim();
    if text.len() <= MAX {
        return (!text.is_empty()).then(|| text.to_string());
    }
    let mut cut = MAX;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = if text[cut..].starts_with(char::is_whitespace) {
        &text[..cut]
    } else {
        text[..cut]
            .rsplit_once(char::is_whitespace)
            .map_or("", |(head, _)| head)
    };
    let head = head.trim_end();
    (!head.is_empty()).then(|| head.to_string())
}

/// Manda `event` ao daemon e espera o `Ok`/`Error` (contrato do
/// `Request::AgentEvent`: vivo enquanto o daemon sobe a árvore no `/proc`),
/// tudo dentro de [`SEND_DEADLINE`]. Qualquer falha é ignorada em silêncio.
///
/// Numa thread, porque o `connect` de socket Unix não tem prazo próprio
/// (backlog cheio bloqueia): passado o prazo, quem chamou segue e o processo
/// sai, levando a thread junto.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn send_event(socket: &Path, event: crate::protocol::AgentEvent) {
    use crate::protocol::{read_frame, write_frame, Frame, Reply, Request, PROTOCOL_VERSION};

    let socket = socket.to_path_buf();
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let attempt = || -> std::io::Result<()> {
            let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
            stream.set_write_timeout(Some(SEND_DEADLINE))?;
            stream.set_read_timeout(Some(SEND_DEADLINE))?;
            let request = Request::AgentEvent {
                v: PROTOCOL_VERSION,
                event,
            };
            write_frame(&mut stream, &Frame::new(request))?;
            let _ = read_frame::<Reply>(&mut stream)?;
            Ok(())
        };
        let _ = attempt();
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(SEND_DEADLINE);
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use serde_json::json;

    /// Os campos que nunca podem sair do servidor, num payload sintético.
    fn forbidden() -> serde_json::Value {
        json!({
            "session_id": "00000000-0000-4000-8000-000000000000",
            "transcript_path": "/home/exemplo/.claude/projects/x/s.jsonl",
            "cwd": "/home/exemplo/repo",
            "tool_input": { "command": "echo segredo-sintetico" },
            "permission_mode": "default",
        })
    }

    fn payload(fields: serde_json::Value) -> serde_json::Value {
        let mut all = forbidden();
        all.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        all
    }

    fn assert_clean(event: &crate::protocol::AgentEvent) {
        let wire = serde_json::to_string(event).unwrap();
        for leak in [
            "transcript_path",
            "cwd",
            "tool_input",
            "session_id",
            "permission_mode",
            "/home/exemplo",
            "segredo-sintetico",
        ] {
            assert!(!wire.contains(leak), "{leak} vazou: {wire}");
        }
        event.check().unwrap();
    }

    #[test]
    fn notifications_that_change_state_carry_their_message() {
        for kind in ["idle_prompt", "agent_needs_input"] {
            let event = event_from_payload(&payload(json!({
                "hook_event_name": "Notification",
                "notification_type": kind,
                "message": "Claude is   waiting\nfor your input",
            })))
            .unwrap();
            assert_eq!(event.hook_event_name, "Notification");
            assert_eq!(event.notification_type.as_deref(), Some(kind));
            assert_eq!(
                event.summary.as_deref(),
                Some("Claude is   waiting\nfor your input")
            );
            assert!(!event.subagent);
            assert_clean(&event);
        }
    }

    /// O app não trata o `permission_prompt` (o matcher do `Notification`
    /// nem o pede; o prompt nativo vem pelo `PermissionRequest`).
    #[test]
    fn a_permission_prompt_notification_is_not_sent() {
        let raw = payload(json!({
            "hook_event_name": "Notification",
            "notification_type": "permission_prompt",
            "message": "Claude needs your permission to use Bash",
        }));
        assert_eq!(event_from_payload(&raw), None);
        let raw = payload(json!({"hook_event_name": "Notification", "message": "x"}));
        assert_eq!(event_from_payload(&raw), None);
    }

    #[test]
    fn a_permission_request_carries_the_tool_but_no_summary() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
        })))
        .unwrap();
        assert_eq!(event.tool_name.as_deref(), Some("Bash"));
        assert_eq!(event.summary, None);
        assert_clean(&event);
    }

    #[test]
    fn pre_tool_use_carries_the_tool_and_never_the_input() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "mcp__srv__tool",
        })))
        .unwrap();
        assert_eq!(
            event,
            crate::protocol::AgentEvent {
                hook_event_name: "PreToolUse".into(),
                notification_type: None,
                tool_name: Some("mcp__srv__tool".into()),
                subagent: false,
                summary: None,
                has_background_tasks: false,
                has_session_crons: false,
                stop_hook_active: false,
            }
        );
        assert_clean(&event);
    }

    #[test]
    fn stop_carries_the_last_assistant_message() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": "Testes verdes.",
        })))
        .unwrap();
        assert_eq!(event.summary.as_deref(), Some("Testes verdes."));
        assert_clean(&event);
        let bare = event_from_payload(&payload(json!({"hook_event_name": "Stop"}))).unwrap();
        assert_eq!(bare.summary, None);
        let blank = event_from_payload(&payload(json!({
            "hook_event_name": "Stop", "last_assistant_message": "  \n ",
        })))
        .unwrap();
        assert_eq!(blank.summary, None);
    }

    #[test]
    fn stop_carries_only_yes_or_no_for_its_three_marks() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "Stop",
            "stop_hook_active": true,
            "background_tasks": [{"id": "bg-1", "command": "bun run dev"}],
            "session_crons": [{"id": "cron-1", "prompt": "olhar o CI"}],
        })))
        .unwrap();
        assert!(event.has_background_tasks && event.has_session_crons && event.stop_hook_active);
        assert_clean(&event);
        let wire = serde_json::to_string(&event).unwrap();
        for leak in ["bg-1", "bun run dev", "cron-1", "olhar o CI"] {
            assert!(!wire.contains(leak), "{wire}");
        }
        // Lista vazia, falso ou ausente: as marcas ficam `false` e não vão.
        for raw in [
            json!({"hook_event_name": "Stop", "background_tasks": [], "session_crons": [],
                   "stop_hook_active": false}),
            json!({"hook_event_name": "Stop"}),
        ] {
            let event = event_from_payload(&payload(raw)).unwrap();
            assert!(!event.has_background_tasks && !event.has_session_crons);
            assert!(!event.stop_hook_active);
            let wire = serde_json::to_string(&event).unwrap();
            assert!(
                !wire.contains("has_") && !wire.contains("stop_hook"),
                "{wire}"
            );
        }
        // Só o `Stop` leva as marcas.
        let sub = event_from_payload(&payload(json!({
            "hook_event_name": "SubagentStop", "stop_hook_active": true,
            "background_tasks": [{"id": "bg-1"}],
        })))
        .unwrap();
        assert!(!sub.has_background_tasks && !sub.stop_hook_active);
    }

    #[test]
    fn a_frame_without_the_marks_still_decodes() {
        let old: crate::protocol::AgentEvent =
            serde_json::from_str(r#"{"hook_event_name":"Stop","summary":"ok"}"#).unwrap();
        assert!(!old.has_background_tasks && !old.has_session_crons && !old.stop_hook_active);
    }

    #[test]
    fn a_subagent_is_marked_by_its_agent_id_and_never_carries_it() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "SubagentStop",
            "agent_id": "a0123456789abcdef",
            "agent_type": "code-reviewer",
            "last_assistant_message": "revisão feita",
        })))
        .unwrap();
        assert!(event.subagent);
        assert_eq!(event.summary.as_deref(), Some("revisão feita"));
        let wire = serde_json::to_string(&event).unwrap();
        assert!(!wire.contains("a0123456789abcdef") && !wire.contains("code-reviewer"));
        assert_clean(&event);
        // Ferramenta de subagente: o mesmo `agent_id`.
        let tool = event_from_payload(&payload(json!({
            "hook_event_name": "PreToolUse", "tool_name": "Read", "agent_id": "a1",
        })))
        .unwrap();
        assert!(tool.subagent);
        // `agent_id` que não é texto não conta (como no app).
        let odd = event_from_payload(&payload(json!({
            "hook_event_name": "PreToolUse", "agent_id": 42,
        })))
        .unwrap();
        assert!(!odd.subagent);
    }

    #[test]
    fn stop_failure_carries_only_an_identifier() {
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "StopFailure",
            "error": "rate_limit",
            "error_details": "texto livre da API",
        })))
        .unwrap();
        assert_eq!(event.summary.as_deref(), Some("rate_limit"));
        let free = event_from_payload(&payload(json!({
            "hook_event_name": "StopFailure", "error": "Texto Livre",
        })))
        .unwrap();
        assert_eq!(free.summary, None);
    }

    #[test]
    fn events_that_do_not_change_state_send_nothing() {
        for name in ["Setup", "TeammateIdle", "ConfigChange", "", "TybaOpenUrl"] {
            let raw = payload(json!({"hook_event_name": name}));
            assert_eq!(event_from_payload(&raw), None, "{name}");
        }
        assert_eq!(event_from_payload(&json!({})), None);
        assert_eq!(event_from_payload(&json!({"hook_event_name": 7})), None);
        for name in [
            "SessionStart",
            "PostToolUse",
            "PostToolUseFailure",
            "UserPromptSubmit",
            "SessionEnd",
            "SubagentStart",
            "PreCompact",
        ] {
            let event = event_from_payload(&payload(json!({"hook_event_name": name}))).unwrap();
            assert_eq!(event.summary, None, "{name}");
            assert_clean(&event);
        }
    }

    #[test]
    fn a_name_above_the_cap_is_dropped_not_sent() {
        let long = "x".repeat(crate::protocol::MAX_AGENT_NAME_BYTES + 1);
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "PreToolUse", "tool_name": long,
        })))
        .unwrap();
        assert_eq!(event.tool_name, None);
        event.check().unwrap();
    }

    #[test]
    fn the_summary_is_cut_at_256_bytes_on_a_char_and_word_boundary() {
        use crate::protocol::MAX_AGENT_SUMMARY_BYTES as MAX;
        // "çã " = 5 bytes: o byte 256 (51 × 5 + 1) cai no meio de um 'ç'.
        let text = "çã ".repeat(100);
        assert!(!text.is_char_boundary(MAX));
        let event = event_from_payload(&payload(json!({
            "hook_event_name": "Stop", "last_assistant_message": text,
        })))
        .unwrap();
        let summary = event.summary.clone().unwrap();
        assert!(summary.len() <= MAX, "{}", summary.len());
        assert_eq!(summary.len(), 51 * 5 - 1, "{summary:?}");
        assert!(summary.split(' ').all(|w| w == "çã"), "{summary:?}");
        assert_clean(&event);
        // Emoji de 4 bytes sem espaço: nenhum char partido, e a palavra
        // única maior que o teto não sai pela metade.
        assert_eq!(clip_summary(&"😀".repeat(100)), None);
        let mixed = format!("ok {}", "😀".repeat(100));
        assert_eq!(clip_summary(&mixed).as_deref(), Some("ok"));
        // Exatamente no teto: inteiro.
        let exact = "é".repeat(MAX / 2);
        assert_eq!(clip_summary(&exact).as_deref(), Some(exact.as_str()));
        // Corte bem na fronteira de uma palavra.
        let at_space = format!("{} {}", "a".repeat(MAX), "b".repeat(10));
        assert_eq!(clip_summary(&at_space), Some("a".repeat(MAX)));
        // Brancos das pontas saem; os de dentro ficam como vieram.
        assert_eq!(
            clip_summary("\n  um\n\ndois  três \n").as_deref(),
            Some("um\n\ndois  três")
        );
    }

    /// Uma chave PEM sintética cortada no meio: as linhas seguem separadas
    /// por `\n`, e o corte cai num fim de linha, nunca no meio do corpo —
    /// é o que a redação do app precisa para reconhecer o bloco.
    #[test]
    fn a_cut_pem_block_keeps_its_line_breaks() {
        let pem = synthetic_pem();
        assert!(pem.len() > crate::protocol::MAX_AGENT_SUMMARY_BYTES);
        let summary = clip_summary(&pem).unwrap();
        assert!(pem.starts_with(&summary), "{summary:?}");
        let lines: Vec<&str> = summary.split('\n').collect();
        assert!(lines.len() > 2, "{summary:?}");
        assert_eq!(lines[0], format!("-----BEGIN {} KEY-----", "PRIVATE"));
        for line in &lines[1..] {
            assert_eq!(line.len(), 64, "linha partida: {line:?}");
        }
    }

    /// Corpo sintético, nunca uma chave de verdade.
    fn synthetic_pem() -> String {
        let body = "SYNTHETICFAKE".repeat(5);
        let line = &body[..64];
        let lines = format!("{line}\n").repeat(6);
        // O cabeçalho é montado em partes para o gitleaks não ler a fixture
        // como chave (o mesmo jeito de `session/redact.rs`).
        let kind = format!("{} KEY", "PRIVATE");
        format!("-----BEGIN {kind}-----\n{lines}-----END {kind}-----\n")
    }
}
