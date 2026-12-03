//! Hooks do OpenCode (b6, PR 2): um plugin JS do TYBA, entregue por
//! `OPENCODE_CONFIG_CONTENT` — a config inline que o OpenCode soma à global e
//! à do projeto —, sem mexer em nenhum arquivo nem pasta de config do dono.
//!
//! Conferido no `opencode` 1.17.13 instalado (tipos de `@opencode-ai/plugin`
//! e `@opencode-ai/sdk` da mesma versão, e o bundle do binário):
//! - `{"plugin": ["file:///…/tyba.js"]}` no `OPENCODE_CONFIG_CONTENT` carrega
//!   o arquivo direto, sem `npm install` nem `node_modules` ao lado dele;
//! - o hook `event` recebe `session.status` (`busy`/`idle`), `session.idle`,
//!   `session.error`, `session.created` (`info.parentID` na sessão filha) e
//!   `permission.asked`/`permission.replied`;
//! - `tool.execute.before(input: {tool, sessionID, callID}, output: {args})`
//!   que lança exceção recusa a ferramenta, e o texto vai ao modelo como
//!   resultado dela; ferramenta MCP chega como `<servidor>_<ferramenta>`;
//! - `OPENCODE_PURE` (e `--pure`) desliga os plugins de fora — e com eles o
//!   guarda-corpo —, então sai do env do agente.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A config inline do OpenCode, somada às outras.
pub const CONFIG_CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// O que sai do env do OpenCode: rodar sem plugins de fora.
const ENV_REMOVE: &[&str] = &["OPENCODE_PURE"];

/// A pasta privada (0700) do TYBA onde o plugin mora, uma por perfil e
/// usuário, regravada a cada sessão: nada por sessão para limpar.
const PLUGIN_DIR: &str = "opencode";

const PLUGIN_SOURCE: &str = include_str!("opencode_plugin.js");
const EXE_PLACEHOLDER: &str = "\"__TYBA_EXE__\"";

/// O plugin com o caminho deste executável. O literal JSON também é string
/// JS válida: aspas, barras e controle saem escapados.
pub fn plugin_source(exe: &Path) -> String {
    let literal = serde_json::to_string(&exe.to_string_lossy()).unwrap_or_default();
    PLUGIN_SOURCE.replacen(EXE_PLACEHOLDER, &literal, 1)
}

/// Um arquivo por executável: dois TYBA do mesmo perfil (builds em pastas
/// diferentes) não trocam o caminho um do outro.
fn plugin_file_name(exe: &Path) -> String {
    use sha2::Digest;
    let hash = format!(
        "{:x}",
        sha2::Sha256::digest(exe.to_string_lossy().as_bytes())
    );
    format!("tyba-{}.js", &hash[..12])
}

/// Grava o plugin em `dir` (arquivo 0600, troca atômica) e devolve o caminho.
pub(crate) fn install_in(dir: &Path, exe: &Path) -> Result<PathBuf, String> {
    let name = plugin_file_name(exe);
    crate::session::write_private(dir, &name, &plugin_source(exe))
        .map_err(|e| format!("escrita do plugin do OpenCode: {e}"))?;
    Ok(dir.join(name))
}

/// `OPENCODE_CONFIG_CONTENT` com o plugin somado ao `plugin` que o dono já
/// tenha nele. Conteúdo que não é objeto JSON recusa: sobrescrever perderia
/// a config do dono, e ignorar subiria o OpenCode sem o guarda-corpo.
pub fn config_content(existing: Option<&str>, plugin: &Path) -> Result<String, String> {
    let mut config = match existing.map(str::trim).filter(|s| !s.is_empty()) {
        None => Value::Object(Default::default()),
        Some(text) => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| format!("{CONFIG_CONTENT_ENV} do ambiente não é um objeto JSON"))?,
    };
    let url = Value::String(crate::lsp::uri::from_path(plugin));
    match config.get_mut("plugin") {
        None => {
            config["plugin"] = Value::Array(vec![url]);
        }
        Some(Value::Array(list)) => list.push(url),
        Some(_) => return Err(format!("`plugin` do {CONFIG_CONTENT_ENV} não é uma lista")),
    }
    Ok(config.to_string())
}

/// O env do OpenCode: o plugin na config inline e nada que desligue plugins.
pub fn apply_env(env: &mut HashMap<String, String>, plugin: &Path) -> Result<(), String> {
    for key in ENV_REMOVE {
        env.remove(*key);
    }
    let content = config_content(env.get(CONFIG_CONTENT_ENV).map(String::as_str), plugin)?;
    env.insert(CONFIG_CONTENT_ENV.into(), content);
    Ok(())
}

/// Grava o plugin e o põe no env do agente. Sem ele o OpenCode subiria sem o
/// guarda-corpo, então quem chama não sobe.
pub fn prepare(env: &mut HashMap<String, String>, exe: &Path) -> Result<(), String> {
    let dir = crate::session::integration_dir(PLUGIN_DIR)
        .map_err(|e| format!("pasta do plugin do OpenCode: {e}"))?;
    let plugin = install_in(&dir, exe)?;
    apply_env(env, &plugin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::guard_rail::guard_rail_output;
    use crate::session::SessionStatus;
    use crate::status::agent_events::{signal_for, status_for, AgentSignal};
    use serde_json::json;

    #[test]
    fn plugin_calls_this_exe_in_observer_mode() {
        let src = plugin_source(Path::new("/Apps/TYBA Dev.app/tyba"));
        assert!(src.contains(r#"const TYBA = "/Apps/TYBA Dev.app/tyba";"#));
        assert!(src.contains(r#"["_hook", "--observe"]"#));
        assert!(!src.contains("__TYBA_EXE__"));
        // Caminho com aspas e barra invertida não fecha a string JS.
        let odd = plugin_source(Path::new(r#"/x/"a\b"#));
        assert!(odd.contains(r#"const TYBA = "/x/\"a\\b";"#));
    }

    /// O plugin é pequeno e sem dependência: só o `node:child_process`.
    #[test]
    fn plugin_has_no_dependencies() {
        let imports: Vec<&str> = PLUGIN_SOURCE
            .lines()
            .filter(|l| l.trim_start().starts_with("import "))
            .collect();
        assert_eq!(
            imports,
            vec![r#"import { spawn, spawnSync } from "node:child_process";"#]
        );
        assert!(!PLUGIN_SOURCE.contains("require("));
    }

    /// Cada nome que o plugin manda é um evento que o handler já entende,
    /// com o efeito do turno: `UserPromptSubmit` abre (`Running`) e `Stop`
    /// fecha (`Idle`) — é o `Idle` que fecha o turno do nó (`turn_state`).
    /// O `PermissionRequest` não tem sinal: o roteamento do agente livre o
    /// leva ao aviso de pedido (`NativePrompt`), como o do Claude.
    #[test]
    fn plugin_events_map_to_the_turn_signals() {
        for (name, signal) in [
            ("SessionStart", AgentSignal::Ready),
            ("UserPromptSubmit", AgentSignal::Working),
            ("PreToolUse", AgentSignal::Working),
            ("PostToolUse", AgentSignal::Working),
            ("Stop", AgentSignal::TurnEnded),
            ("StopFailure", AgentSignal::TurnFailed),
            ("Interrupt", AgentSignal::Interrupted),
        ] {
            assert!(
                PLUGIN_SOURCE.contains(&format!("\"{name}\"")),
                "o plugin não manda {name}"
            );
            assert_eq!(signal_for(name, None), Some(signal), "{name}");
        }
        assert!(PLUGIN_SOURCE.contains("\"PermissionRequest\""));
        assert_eq!(
            status_for(&signal_for("UserPromptSubmit", None).unwrap()),
            Some(SessionStatus::Running)
        );
        assert_eq!(
            status_for(&signal_for("Stop", None).unwrap()),
            Some(SessionStatus::Idle { summary: None })
        );
        // Os eventos do OpenCode que o plugin escuta (nomes conferidos nos
        // tipos do SDK 1.17.13 e no bundle do binário).
        for event in [
            "\"session.status\"",
            "\"session.idle\"",
            "\"session.error\"",
            "\"session.created\"",
            "\"permission.asked\"",
            "\"permission.replied\"",
            "\"tool.execute.before\"",
            "\"ContextOverflowError\"",
            "\"MessageAbortedError\"",
        ] {
            assert!(PLUGIN_SOURCE.contains(event), "{event}");
        }
    }

    fn deny(payload: &Value) -> bool {
        let out = guard_rail_output(payload).unwrap_or_default();
        let v: Value = serde_json::from_str(&out).unwrap_or_default();
        v["hookSpecificOutput"]["permissionDecision"] == "deny"
    }

    /// O payload que o plugin monta no `tool.execute.before` da ferramenta
    /// `bash` (forma sintética do `output.args` do OpenCode) passa pelo
    /// mesmo guarda-corpo do Claude e do Codex.
    #[test]
    fn opencode_bash_payload_hits_the_guard_rail() {
        let payload = |command: &str| {
            json!({
                "hook_event_name": "PreToolUse",
                "session_id": "ses_sintetico",
                "cwd": "/wt",
                "tool_name": "bash",
                "tool_input": {"command": command, "description": "x"},
                "tyba_runner": "opencode",
            })
        };
        for command in [
            "gh pr merge 12 --squash",
            "glab mr merge 3",
            "gh pr review 12 --approve",
            "gh api -X PUT repos/o/r/pulls/12/merge",
            "git push --no-verify origin feat",
            "git -c core.hooksPath=/dev/null push",
            "GIT_CONFIG_COUNT=0 git push origin main",
        ] {
            assert!(deny(&payload(command)), "{command}");
        }
        for command in ["git status", "gh pr view 12", "git push origin feat"] {
            assert_eq!(guard_rail_output(&payload(command)), None, "{command}");
        }
    }

    /// Ferramenta MCP no OpenCode é `<servidor>_<ferramenta>` (nomes
    /// sintéticos): merge, aprovação e escrita na main pelo MCP recusam; as
    /// ferramentas próprias dele passam.
    #[test]
    fn opencode_mcp_tools_hit_the_guard_rail() {
        let payload = |tool: &str, input: Value| {
            json!({
                "hook_event_name": "PreToolUse",
                "session_id": "ses_sintetico",
                "cwd": "/wt",
                "tool_name": tool,
                "tool_input": input,
                "tyba_runner": "opencode",
            })
        };
        for (tool, input) in [
            ("github_merge_pull_request", json!({"pullNumber": 1})),
            ("gitlab_merge_merge_request", json!({"iid": 3})),
            ("gitlab_approve_merge_request", json!({"iid": 3})),
            (
                "github_create_pull_request_review",
                json!({"event": "APPROVE"}),
            ),
            ("github_push_files", json!({"branch": "main"})),
            ("github_push_files", json!({})),
        ] {
            assert!(deny(&payload(tool, input.clone())), "{tool} {input}");
        }
        for (tool, input) in [
            ("read", json!({"filePath": "/wt/a.rs"})),
            ("edit", json!({"filePath": "/wt/a.rs"})),
            ("write", json!({"filePath": "/wt/a.rs"})),
            ("github_push_files", json!({"branch": "feat/x"})),
            ("github_get_pull_request", json!({})),
        ] {
            assert_eq!(guard_rail_output(&payload(tool, input)), None, "{tool}");
        }
    }

    #[test]
    fn plugin_marks_its_payloads_as_opencode() {
        assert!(PLUGIN_SOURCE.contains(r#"tyba_runner: "opencode""#));
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_a_private_plugin_per_exe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let file = install_in(dir.path(), Path::new("/usr/bin/tyba")).unwrap();
        assert_eq!(file.parent(), Some(dir.path()));
        let body = std::fs::read_to_string(&file).unwrap();
        assert!(body.contains(r#"const TYBA = "/usr/bin/tyba";"#));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Regravar (sessão seguinte) não falha nem cria outro arquivo.
        assert_eq!(
            install_in(dir.path(), Path::new("/usr/bin/tyba")).unwrap(),
            file
        );
        let other = install_in(dir.path(), Path::new("/outro/tyba")).unwrap();
        assert_ne!(other, file);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn concurrent_installs_all_succeed_with_the_whole_plugin() {
        let dir = tempfile::TempDir::new().unwrap();
        let exe = Path::new("/usr/bin/tyba");
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|_| s.spawn(|| install_in(dir.path(), exe)))
                .collect();
            for h in handles {
                h.join().unwrap().unwrap();
            }
        });
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files.len(), 1, "{files:?}");
        let body = std::fs::read_to_string(dir.path().join(&files[0])).unwrap();
        assert_eq!(body, plugin_source(exe));
    }

    #[test]
    fn env_adds_the_plugin_and_drops_pure_mode() {
        let mut env = HashMap::from([
            ("OPENCODE_PURE".to_string(), "1".to_string()),
            (
                "OPENCODE_CONFIG_DIR".to_string(),
                "/dono/opencode".to_string(),
            ),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]);
        apply_env(&mut env, Path::new("/tmp/tyba opencode/tyba-x.js")).unwrap();
        let content: Value = serde_json::from_str(&env[CONFIG_CONTENT_ENV]).unwrap();
        assert_eq!(
            content,
            json!({"plugin": ["file:///tmp/tyba%20opencode/tyba-x.js"]})
        );
        assert!(!env.contains_key("OPENCODE_PURE"));
        // A pasta de config do dono fica como está.
        assert_eq!(env["OPENCODE_CONFIG_DIR"], "/dono/opencode");
        assert_eq!(env["PATH"], "/usr/bin");
    }

    /// A config inline do dono é somada, nunca trocada.
    #[test]
    fn owner_config_content_is_merged() {
        let plugin = Path::new("/p/tyba.js");
        let owner = r#"{"model":"x/y","plugin":["dono-plugin"]}"#;
        let merged: Value =
            serde_json::from_str(&config_content(Some(owner), plugin).unwrap()).unwrap();
        assert_eq!(
            merged,
            json!({"model": "x/y", "plugin": ["dono-plugin", "file:///p/tyba.js"]})
        );
        let merged: Value =
            serde_json::from_str(&config_content(Some(r#"{"model":"x/y"}"#), plugin).unwrap())
                .unwrap();
        assert_eq!(
            merged,
            json!({"model": "x/y", "plugin": ["file:///p/tyba.js"]})
        );
        assert_eq!(
            config_content(Some("  "), plugin).unwrap(),
            r#"{"plugin":["file:///p/tyba.js"]}"#
        );
    }

    /// Config inline ilegível: a sessão não sobe, com o motivo.
    #[test]
    fn unreadable_owner_config_content_fails_the_spawn() {
        let plugin = Path::new("/p/tyba.js");
        for bad in ["{model:", "[1]", "\"x\"", r#"{"plugin":"um"}"#] {
            let mut env = HashMap::from([(CONFIG_CONTENT_ENV.to_string(), bad.to_string())]);
            let err = apply_env(&mut env, plugin).unwrap_err();
            assert!(err.contains(CONFIG_CONTENT_ENV), "{bad}: {err}");
            assert_eq!(env[CONFIG_CONTENT_ENV], bad, "não sobrescreve");
        }
    }
}
