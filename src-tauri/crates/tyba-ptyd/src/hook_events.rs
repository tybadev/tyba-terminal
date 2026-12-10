//! Que eventos de hook o `claude` instalado aceita.
//!
//! Um `--settings` com um evento que o claude não conhece é descartado
//! **inteiro**: nenhum hook roda, o `PreToolUse` do guarda-corpo junto, e o
//! claude segue sem aviso. Medido em 2026-12-10 com as settings reais do
//! TYBA (`claude -p --settings`, hook `SessionStart` como prova): do 2.1.0
//! ao 2.1.77 nenhum hook dispara; do 2.1.78 em diante, todos. Com só
//! [`LEGACY_HOOK_EVENTS`], o 2.1.0 e o 2.1.77 rodam os hooks.
//!
//! Por isso, num claude anterior a [`ALL_HOOK_EVENTS_SINCE`], as settings
//! levam só os eventos antigos: perde-se sinal de monitor (`StopFailure`,
//! `PermissionRequest`, `PostToolUseFailure`, `SubagentStart`), nunca o
//! guarda-corpo. Versão ilegível fica com o conjunto inteiro, como antes.

use serde_json::Value;

/// Primeira versão do Claude Code que aceita todos os eventos do TYBA.
pub const ALL_HOOK_EVENTS_SINCE: (u64, u64, u64) = (2, 1, 78);

/// Os eventos que o claude anterior a [`ALL_HOOK_EVENTS_SINCE`] aceita.
pub const LEGACY_HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "SessionStart",
    "Stop",
    "SessionEnd",
    "Notification",
    "SubagentStop",
    "PreCompact",
];

/// A versão na saída de `claude --version` (`"2.1.341 (Claude Code)"`).
pub fn parse_claude_version(output: &str) -> Option<(u64, u64, u64)> {
    let token = output.split_whitespace().next()?;
    let mut parts = token.split('.').map(|p| p.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Some(a)), Some(Some(b)), Some(Some(c))) => Some((a, b, c)),
        _ => None,
    }
}

/// Se o claude desta saída de `--version` precisa do conjunto antigo.
/// Ilegível é `false`: sem saber, fica o conjunto inteiro, como sempre foi.
pub fn needs_legacy_events(version_output: &str) -> bool {
    parse_claude_version(version_output).is_some_and(|v| v < ALL_HOOK_EVENTS_SINCE)
}

/// Tira das settings todo evento fora de [`LEGACY_HOOK_EVENTS`].
pub fn keep_legacy_events(settings: &mut Value) {
    if let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
        hooks.retain(|event, _| LEGACY_HOOK_EVENTS.contains(&event.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_only_before_2_1_78() {
        assert!(needs_legacy_events("2.1.77 (Claude Code)"));
        assert!(needs_legacy_events("2.1.0 (Claude Code)"));
        assert!(needs_legacy_events("2.0.76"));
        assert!(!needs_legacy_events("2.1.78 (Claude Code)"));
        assert!(!needs_legacy_events("2.1.341 (Claude Code)"));
        assert!(!needs_legacy_events("3.0.0"));
    }

    #[test]
    fn unreadable_version_keeps_every_event() {
        assert!(!needs_legacy_events(""));
        assert!(!needs_legacy_events("claude"));
        assert!(!needs_legacy_events("2.1"));
    }

    #[test]
    fn keeps_the_guard_and_drops_the_new_events() {
        let mut v = json!({
            "hooks": {
                "PreToolUse": [1], "StopFailure": [2], "PermissionRequest": [3],
                "PostToolUseFailure": [4], "SubagentStart": [5], "Stop": [6]
            },
            "statusLine": {"type": "command"}
        });
        keep_legacy_events(&mut v);
        let mut events: Vec<&str> = v["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        events.sort_unstable();
        assert_eq!(events, ["PreToolUse", "Stop"]);
        assert_eq!(v["statusLine"]["type"], "command");
    }
}
