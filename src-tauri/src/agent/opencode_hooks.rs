//! Hooks do OpenCode (b6, PR 2): um plugin JS por sessão, entregue por
//! `OPENCODE_CONFIG_DIR` — uma pasta de config a mais que o OpenCode soma à
//! global e à do projeto, sem mexer em nenhum arquivo do dono.
//!
//! Conferido no `opencode` 1.17.13 instalado (tipos de `@opencode-ai/plugin`
//! e `@opencode-ai/sdk` da mesma versão, e o bundle do binário):
//! - cada pasta de config carrega `{plugin,plugins}/*.{ts,js}`, e a de
//!   `OPENCODE_CONFIG_DIR` entra por último, somada às outras;
//! - o hook `event` recebe `session.status` (`busy`/`idle`), `session.idle`,
//!   `session.error` e `session.created` (`info.parentID` na sessão filha);
//! - `tool.execute.before(input: {tool, sessionID, callID}, output: {args})`
//!   que lança exceção recusa a ferramenta, e o texto vai ao modelo como
//!   resultado dela;
//! - `OPENCODE_PURE` (e `--pure`) desliga os plugins de fora — e com eles o
//!   guarda-corpo —, então sai do env do agente.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A pasta de config a mais do OpenCode.
pub const CONFIG_DIR_ENV: &str = "OPENCODE_CONFIG_DIR";

/// O que sai do env do OpenCode: rodar sem plugins de fora.
const ENV_REMOVE: &[&str] = &["OPENCODE_PURE"];

/// A pasta de config dentro do runtime dir (0700) da sessão.
const CONFIG_DIR: &str = "opencode";
const PLUGINS_DIR: &str = "plugins";
const PLUGIN_FILE: &str = "tyba.js";

const PLUGIN_SOURCE: &str = include_str!("opencode_plugin.js");
const EXE_PLACEHOLDER: &str = "\"__TYBA_EXE__\"";

/// A pasta que vai em [`CONFIG_DIR_ENV`] para a sessão deste runtime dir.
pub fn config_dir(runtime: &Path) -> PathBuf {
    runtime.join(CONFIG_DIR)
}

/// O plugin com o caminho deste executável. O literal JSON também é string
/// JS válida: aspas, barras e controle saem escapados.
pub fn plugin_source(exe: &Path) -> String {
    let literal = serde_json::to_string(&exe.to_string_lossy()).unwrap_or_default();
    PLUGIN_SOURCE.replacen(EXE_PLACEHOLDER, &literal, 1)
}

/// Grava o plugin no runtime dir da sessão (pastas 0700, arquivo 0600).
/// Sem ele o OpenCode subiria sem o guarda-corpo, então quem chama não sobe.
pub fn install(runtime: &Path, exe: &Path) -> Result<PathBuf, String> {
    let dir = config_dir(runtime);
    let plugins = dir.join(PLUGINS_DIR);
    for d in [&dir, &plugins] {
        crate::session::create_private_dir(d)
            .and_then(|_| crate::session::verify_private_dir(d))
            .map_err(|e| format!("pasta do plugin do OpenCode: {e}"))?;
    }
    crate::session::write_private(&plugins, PLUGIN_FILE, &plugin_source(exe))
        .map_err(|e| format!("escrita do plugin do OpenCode: {e}"))?;
    Ok(dir)
}

/// O env do OpenCode: a pasta do plugin e nada que desligue plugins.
pub fn apply_env(env: &mut HashMap<String, String>, config_dir: &Path) {
    for key in ENV_REMOVE {
        env.remove(*key);
    }
    env.insert(
        CONFIG_DIR_ENV.into(),
        config_dir.to_string_lossy().into_owned(),
    );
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
    #[test]
    fn plugin_events_map_to_the_turn_signals() {
        for (name, signal) in [
            ("SessionStart", AgentSignal::Ready),
            ("UserPromptSubmit", AgentSignal::Working),
            ("PreToolUse", AgentSignal::Working),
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
        assert_eq!(
            status_for(&signal_for("UserPromptSubmit", None).unwrap()),
            Some(SessionStatus::Running)
        );
        assert_eq!(
            status_for(&signal_for("Stop", None).unwrap()),
            Some(SessionStatus::Idle { summary: None })
        );
        // Os eventos do OpenCode que o plugin escuta (nomes conferidos nos
        // tipos do SDK 1.17.13).
        for event in [
            "\"session.status\"",
            "\"session.idle\"",
            "\"session.error\"",
            "\"session.created\"",
            "\"tool.execute.before\"",
        ] {
            assert!(PLUGIN_SOURCE.contains(event), "{event}");
        }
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
            let out = guard_rail_output(&payload(command)).unwrap_or_default();
            let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
            assert_eq!(
                v["hookSpecificOutput"]["permissionDecision"], "deny",
                "{command}"
            );
        }
        for command in ["git status", "gh pr view 12", "git push origin feat"] {
            assert_eq!(guard_rail_output(&payload(command)), None, "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_a_private_plugin_in_the_session_dir() {
        use std::os::unix::fs::PermissionsExt;
        let runtime = tempfile::TempDir::new().unwrap();
        let dir = install(runtime.path(), Path::new("/usr/bin/tyba")).unwrap();
        assert_eq!(dir, runtime.path().join("opencode"));
        let file = dir.join("plugins").join("tyba.js");
        let body = std::fs::read_to_string(&file).unwrap();
        assert!(body.contains(r#"const TYBA = "/usr/bin/tyba";"#));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("plugins")), 0o700);
        // Regravar (retomar no mesmo runtime dir) não falha.
        install(runtime.path(), Path::new("/usr/bin/tyba")).unwrap();
    }

    #[test]
    fn env_points_at_the_plugin_and_drops_pure_mode() {
        let mut env = HashMap::from([
            ("OPENCODE_PURE".to_string(), "1".to_string()),
            (CONFIG_DIR_ENV.to_string(), "/dono/opencode".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]);
        apply_env(&mut env, Path::new("/tmp/tyba-x/opencode"));
        assert_eq!(env.get(CONFIG_DIR_ENV).unwrap(), "/tmp/tyba-x/opencode");
        assert!(!env.contains_key("OPENCODE_PURE"));
        assert_eq!(env.get("PATH").unwrap(), "/usr/bin");
    }
}
