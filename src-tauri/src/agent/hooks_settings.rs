use std::path::Path;

use serde_json::{json, Value};

pub fn hook_command(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let quoted = format!("'{}'", raw.replace('\'', "'\\''"));
    format!("{quoted} _hook")
}

/// Texto que o Claude mostra enquanto o hook do `PreToolUse` roda. Neutro: no
/// fluxo híbrido o amarelo do Claude não espera o TYBA (sai sem decisão, e quem
/// pergunta é o prompt nativo), então "aguardando aprovação" mentiria na
/// maioria das chamadas.
pub const PRE_TOOL_USE_STATUS_MESSAGE: &str = "Conferindo no TYBA…";

pub fn hooks_settings_json(hook_cmd: &str) -> Value {
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 86400,
                    "statusMessage": PRE_TOOL_USE_STATUS_MESSAGE
                }]
            }],
            // Só sinal: o prompt nativo abriu. O core responde `ack` (sem saída)
            // e nunca decide aqui — `allow` aprovaria em nome do usuário.
            "PermissionRequest": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "PostToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            // Ferramenta aprovada que FALHA (exit != 0, erro, interrupção)
            // dispara este, não o `PostToolUse`. Sem ele a linha deduzida
            // fecharia como negada um comando que o usuário aprovou.
            "PostToolUseFailure": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "UserPromptSubmit": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "SessionStart": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "Stop": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "SessionEnd": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            // `agent_needs_input`: um terminal do Claude parou esperando o
            // usuário (pergunta de teammate, aviso do auto mode, sessão em
            // background com o agent view aberto).
            "Notification": [{
                "matcher": "idle_prompt|agent_needs_input",
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "SubagentStart": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            "SubagentStop": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }],
            // Roda NO LUGAR do `Stop` quando o turno acaba por erro da API
            // (rate_limit, authentication_failed, billing_error, overloaded…).
            // Sem matcher de propósito: qualquer tipo encerra o turno, e sem
            // este evento a sessão ficaria "rodando" para sempre. O core
            // traduz o `error` (ver `agent::usage::stop_failure_reason`).
            "StopFailure": [{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": 60
                }]
            }]
        }
    })
}

/// Primeira versão do Claude Code que entende `onFailure: "block"` num hook.
const ON_FAILURE_BLOCK_SINCE: (u64, u64, u64) = (2, 1, 295);

/// Se a saída de `claude --version` (`"2.1.296 (Claude Code)"`) é de uma
/// versão que entende `onFailure: "block"`. Ilegível é `false`: numa versão
/// que não conhece a chave, mandar o campo é aposta, e o gate de hoje
/// continua valendo sem ele.
pub fn supports_on_failure_block(version_output: &str) -> bool {
    let Some(token) = version_output.split_whitespace().next() else {
        return false;
    };
    let mut parts = token.split('.').map(|p| p.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Some(a)), Some(Some(b)), Some(Some(c))) => (a, b, c) >= ON_FAILURE_BLOCK_SINCE,
        _ => false,
    }
}

/// M6-A: dentro do TYBA o gate falha FECHADO. Com `onFailure: "block"` no
/// `PreToolUse`, um hook que não sobe ou não responde (socket sumiu, `tyba`
/// fora do lugar) bloqueia a ferramenta em vez de liberá-la. Só no
/// `PreToolUse`, o evento que decide; os outros hooks são aviso, e travar um
/// `Stop` por falha não protege nada. Nunca vai para config global do Claude
/// — só para o `--settings` da sessão que o TYBA abriu.
pub fn block_pre_tool_use_on_failure(mut settings: Value) -> Value {
    if let Some(entries) = settings
        .pointer_mut("/hooks/PreToolUse")
        .and_then(Value::as_array_mut)
    {
        for entry in entries {
            if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                for hook in hooks {
                    if let Some(hook) = hook.as_object_mut() {
                        hook.insert("onFailure".into(), json!("block"));
                    }
                }
            }
        }
    }
    settings
}

/// O `--settings` de uma sessão do Claude aberta pelo TYBA: os hooks, o
/// `statusLine` do TYBA (ver `agent::statusline`, que devolve a statusline do
/// próprio usuário), e o `onFailure: "block"` no `PreToolUse` quando o
/// `claude` instalado entende a chave. A versão é perguntada uma vez por
/// processo (`claude --version`).
pub fn claude_session_settings(hook_cmd: &str, status_line: Value) -> Value {
    let version = installed_claude_version();
    let blocks = version.is_some_and(supports_on_failure_block);
    let mut settings = compose_session_settings(hook_cmd, blocks, status_line);
    keep_legacy_events_for(version, &mut settings);
    settings
}

/// A saída de `claude --version` do claude instalado, perguntada uma vez por
/// processo. `None` quando não deu para saber.
fn installed_claude_version() -> Option<&'static str> {
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            crate::agent::resolved_binary(&crate::session::AgentRunnerKind::ClaudeCode)
                .and_then(|bin| {
                    std::process::Command::new(bin)
                        .arg("--version")
                        .output()
                        .ok()
                })
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        })
        .as_deref()
}

/// Claude anterior ao 2.1.78 descarta o `--settings` inteiro (guarda-corpo
/// junto) se vê um evento que não conhece: leva só os que ele aceita. Ver
/// [`tyba_ptyd::hook_events`].
fn keep_legacy_events_for(version: Option<&str>, settings: &mut Value) {
    if version.is_some_and(tyba_ptyd::hook_events::needs_legacy_events) {
        tyba_ptyd::hook_events::keep_legacy_events(settings);
    }
}

/// Teto de todo hook do claude digitado (agente livre): o hook só aplica o
/// guarda-corpo e manda o evento ao core sem esperar resposta
/// (`hook_ipc::client::send_and_forget`), então nada ali leva segundos.
pub const OBSERVER_HOOK_TIMEOUT: u64 = 5;

/// O comando do hook do claude digitado: `tyba _hook --observe`. O modo
/// observador nunca devolve a decisão do core; só o guarda-corpo fixo decide.
pub fn observer_hook_command(exe: &Path) -> String {
    format!("{} {}", hook_command(exe), crate::hook_ipc::OBSERVE_FLAG)
}

/// O `--settings` do claude digitado num pane (agente livre): os MESMOS
/// eventos da sessão gerenciada — monitor, conversa, subagentes, status —,
/// mas todo hook com teto curto e sem `onFailure: "block"`. TYBA fechado ou
/// hook quebrado nunca trava o Claude. Sem `statusMessage`: "Conferindo no
/// TYBA…" mentiria, ninguém confere nada.
pub fn observer_session_settings(hook_cmd: &str, status_line: Value) -> Value {
    let mut settings = hooks_settings_json(hook_cmd);
    if let Some(events) = settings
        .pointer_mut("/hooks")
        .and_then(Value::as_object_mut)
    {
        for entries in events.values_mut().filter_map(Value::as_array_mut) {
            for entry in entries {
                if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                    for hook in hooks.iter_mut().filter_map(Value::as_object_mut) {
                        hook.insert("timeout".into(), json!(OBSERVER_HOOK_TIMEOUT));
                        hook.remove("statusMessage");
                    }
                }
            }
        }
    }
    settings["statusLine"] = status_line;
    keep_legacy_events_for(installed_claude_version(), &mut settings);
    settings
}

/// O comando do guarda-corpo do claude aninhado: `tyba _hook --guard-only`.
/// Só o guarda-corpo, sem socket — ver [`guard_only_settings`].
pub fn guard_only_hook_command(exe: &Path) -> String {
    format!("{} {}", hook_command(exe), crate::hook_ipc::GUARD_ONLY_FLAG)
}

/// O `--settings` de um claude aberto DE DENTRO do claude hospedado (o Bash
/// dele, um script, `claude -p`): só o `PreToolUse` do Bash com o
/// guarda-corpo. Nada vai ao core — o aninhado não pode sequestrar o
/// monitor nem a conversa do pane do pai. Sem `onFailure` (falha = sem
/// decisão) e sem `statusMessage`.
/// As ferramentas que o guarda-corpo olha: as de shell e as MCP.
/// O mesmo do `tyba-ptyd _jail` do servidor (mora no crate).
pub use tyba_ptyd::jail::GUARD_MATCHER;

pub fn guard_only_settings(hook_cmd: &str) -> Value {
    json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": GUARD_MATCHER,
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": OBSERVER_HOOK_TIMEOUT
                }]
            }]
        }
    })
}

/// Teto da leitura do `.claude.json`/`settings.json` em [`claude_theme`]: o
/// `.claude.json` cresce com o histórico de projetos (centenas de KB).
const CLAUDE_JSON_MAX: u64 = 4 * 1024 * 1024;

/// O `theme` do Claude Code que o TYBA põe no `--settings` de um claude que
/// ele abre: o tema efetivo do TYBA (`light`), para o claude não desenhar a
/// paleta escura (o padrão dele) sobre o pane claro. Só quando a pessoa não
/// escolheu um: `theme` no `.claude.json` (`$CLAUDE_CONFIG_DIR/.claude.json`,
/// senão `~/.claude.json`) ou no `settings.json` do usuário — o `--settings`
/// passaria por cima dos dois. Arquivo ausente, ilegível ou JSON inválido
/// conta como "não escolheu"; nunca falha. `"auto"` também: é "acompanhar o
/// terminal", e o terminal é o TYBA — e o auto do Claude Code (2.1.353) não
/// segue o fundo do terminal, fica na paleta escura. Só lê: nada é escrito ali.
pub fn claude_theme(config_dir: Option<&Path>, home: &Path, light: bool) -> Option<&'static str> {
    let (global, user_settings) = match config_dir {
        Some(dir) => (dir.join(".claude.json"), dir.join("settings.json")),
        None => (
            home.join(".claude.json"),
            home.join(".claude").join("settings.json"),
        ),
    };
    // Leitura com teto, sem travar em FIFO e só de arquivo comum da pessoa
    // (`fsguard`): isto roda no caminho do spawn. Qualquer falha é "não
    // escolheu".
    let chose = |path: &Path| {
        path.parent()
            .and_then(|dir| crate::config::fsguard::read_linked(dir, path, CLAUDE_JSON_MAX).ok())
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|v| {
                v.get("theme").is_some_and(|t| {
                    !t.is_null() && !t.as_str().is_some_and(|t| t.eq_ignore_ascii_case("auto"))
                })
            })
    };
    if chose(&global) || chose(&user_settings) {
        return None;
    }
    Some(if light { "light" } else { "dark" })
}

/// Põe o [`claude_theme`] no `--settings`; `None` deixa como está.
pub fn with_claude_theme(mut settings: Value, theme: Option<&str>) -> Value {
    if let (Some(theme), Some(obj)) = (theme, settings.as_object_mut()) {
        obj.insert("theme".into(), json!(theme));
    }
    settings
}

/// A montagem, sem a pergunta de versão — testável.
pub fn compose_session_settings(hook_cmd: &str, blocks: bool, status_line: Value) -> Value {
    let mut settings = hooks_settings_json(hook_cmd);
    if blocks {
        settings = block_pre_tool_use_on_failure(settings);
    }
    settings["statusLine"] = status_line;
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_claude_keeps_the_guard_and_loses_only_the_new_events() {
        let mut v = compose_session_settings("x _hook", false, Value::Null);
        keep_legacy_events_for(Some("2.1.77 (Claude Code)"), &mut v);
        let hooks = v["hooks"].as_object().unwrap();
        assert!(hooks.contains_key("PreToolUse"));
        assert!(!hooks.contains_key("StopFailure"));
        assert!(hooks
            .keys()
            .all(|e| tyba_ptyd::hook_events::LEGACY_HOOK_EVENTS.contains(&e.as_str())));

        let mut v = compose_session_settings("x _hook", false, Value::Null);
        let all = v["hooks"].as_object().unwrap().len();
        keep_legacy_events_for(Some("2.1.78 (Claude Code)"), &mut v);
        keep_legacy_events_for(None, &mut v);
        assert_eq!(v["hooks"].as_object().unwrap().len(), all);
    }

    #[test]
    fn on_failure_block_only_from_2_1_295() {
        assert!(supports_on_failure_block("2.1.296 (Claude Code)"));
        assert!(supports_on_failure_block("2.1.295 (Claude Code)"));
        assert!(supports_on_failure_block("2.2.0"));
        assert!(supports_on_failure_block("3.0.0 (Claude Code)"));
        assert!(!supports_on_failure_block("2.1.294 (Claude Code)"));
        assert!(!supports_on_failure_block("1.9.999"));
        assert!(!supports_on_failure_block(""));
        assert!(!supports_on_failure_block("claude version unknown"));
        assert!(!supports_on_failure_block("2.1"));
    }

    #[test]
    fn block_on_failure_touches_only_pre_tool_use() {
        let v = block_pre_tool_use_on_failure(hooks_settings_json("x _hook"));
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"],
            "block"
        );
        for event in ["SessionStart", "Stop", "SessionEnd", "Notification"] {
            assert!(
                v["hooks"][event][0]["hooks"][0].get("onFailure").is_none(),
                "{event} não pode travar por falha"
            );
        }
    }

    #[test]
    fn observer_settings_never_block_and_keep_every_event() {
        let v = observer_session_settings("x _hook --observe", json!({"type": "command"}));
        let full = hooks_settings_json("x _hook --observe");
        let events = |s: &Value| {
            s["hooks"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(events(&v), events(&full), "o monitor precisa de todos");
        for (event, entries) in v["hooks"].as_object().unwrap() {
            for entry in entries.as_array().unwrap() {
                for hook in entry["hooks"].as_array().unwrap() {
                    assert!(hook.get("onFailure").is_none(), "{event} bloqueia");
                    assert_eq!(hook["timeout"], OBSERVER_HOOK_TIMEOUT, "{event}");
                    assert!(
                        hook.get("statusMessage").is_none(),
                        "{event}: ninguém confere nada no TYBA"
                    );
                    assert_eq!(hook["command"], "x _hook --observe");
                }
            }
        }
        assert_eq!(v["statusLine"]["type"], "command");
    }

    #[test]
    fn guard_only_settings_carry_just_the_bash_guard_rail() {
        let cmd = guard_only_hook_command(Path::new("/usr/bin/tyba"));
        assert_eq!(cmd, "'/usr/bin/tyba' _hook --guard-only");
        let v = guard_only_settings(&cmd);
        let events: Vec<_> = v["hooks"].as_object().unwrap().keys().collect();
        assert_eq!(events, ["PreToolUse"]);
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], GUARD_MATCHER);
        let hook = &v["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(hook["command"], cmd);
        assert_eq!(hook["timeout"], OBSERVER_HOOK_TIMEOUT);
        assert!(hook.get("onFailure").is_none());
        assert!(hook.get("statusMessage").is_none());
        assert!(v.get("statusLine").is_none());
    }

    #[test]
    fn observer_hook_command_carries_the_flag() {
        assert_eq!(
            observer_hook_command(Path::new("/usr/bin/tyba")),
            "'/usr/bin/tyba' _hook --observe"
        );
    }

    #[test]
    fn hook_command_quotes_plain_path() {
        assert_eq!(
            hook_command(Path::new("/usr/bin/tyba")),
            "'/usr/bin/tyba' _hook"
        );
    }

    #[test]
    fn hook_command_quotes_path_with_space() {
        assert_eq!(
            hook_command(Path::new("/Apps/My App/tyba")),
            "'/Apps/My App/tyba' _hook"
        );
    }

    #[test]
    fn hook_command_escapes_embedded_single_quote() {
        assert_eq!(
            hook_command(Path::new("/o'brien/tyba")),
            "'/o'\\''brien/tyba' _hook"
        );
    }

    #[test]
    fn root_has_only_hooks_key() {
        let v = hooks_settings_json("x _hook");
        let obj = v.as_object().unwrap();
        assert_eq!(obj.len(), 1);
        assert!(obj.contains_key("hooks"));
    }

    #[test]
    fn all_twelve_events_present() {
        let v = hooks_settings_json("x _hook");
        let hooks = v["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 12);
        for name in [
            "PreToolUse",
            "PermissionRequest",
            "PostToolUse",
            "PostToolUseFailure",
            "UserPromptSubmit",
            "SessionStart",
            "Stop",
            "SessionEnd",
            "Notification",
            "SubagentStart",
            "SubagentStop",
            "StopFailure",
        ] {
            assert!(hooks.contains_key(name), "missing {name}");
        }
    }

    #[test]
    fn pretooluse_shape() {
        let cmd = "x _hook";
        let v = hooks_settings_json(cmd);
        let entry = &v["hooks"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "*");
        let hook = &entry["hooks"][0];
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["command"], cmd);
        assert_eq!(hook["timeout"], 86400);
        assert_eq!(hook["statusMessage"], PRE_TOOL_USE_STATUS_MESSAGE);
    }

    /// O amarelo do Claude não espera o TYBA: a mensagem não pode prometer
    /// uma aprovação que não vai acontecer aqui.
    #[test]
    fn status_message_do_pretooluse_e_neutro() {
        let v = hooks_settings_json("x _hook");
        let msg = v["hooks"]["PreToolUse"][0]["hooks"][0]["statusMessage"]
            .as_str()
            .unwrap()
            .to_lowercase();
        assert!(!msg.contains("aguardando"), "{msg}");
        assert!(!msg.contains("aprova"), "{msg}");
    }

    #[test]
    fn eventos_do_prompt_nativo_tem_a_forma_certa() {
        let cmd = "x _hook";
        let v = hooks_settings_json(cmd);
        for (name, matcher) in [
            ("PermissionRequest", Some("*")),
            ("PostToolUse", Some("*")),
            ("PostToolUseFailure", Some("*")),
            ("UserPromptSubmit", None),
        ] {
            let entry = &v["hooks"][name][0];
            match matcher {
                Some(m) => assert_eq!(entry["matcher"], m, "{name}"),
                None => assert!(entry.get("matcher").is_none(), "{name}"),
            }
            let hooks = entry["hooks"].as_array().unwrap();
            assert_eq!(hooks.len(), 1, "{name}");
            let hook = &hooks[0];
            assert_eq!(hook["type"], "command", "{name}");
            assert_eq!(hook["command"], cmd, "{name}");
            assert_eq!(hook["timeout"], 60, "{name}");
            assert!(hook.get("statusMessage").is_none(), "{name}");
        }
    }

    #[test]
    fn timeout_86400_only_on_pretooluse() {
        let v = hooks_settings_json("x _hook");
        assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 86400);
        for name in [
            "PermissionRequest",
            "PostToolUse",
            "PostToolUseFailure",
            "UserPromptSubmit",
            "SessionStart",
            "Stop",
            "SessionEnd",
            "Notification",
            "SubagentStart",
            "SubagentStop",
        ] {
            assert_eq!(
                v["hooks"][name][0]["hooks"][0]["timeout"], 60,
                "wrong timeout on {name}"
            );
        }
    }

    #[test]
    fn matchers_are_correct() {
        let v = hooks_settings_json("x _hook");
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(v["hooks"]["PermissionRequest"][0]["matcher"], "*");
        assert_eq!(v["hooks"]["PostToolUse"][0]["matcher"], "*");
        assert_eq!(v["hooks"]["PostToolUseFailure"][0]["matcher"], "*");
        assert_eq!(
            v["hooks"]["Notification"][0]["matcher"],
            "idle_prompt|agent_needs_input"
        );
        for name in [
            "UserPromptSubmit",
            "SessionStart",
            "Stop",
            "SessionEnd",
            "SubagentStart",
            "SubagentStop",
        ] {
            assert!(
                v["hooks"][name][0].get("matcher").is_none(),
                "{name} should have no matcher"
            );
        }
    }

    #[test]
    fn matcherless_events_shape() {
        let cmd = "x _hook";
        let v = hooks_settings_json(cmd);
        for name in [
            "SessionStart",
            "Stop",
            "SessionEnd",
            "SubagentStart",
            "SubagentStop",
        ] {
            let hook = &v["hooks"][name][0]["hooks"][0];
            assert_eq!(hook["type"], "command", "{name}");
            assert_eq!(hook["command"], cmd, "{name}");
            assert_eq!(hook["timeout"], 60, "{name}");
        }
    }

    #[test]
    fn notification_shape() {
        let cmd = "x _hook";
        let v = hooks_settings_json(cmd);
        let entry = &v["hooks"]["Notification"][0];
        assert_eq!(entry["matcher"], "idle_prompt|agent_needs_input");
        let hook = &entry["hooks"][0];
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["command"], cmd);
        assert_eq!(hook["timeout"], 60);
    }

    #[test]
    fn status_message_only_on_pretooluse() {
        let v = hooks_settings_json("x _hook");
        for name in [
            "PermissionRequest",
            "PostToolUse",
            "PostToolUseFailure",
            "UserPromptSubmit",
            "SessionStart",
            "Stop",
            "SessionEnd",
            "Notification",
            "SubagentStart",
            "SubagentStop",
        ] {
            assert!(
                v["hooks"][name][0]["hooks"][0]
                    .get("statusMessage")
                    .is_none(),
                "{name} should not carry statusMessage"
            );
        }
    }

    #[test]
    fn stop_failure_sem_matcher_e_sem_bloqueio() {
        let v = block_pre_tool_use_on_failure(hooks_settings_json("x _hook"));
        let entry = &v["hooks"]["StopFailure"][0];
        assert!(entry.get("matcher").is_none());
        let hook = &entry["hooks"][0];
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["command"], "x _hook");
        assert_eq!(hook["timeout"], 60);
        assert!(hook.get("onFailure").is_none());
    }

    #[test]
    fn settings_da_sessao_tem_hooks_e_statusline() {
        let sl = json!({ "type": "command", "command": "'/t' _statusline" });
        let v = compose_session_settings("x _hook", true, sl.clone());
        assert_eq!(v["statusLine"], sl);
        assert!(v["hooks"]["StopFailure"].is_array());
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"],
            "block"
        );
        let v = compose_session_settings("x _hook", false, sl);
        assert!(v["hooks"]["PreToolUse"][0]["hooks"][0]
            .get("onFailure")
            .is_none());
    }

    /// `statusLine` e `StopFailure` são do Claude: a config de hooks do Codex
    /// não ganha nenhum dos dois.
    #[test]
    fn codex_nao_recebe_statusline_nem_stop_failure() {
        let joined = crate::agent::codex_hooks::codex_config_overrides("x _hook").join("\n");
        assert!(!joined.contains("StopFailure"), "{joined}");
        assert!(!joined.contains("statusLine"), "{joined}");
        assert!(!joined.contains("_statusline"), "{joined}");
    }

    /// Fixtures sintéticas, numa pasta temporária: nunca o `.claude.json` real.
    #[test]
    fn claude_theme_follows_tyba_only_when_the_person_never_chose_one() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        // Nada escrito: segue o TYBA.
        assert_eq!(claude_theme(None, h, true), Some("light"));
        assert_eq!(claude_theme(None, h, false), Some("dark"));
        // `.claude.json` sem `theme` (ou com `null`): segue o TYBA.
        std::fs::write(h.join(".claude.json"), r#"{"numStartups":3,"theme":null}"#).unwrap();
        assert_eq!(claude_theme(None, h, true), Some("light"));
        // "auto" (qualquer caixa) é acompanhar o terminal, que é o TYBA: segue o TYBA.
        std::fs::write(h.join(".claude.json"), r#"{"theme":"auto"}"#).unwrap();
        assert_eq!(claude_theme(None, h, true), Some("light"));
        std::fs::write(h.join(".claude.json"), r#"{"theme":"AUTO"}"#).unwrap();
        assert_eq!(claude_theme(None, h, false), Some("dark"));
        // Escolheu light ou dark: nada.
        std::fs::write(h.join(".claude.json"), r#"{"theme":"light"}"#).unwrap();
        assert_eq!(claude_theme(None, h, false), None);
        std::fs::write(h.join(".claude.json"), r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(claude_theme(None, h, true), None);
        // Escolheu no `.claude.json`: nada.
        std::fs::write(h.join(".claude.json"), r#"{"theme":"dark-daltonized"}"#).unwrap();
        assert_eq!(claude_theme(None, h, true), None);
        // Arquivo quebrado conta como "não escolheu", sem erro.
        std::fs::write(h.join(".claude.json"), "{ quebrado").unwrap();
        assert_eq!(claude_theme(None, h, true), Some("light"));
        // Escolheu no `settings.json` do usuário: nada.
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        std::fs::write(h.join(".claude/settings.json"), r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(claude_theme(None, h, true), None);
    }

    #[test]
    fn claude_theme_reads_the_config_dir_of_the_profile() {
        let home = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        // O de casa escolheu; o perfil (`CLAUDE_CONFIG_DIR`) não: vale o perfil.
        std::fs::write(home.path().join(".claude.json"), r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(
            claude_theme(Some(profile.path()), home.path(), true),
            Some("light")
        );
        std::fs::write(profile.path().join(".claude.json"), r#"{"theme":"light"}"#).unwrap();
        assert_eq!(claude_theme(Some(profile.path()), home.path(), false), None);
    }

    #[test]
    fn the_theme_is_one_more_key_and_the_hooks_stay_the_same() {
        let settings = compose_session_settings("x _hook --observe", false, Value::Null);
        let themed = with_claude_theme(settings.clone(), Some("light"));
        assert_eq!(themed["theme"], "light");
        assert_eq!(themed["hooks"], settings["hooks"]);
        assert_eq!(with_claude_theme(settings.clone(), None), settings);
    }

    #[cfg(unix)]
    #[test]
    fn claude_theme_never_reads_a_fifo_or_a_link_to_a_device() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        // FIFO no lugar do `.claude.json`: não trava, conta como "não escolheu".
        let fifo = std::ffi::CString::new(h.join(".claude.json").to_str().unwrap()).unwrap();
        // SAFETY: caminho C válido; mkfifo não tem outra pré-condição.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(claude_theme(None, h, true), Some("light"));
        // Symlink para um dispositivo (`/dev/zero`) no `settings.json`: idem.
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", h.join(".claude/settings.json")).unwrap();
        assert_eq!(claude_theme(None, h, false), Some("dark"));
        // Symlink para um arquivo comum da pessoa (dotfiles) continua valendo.
        let dotfiles = tempfile::tempdir().unwrap();
        let real = dotfiles.path().join("settings.json");
        std::fs::write(&real, r#"{"theme":"light"}"#).unwrap();
        std::fs::remove_file(h.join(".claude/settings.json")).unwrap();
        std::os::unix::fs::symlink(&real, h.join(".claude/settings.json")).unwrap();
        assert_eq!(claude_theme(None, h, true), None);
    }
}
