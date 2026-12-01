use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const TAIL_BYTES: u64 = 256 * 1024;

pub fn last_assistant_text(path: &Path, max_chars: usize) -> Option<String> {
    last_text(path, max_chars, |entry| {
        assistant_text(entry).or_else(|| codex_agent_text(entry))
    })
}

/// Como [`last_assistant_text`], mas sem colapsar as quebras de linha: a
/// fala do handoff vai citada linha a linha. Redigida antes do corte, cortada
/// em `max_chars` sem reticências (quem chama decide como marcar o corte).
pub fn last_assistant_text_lines(path: &Path, max_chars: usize) -> Option<String> {
    last_text_with(
        path,
        |entry| assistant_text(entry).or_else(|| codex_agent_text(entry)),
        |text| {
            crate::session::redact::redact(&text)
                .chars()
                .take(max_chars)
                .collect()
        },
    )
}

/// O último prompt que o usuário escreveu, redigido e cortado. Só para o
/// título do aviso do SO: nunca vai para o SQLite.
pub fn last_user_prompt(path: &Path, max_chars: usize) -> Option<String> {
    last_text(path, max_chars, |entry| {
        user_text(entry).or_else(|| codex_user_text(entry))
    })
}

fn last_text(
    path: &Path,
    max_chars: usize,
    pick: impl Fn(&serde_json::Value) -> Option<String>,
) -> Option<String> {
    last_text_with(path, pick, |text| {
        truncate_chars(&redacted_collapsed(&text), max_chars)
    })
}

fn last_text_with(
    path: &Path,
    pick: impl Fn(&serde_json::Value) -> Option<String>,
    finish: impl Fn(String) -> String,
) -> Option<String> {
    tail_entries(path)?
        .iter()
        .rev()
        .find_map(pick)
        .map(finish)
        .filter(|text| !text.is_empty())
}

/// As entradas do fim do arquivo (até [`TAIL_BYTES`]), na ordem do arquivo.
fn tail_entries(path: &Path) -> Option<Vec<serde_json::Value>> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    let tail = if start > 0 {
        buf.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        buf.as_str()
    };
    Some(
        tail.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect(),
    )
}

/// O transcript do Claude Code diz que o turno do fio principal fechou: a
/// última entrada que conta é a fala final (`stop_reason` `end_turn` ou
/// `stop_sequence`) ou a marca `turn_duration` que o CLI grava depois do
/// `Stop`. Prompt do usuário, resultado de ferramenta ou fala que pede
/// ferramenta depois dela: o turno segue. Subagente (`isSidechain`), meta e
/// as outras marcas do CLI não contam. Arquivo ilegível ou sem nada disso:
/// `false` — na dúvida, o turno segue aberto.
pub fn claude_turn_closed(path: &Path) -> bool {
    let Some(entries) = tail_entries(path) else {
        return false;
    };
    let flag = |e: &serde_json::Value, k: &str| e.get(k).and_then(|v| v.as_bool()) == Some(true);
    for entry in entries.iter().rev() {
        if flag(entry, "isSidechain") || flag(entry, "isMeta") {
            continue;
        }
        match entry.get("type").and_then(|t| t.as_str()) {
            Some("assistant") => {
                let stop = entry
                    .get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|s| s.as_str());
                return matches!(stop, Some("end_turn" | "stop_sequence"));
            }
            Some("user") => return false,
            Some("system")
                if entry.get("subtype").and_then(|s| s.as_str()) == Some("turn_duration") =>
            {
                return true
            }
            _ => {}
        }
    }
    false
}

pub fn clean_summary(text: &str, max_chars: usize) -> Option<String> {
    let collapsed = redacted_collapsed(text);
    (!collapsed.is_empty()).then(|| truncate_chars(&collapsed, max_chars))
}

/// Mascara ANTES de cortar: o corte pode partir um segredo ao meio, e a
/// metade que sobra já não casa com o padrão da redação.
fn redacted_collapsed(text: &str) -> String {
    crate::session::redact::redact(&collapse_whitespace(text)).into_owned()
}

fn codex_agent_text(entry: &serde_json::Value) -> Option<String> {
    if entry.get("type").and_then(|t| t.as_str()) != Some("event_msg") {
        return None;
    }
    let payload = entry.get("payload")?;
    match payload.get("type").and_then(|t| t.as_str()) {
        Some("agent_message") => non_empty(payload.get("message")?.as_str()?.to_string()),
        Some("task_complete") => {
            non_empty(payload.get("last_agent_message")?.as_str()?.to_string())
        }
        _ => None,
    }
}

fn assistant_text(entry: &serde_json::Value) -> Option<String> {
    message_text(entry, "assistant")
}

/// O `user` do Claude também carrega `tool_result` (sem bloco `text`, cai
/// fora) e mensagens de meta (`isMeta`), que o usuário não escreveu.
fn user_text(entry: &serde_json::Value) -> Option<String> {
    if entry.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
        return None;
    }
    message_text(entry, "user")
}

fn codex_user_text(entry: &serde_json::Value) -> Option<String> {
    if entry.get("type").and_then(|t| t.as_str()) != Some("event_msg") {
        return None;
    }
    let payload = entry.get("payload")?;
    if payload.get("type").and_then(|t| t.as_str()) != Some("user_message") {
        return None;
    }
    non_empty(payload.get("message")?.as_str()?.to_string())
}

fn message_text(entry: &serde_json::Value, role: &str) -> Option<String> {
    if entry.get("type").and_then(|t| t.as_str()) != Some(role) {
        return None;
    }
    let content = entry.get("message")?.get("content")?;
    if let Some(text) = content.as_str() {
        return non_empty(text.to_string());
    }
    let parts: Vec<&str> = content
        .as_array()?
        .iter()
        .filter(|part| part.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
        .collect();
    non_empty(parts.join(" "))
}

fn non_empty(text: String) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_transcript(lines: &[&str]) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("tyba-transcript-{}-{n}.jsonl", std::process::id()));
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    }

    /// Um token que cruza o corte de 140: cortado antes de mascarar, a metade
    /// `ghp_` + 19 caracteres passaria.
    fn summary_with_token_at_the_cut() -> String {
        format!(
            "{} ghp_{}",
            "x".repeat(115),
            "A1b2C3d4E5".repeat(4).get(..36).unwrap()
        )
    }

    /// Fixture sintética, escrita à mão: nada copiado de `~/.claude/projects`.
    #[test]
    fn claude_turn_closed_reads_the_end_of_the_main_thread() {
        let user = r#"{"type":"user","message":{"role":"user","content":"faça"}}"#;
        let tool = r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use"}]}}"#;
        let result = r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#;
        let done = r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"pronto"}]}}"#;
        let summary = r#"{"type":"system","subtype":"stop_hook_summary"}"#;
        let duration = r#"{"type":"system","subtype":"turn_duration"}"#;
        let away = r#"{"type":"system","subtype":"away_summary"}"#;
        let side =
            r#"{"type":"assistant","isSidechain":true,"message":{"stop_reason":"tool_use"}}"#;
        let meta = r#"{"type":"user","isMeta":true,"message":{"content":"x"}}"#;
        let other = r#"{"type":"last-prompt"}"#;
        let cases: [(&[&str], bool); 8] = [
            (&[user, tool, result, done], true),
            (
                &[user, tool, result, done, summary, duration, away, other],
                true,
            ),
            (&[user, done, side, meta], true),
            (&[user, tool], false),
            (&[user, tool, result], false),
            (&[user, done, user], false),
            (&[user], false),
            (&[], false),
        ];
        for (lines, closed) in cases {
            let path = write_transcript(lines);
            assert_eq!(claude_turn_closed(&path), closed, "{lines:?}");
            std::fs::remove_file(&path).unwrap();
        }
        assert!(!claude_turn_closed(std::path::Path::new(
            "/nao/existe.jsonl"
        )));
    }

    #[test]
    fn clean_summary_masks_before_cutting() {
        let text = summary_with_token_at_the_cut();
        let out = clean_summary(&text, 140).unwrap();
        assert!(!out.contains("ghp_"), "meio token vazou: {out}");
        assert!(out.contains(crate::session::redact::REDACTION_MARK));
    }

    #[test]
    fn last_assistant_text_masks_before_cutting() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {"content": summary_with_token_at_the_cut()},
        })
        .to_string();
        let path = write_transcript(&[&line]);
        let out = last_assistant_text(&path, 140).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!out.contains("ghp_"), "meio token vazou: {out}");
    }

    #[test]
    fn picks_last_assistant_text_block() {
        let path = write_transcript(&[
            r#"{"type":"user","message":{"content":"oi"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"primeira"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"resposta  final"},{"type":"text","text":"do turno"}]}}"#,
        ]);
        assert_eq!(
            last_assistant_text(&path, 140).as_deref(),
            Some("resposta final do turno")
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn accepts_plain_string_content() {
        let path =
            write_transcript(&[r#"{"type":"assistant","message":{"content":"texto plano"}}"#]);
        assert_eq!(
            last_assistant_text(&path, 140).as_deref(),
            Some("texto plano")
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn skips_malformed_lines_and_non_assistant_entries() {
        let path = write_transcript(&[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"válida"}]}}"#,
            r#"{corrompido"#,
            r#"{"type":"system","message":{"content":"ruído"}}"#,
        ]);
        assert_eq!(last_assistant_text(&path, 140).as_deref(), Some("válida"));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn truncates_long_text_on_char_boundary() {
        let long = "á".repeat(300);
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{long}"}}]}}}}"#
        );
        let path = write_transcript(&[&line]);
        let out = last_assistant_text(&path, 140).unwrap();
        assert!(out.chars().count() <= 140);
        assert!(out.ends_with('…'));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn returns_none_for_missing_file_or_no_assistant_text() {
        assert!(last_assistant_text(Path::new("/nope/x.jsonl"), 140).is_none());
        let path = write_transcript(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
        ]);
        assert!(last_assistant_text(&path, 140).is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn picks_last_codex_agent_message_from_rollout() {
        let path = write_transcript(&[
            r#"{"timestamp":"2026-06-22T20:54:27.254Z","type":"session_meta","payload":{"id":"019ef11c","cwd":"/wt"}}"#,
            r#"{"timestamp":"2026-06-22T20:55:01.000Z","type":"event_msg","payload":{"type":"agent_message","message":"primeira fala","phase":null}}"#,
            r#"{"timestamp":"2026-06-22T20:55:02.000Z","type":"response_item","payload":{"type":"message"}}"#,
            r#"{"timestamp":"2026-06-22T20:56:00.000Z","type":"event_msg","payload":{"type":"agent_message","message":"resumo  do turno","phase":null,"memory_citation":null}}"#,
            r#"{"timestamp":"2026-06-22T20:56:00.100Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"019eafd2","last_agent_message":null,"duration_ms":68320}}"#,
        ]);
        assert_eq!(
            last_assistant_text(&path, 140).as_deref(),
            Some("resumo do turno")
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn prefers_task_complete_last_agent_message_when_present() {
        let path = write_transcript(&[
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"parcial"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"x","last_agent_message":"consolidado","duration_ms":10}}"#,
        ]);
        assert_eq!(
            last_assistant_text(&path, 140).as_deref(),
            Some("consolidado")
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn ignores_codex_events_without_agent_text() {
        let path = write_transcript(&[
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"x"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"x","last_agent_message":null}}"#,
        ]);
        assert!(last_assistant_text(&path, 140).is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reads_only_the_tail_of_large_files() {
        let filler = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"antiga {}"}}]}}}}"#,
            "x".repeat(400)
        );
        let mut lines: Vec<String> = (0..2000).map(|_| filler.clone()).collect();
        lines.push(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"recente"}]}}"#
                .to_string(),
        );
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let path = write_transcript(&refs);
        assert_eq!(last_assistant_text(&path, 140).as_deref(), Some("recente"));
        std::fs::remove_file(&path).unwrap();
    }

    /// O prompt do usuário para o título do aviso: o último texto que ELE
    /// escreveu — não o `tool_result` (que também chega como `user`) nem a
    /// mensagem de meta do Claude. Mascarado antes de cortar.
    #[test]
    fn last_user_prompt_skips_tool_results_and_meta_and_masks_before_cutting() {
        let prompt = format!(
            "{} ghp_{}",
            "y".repeat(55),
            "A1b2C3d4E5".repeat(4).get(..36).unwrap()
        );
        let user = serde_json::json!({"type": "user", "message": {"content": prompt}}).to_string();
        let path = write_transcript(&[
            r#"{"type":"user","message":{"content":"pedido antigo"}}"#,
            &user,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"saída do comando"}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"<local-command-caveat>x</local-command-caveat>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"feito"}]}}"#,
        ]);
        let out = last_user_prompt(&path, 80).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(out.starts_with("yyyy"), "{out}");
        assert!(!out.contains("ghp_"), "meio token vazou: {out}");
        assert!(out.chars().count() <= 80);
    }

    #[test]
    fn last_user_prompt_reads_text_blocks_and_codex_user_message() {
        let path = write_transcript(&[
            r#"{"type":"user","message":{"content":[{"type":"text","text":"corrige  o parser"}]}}"#,
        ]);
        assert_eq!(
            last_user_prompt(&path, 80).as_deref(),
            Some("corrige o parser")
        );
        std::fs::remove_file(&path).unwrap();
        let path = write_transcript(&[
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"roda os testes"}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"rodei"}}"#,
        ]);
        assert_eq!(
            last_user_prompt(&path, 80).as_deref(),
            Some("roda os testes")
        );
        std::fs::remove_file(&path).unwrap();
        assert!(last_user_prompt(Path::new("/nope/x.jsonl"), 80).is_none());
    }
}
