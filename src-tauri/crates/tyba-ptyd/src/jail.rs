//! `tyba-ptyd _jail -- <args>` e `tyba-ptyd _codex -- <args>`: o `claude` e
//! o `codex` digitados numa sessão remota (SSH fase 2, bloco 6). O shim do
//! rc e os da pasta `agent-<id>` chegam aqui.
//!
//! - `_jail` classifica pelo mesmo [`route`] do app. Sessão de agente sobe o
//!   claude de verdade com `--settings '<json>'` inline ([`observer_settings`]):
//!   o `tyba-ptyd _hook --observe` no guarda-corpo e nos eventos que mudam o
//!   estado da aba. As flags que tirariam esses hooks (`--bare`,
//!   `--settings`...) são recusadas. Um claude aberto de DENTRO desse
//!   (`TYBA_HOSTED=1`, o Bash dele, `claude -p`) ganha só o guarda-corpo
//!   ([`guard_only_settings`]), como o aninhado local: nunca manda `Stop` ou
//!   `SessionEnd` em nome da aba do pai.
//! - `_codex` só passa (decisão 4): o `pre-push` já vem pelo `core.hooksPath`
//!   do env da sessão.
//!
//! Os dois acham o binário de verdade no `PATH` pulando toda pasta de agente
//! do TYBA ([`is_agent_dir`]), como o shim do bloco 5; sem ele, erro claro e
//! 127 (decisão 11: nunca trava). Os args do usuário viajam como argv, nunca
//! por shell.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::claude_cli::{route, ClaudeRoute};

/// As ferramentas que o guarda-corpo olha: as de shell e as MCP. O mesmo do
/// app (`agent::hooks_settings::GUARD_MATCHER`, que reexporta este).
pub const GUARD_MATCHER: &str = "Bash|PowerShell|mcp__.*";

/// Os `Notification` que mudam o estado da aba (ver [`crate::hook::changes_state`]).
pub const NOTIFICATION_MATCHER: &str = "idle_prompt|agent_needs_input";

/// Teto de cada hook, como o do claude digitado no local
/// (`OBSERVER_HOOK_TIMEOUT`): o hook espera o daemon no máximo
/// [`crate::hook::SEND_DEADLINE`], então nada ali leva segundos.
pub const HOOK_TIMEOUT: u64 = 5;

/// Marca o claude que o `_jail` subiu, como o `TYBA_HOSTED` do local: um
/// claude aberto de dentro dele é aninhado.
pub const HOSTED_ENV: &str = "TYBA_HOSTED";

/// Os eventos do `--settings` da sessão e o matcher de cada um. O
/// `PreToolUse` só nas ferramentas do guarda-corpo (ele segura a ferramenta
/// até o hook sair; as outras já dão `Working` pelo `PostToolUse`). O
/// `PermissionRequest` com `*`: sem ele o card de permissão remoto nunca
/// acende, porque o hook descarta o `Notification` `permission_prompt`.
/// Fica de fora o `Interrupt` do [`crate::hook::changes_state`]: o claude
/// instalado (2.1.339) não o conhece, e um evento desconhecido arrisca a
/// validação das settings inteiras. Um teste amarra esta lista ao
/// `changes_state`.
pub const OBSERVED_EVENTS: &[(&str, Option<&str>)] = &[
    ("PreToolUse", Some(GUARD_MATCHER)),
    ("PermissionRequest", Some("*")),
    ("PostToolUse", Some("*")),
    ("PostToolUseFailure", Some("*")),
    ("UserPromptSubmit", None),
    ("SessionStart", None),
    ("Stop", None),
    ("StopFailure", None),
    ("SessionEnd", None),
    ("Notification", Some(NOTIFICATION_MATCHER)),
    ("SubagentStart", None),
    ("SubagentStop", None),
    ("PreCompact", None),
];

/// `'<bin>' _hook <flag>`, com o caminho entre aspas simples para o `sh` do
/// claude (aspas simples dentro viram `'\''`).
pub fn hook_command(bin: &Path, flag: &str) -> String {
    let raw = bin.to_string_lossy();
    format!("'{}' _hook {flag}", raw.replace('\'', "'\\''"))
}

fn entry(command: &str, matcher: Option<&str>) -> Value {
    let mut entry = Map::new();
    if let Some(matcher) = matcher {
        entry.insert("matcher".into(), json!(matcher));
    }
    entry.insert(
        "hooks".into(),
        json!([{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT }]),
    );
    Value::Object(entry)
}

/// O `--settings` da sessão de agente: [`OBSERVED_EVENTS`] com
/// `tyba-ptyd _hook --observe`.
pub fn observer_settings(bin: &Path) -> Value {
    let command = hook_command(bin, "--observe");
    let hooks: Map<String, Value> = OBSERVED_EVENTS
        .iter()
        .map(|(event, matcher)| (event.to_string(), json!([entry(&command, *matcher)])))
        .collect();
    json!({ "hooks": hooks })
}

/// O `--settings` do claude aninhado: só o `PreToolUse` do guarda-corpo,
/// com `tyba-ptyd _hook --guard-only` (não fala com o daemon).
pub fn guard_only_settings(bin: &Path) -> Value {
    let command = hook_command(bin, "--guard-only");
    json!({ "hooks": { "PreToolUse": [entry(&command, Some(GUARD_MATCHER))] } })
}

/// Pasta de agente do TYBA no servidor (`*/.tyba/remote-server/agent-*`, o
/// mesmo `case` do shim): o `claude` dela é o shim, nunca o de verdade.
pub fn is_agent_dir(dir: &Path) -> bool {
    dir.to_string_lossy()
        .contains("/.tyba/remote-server/agent-")
}

/// O primeiro `name` executável do `PATH`, só em entradas absolutas e
/// fora das pastas de agente.
pub fn find_real(
    name: &str,
    path: Option<&std::ffi::OsStr>,
    is_executable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute() && !is_agent_dir(dir))
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

/// O que o `_jail` faz com o argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JailPlan {
    /// Recusado, com o motivo.
    Refuse(String),
    /// Sobe o claude de verdade com estes args. `hosted`: leva
    /// [`HOSTED_ENV`]. `warn`: aviso no terminal antes.
    Exec {
        args: Vec<OsString>,
        hosted: bool,
        warn: Option<&'static str>,
    },
}

/// A decisão do `_jail`, pura. `nested`: já dentro de um claude que o
/// `_jail` subiu. `bin`: o `tyba-ptyd` dos hooks; `None` (não deu para
/// saber) sobe o claude cru com aviso, nunca trava.
pub fn plan(args: &[OsString], bin: Option<&Path>, nested: bool) -> JailPlan {
    plan_for(args, bin, nested, false)
}

/// Como [`plan`]; `legacy`: o claude do servidor é anterior a
/// [`crate::hook_events::ALL_HOOK_EVENTS_SINCE`] e as settings da sessão
/// levam só os eventos que ele aceita (senão ele descarta todas, guarda-corpo
/// junto).
pub fn plan_for(args: &[OsString], bin: Option<&Path>, nested: bool, legacy: bool) -> JailPlan {
    let words: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let with = |settings: Value| {
        let mut out = vec![OsString::from("--settings"), settings.to_string().into()];
        out.extend(args.iter().cloned());
        out
    };
    let raw = |warn| JailPlan::Exec {
        args: args.to_vec(),
        hosted: false,
        warn,
    };
    let route = route(&words);
    if nested {
        // O aninhado local (`claude_cli::nested_args`): só a sessão ganha o
        // guarda-corpo; o resto segue intacto, inclusive as flags proibidas
        // (limite conhecido, o mesmo do local).
        return match (route, bin) {
            (ClaudeRoute::Host, Some(bin)) => JailPlan::Exec {
                args: with(guard_only_settings(bin)),
                hosted: false,
                warn: None,
            },
            _ => raw(None),
        };
    }
    match route {
        ClaudeRoute::Forbidden(reason) => JailPlan::Refuse(reason),
        ClaudeRoute::Passthrough => raw(None),
        ClaudeRoute::Ungated => raw(Some(
            "tyba: sessão em segundo plano roda fora da aba, sem os hooks do TYBA.",
        )),
        ClaudeRoute::Host => match bin {
            Some(bin) => JailPlan::Exec {
                args: with({
                    let mut settings = observer_settings(bin);
                    if legacy {
                        crate::hook_events::keep_legacy_events(&mut settings);
                    }
                    settings
                }),
                hosted: true,
                warn: None,
            },
            None => raw(Some(
                "tyba: o TYBA não achou o próprio binário; o claude roda sem os hooks do TYBA.",
            )),
        },
    }
}

/// Os args depois do modo, sem o `--` da frente.
#[cfg(any(unix, test))]
fn user_args(args: &[OsString]) -> &[OsString] {
    match args.first() {
        Some(first) if first == "--" => &args[1..],
        _ => args,
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `exec` do `name` de verdade; só volta se não achou (127) ou o `exec`
/// falhou (126).
#[cfg(unix)]
fn exec_real(name: &str, mode: &str, args: &[OsString], hosted: bool) -> i32 {
    use std::os::unix::process::CommandExt;

    let Some(real) = find_real(
        name,
        std::env::var_os("PATH").as_deref(),
        is_executable_file,
    ) else {
        eprintln!("tyba-ptyd {mode}: {name} não encontrado no PATH");
        return 127;
    };
    let mut cmd = std::process::Command::new(real);
    cmd.args(args);
    if hosted {
        // Um `export CLAUDE_CODE_SIMPLE=1` no rc do servidor poria o claude
        // em modo bare, sem os hooks do `--settings`: saem, como no app.
        for key in crate::claude_cli::HOOK_DISABLING_ENV {
            cmd.env_remove(key);
        }
        cmd.env(HOSTED_ENV, "1");
    }
    let err = cmd.exec();
    eprintln!("tyba-ptyd {mode}: exec de {name} falhou: {err}");
    126
}

/// Pergunta `--version` ao claude de verdade do `PATH`. Qualquer falha é
/// `false`: fica o conjunto inteiro de eventos, como antes.
#[cfg(unix)]
fn real_claude_needs_legacy() -> bool {
    find_real(
        "claude",
        std::env::var_os("PATH").as_deref(),
        is_executable_file,
    )
    .and_then(|real| {
        std::process::Command::new(real)
            .arg("--version")
            .output()
            .ok()
    })
    .filter(|out| out.status.success())
    .is_some_and(|out| {
        crate::hook_events::needs_legacy_events(&String::from_utf8_lossy(&out.stdout))
    })
}

/// `tyba-ptyd _jail -- <args>`.
#[cfg(unix)]
pub fn run_jail(args: &[OsString]) -> i32 {
    let nested = std::env::var_os(HOSTED_ENV).is_some_and(|v| v == "1");
    let bin = std::env::current_exe().ok();
    match plan_for(
        user_args(args),
        bin.as_deref(),
        nested,
        real_claude_needs_legacy(),
    ) {
        JailPlan::Refuse(reason) => {
            eprintln!("tyba: {reason}. Dentro do TYBA o claude roda sempre com os hooks do TYBA.");
            2
        }
        JailPlan::Exec { args, hosted, warn } => {
            if let Some(warn) = warn {
                eprintln!("{warn}");
            }
            exec_real("claude", "_jail", &args, hosted)
        }
    }
}

/// `tyba-ptyd _codex -- <args>`: só passa ao codex de verdade.
#[cfg(unix)]
pub fn run_codex(args: &[OsString]) -> i32 {
    exec_real("codex", "_codex", user_args(args), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    const BIN: &str = "/srv/dev/.tyba/remote-server/tyba-ptyd-9.9.9";

    fn events(settings: &Value) -> Vec<String> {
        settings["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    /// A lista do `--settings` é exatamente a dos eventos de
    /// [`crate::hook::KNOWN_HOOK_EVENTS`] que o hook manda ao daemon
    /// ([`crate::hook::changes_state`]), menos o `Interrupt`, que o claude não
    /// conhece. Um evento novo na lista única que mude estado sem hook aqui
    /// (ou o contrário) quebra este teste.
    #[test]
    fn the_settings_events_are_the_ones_that_change_state() {
        let known = crate::hook::KNOWN_HOOK_EVENTS;
        let settings = observer_settings(Path::new(BIN));
        let mut registered = events(&settings);
        registered.sort();
        let mut expected: Vec<String> = known
            .iter()
            .filter(|e| **e != "Interrupt")
            .filter(|e| crate::hook::changes_state(e, Some("idle_prompt")))
            .map(|e| e.to_string())
            .collect();
        expected.sort();
        assert_eq!(registered, expected);
        for (event, _) in OBSERVED_EVENTS {
            assert!(known.contains(event), "{event} fora da lista conhecida");
        }
    }

    #[test]
    fn the_matchers_are_the_guard_permission_and_notification_ones() {
        let v = observer_settings(Path::new(BIN));
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], GUARD_MATCHER);
        assert_eq!(v["hooks"]["PermissionRequest"][0]["matcher"], "*");
        assert_eq!(
            v["hooks"]["Notification"][0]["matcher"],
            "idle_prompt|agent_needs_input"
        );
        // Os `Notification` do matcher são os que mudam estado; o
        // `permission_prompt` não (quem acende o card é o `PermissionRequest`).
        for kind in NOTIFICATION_MATCHER.split('|') {
            assert!(crate::hook::changes_state("Notification", Some(kind)));
        }
        assert!(!crate::hook::changes_state(
            "Notification",
            Some("permission_prompt")
        ));
        for event in ["Stop", "SessionEnd", "SessionStart", "UserPromptSubmit"] {
            assert!(v["hooks"][event][0].get("matcher").is_none(), "{event}");
        }
        for (event, entries) in v["hooks"].as_object().unwrap() {
            let hook = &entries[0]["hooks"][0];
            assert_eq!(hook["type"], "command", "{event}");
            assert_eq!(hook["timeout"], HOOK_TIMEOUT, "{event}");
            assert_eq!(hook["command"], format!("'{BIN}' _hook --observe"));
            assert!(hook.get("onFailure").is_none(), "{event} não pode travar");
        }
    }

    #[test]
    fn the_hook_command_quotes_spaces_and_quotes() {
        let bin = Path::new("/home/a b/it's \"x\"/tyba-ptyd");
        let cmd = hook_command(bin, "--observe");
        assert_eq!(cmd, "'/home/a b/it'\\''s \"x\"/tyba-ptyd' _hook --observe");
        // O JSON guarda o texto exato (o `\"` do JSON volta a `"`).
        let v: Value = serde_json::from_str(&observer_settings(bin).to_string()).unwrap();
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], cmd);
        // E o `sh` o lê como uma palavra só: o caminho exato.
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!("printf '%s' {}", cmd.trim_end_matches(" _hook --observe")),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            bin.to_str().unwrap()
        );
    }

    #[test]
    fn an_old_claude_gets_only_the_events_it_accepts_with_the_guard_kept() {
        let JailPlan::Exec { args: out, .. } =
            plan_for(&os(&["-p", "x"]), Some(Path::new(BIN)), false, true)
        else {
            panic!("sessão sobe");
        };
        let settings: Value = serde_json::from_str(out[1].to_str().unwrap()).unwrap();
        let hooks = settings["hooks"].as_object().unwrap();
        assert!(hooks.contains_key("PreToolUse"), "guarda-corpo fica");
        assert!(hooks
            .keys()
            .all(|e| crate::hook_events::LEGACY_HOOK_EVENTS.contains(&e.as_str())));
        assert!(!hooks.contains_key("StopFailure"));
    }

    #[test]
    fn a_session_gets_the_inline_settings_and_the_args_intact() {
        let args = os(&["-p", "explica o diff", "--model", "opus"]);
        let JailPlan::Exec {
            args: out,
            hosted,
            warn,
        } = plan(&args, Some(Path::new(BIN)), false)
        else {
            panic!("sessão sobe");
        };
        assert!(hosted && warn.is_none());
        assert_eq!(out[0], "--settings");
        let settings: Value = serde_json::from_str(out[1].to_str().unwrap()).unwrap();
        assert_eq!(settings, observer_settings(Path::new(BIN)));
        assert_eq!(out[2..], args[..]);
    }

    #[test]
    fn bare_and_every_forbidden_flag_are_refused() {
        for form in [
            &["--bare"][..],
            &["-p", "x", "--bare"],
            &["--safe-mode"],
            &["--settings", "{\"disableAllHooks\":true}"],
            &["--settings={}"],
            &["--setting-sources", "user"],
            &["--bare", "--help"],
        ] {
            assert!(
                matches!(
                    plan(&os(form), Some(Path::new(BIN)), false),
                    JailPlan::Refuse(_)
                ),
                "{form:?}"
            );
        }
    }

    #[test]
    fn non_sessions_run_raw() {
        for form in [&["--version"][..], &["mcp", "list"], &["doctor"]] {
            assert_eq!(
                plan(&os(form), Some(Path::new(BIN)), false),
                JailPlan::Exec {
                    args: os(form),
                    hosted: false,
                    warn: None
                },
                "{form:?}"
            );
        }
        let JailPlan::Exec { args, warn, .. } =
            plan(&os(&["--bg", "x"]), Some(Path::new(BIN)), false)
        else {
            panic!()
        };
        assert_eq!(args, os(&["--bg", "x"]));
        assert!(warn.is_some());
    }

    /// O aninhado ganha só o `PreToolUse` do guarda-corpo, com o hook que não
    /// fala com o daemon: nada de `Stop`/`SessionEnd` em nome da aba do pai.
    #[test]
    fn a_nested_claude_gets_only_the_guard_rail() {
        let args = os(&["-p", "resume"]);
        let JailPlan::Exec {
            args: out, hosted, ..
        } = plan(&args, Some(Path::new(BIN)), true)
        else {
            panic!()
        };
        assert!(!hosted);
        let settings: Value = serde_json::from_str(out[1].to_str().unwrap()).unwrap();
        assert_eq!(events(&settings), ["PreToolUse"]);
        let entry = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], GUARD_MATCHER);
        assert_eq!(
            entry["hooks"][0]["command"],
            format!("'{BIN}' _hook --guard-only")
        );
        assert_eq!(out[2..], args[..]);
        // Fora da sessão, intacto, como o `nested_args` local.
        assert_eq!(
            plan(&os(&["--version"]), Some(Path::new(BIN)), true),
            JailPlan::Exec {
                args: os(&["--version"]),
                hosted: false,
                warn: None
            }
        );
    }

    #[test]
    fn without_its_own_binary_the_session_runs_raw_with_a_warning() {
        let JailPlan::Exec { args, hosted, warn } = plan(&os(&["-c"]), None, false) else {
            panic!()
        };
        assert_eq!((args, hosted), (os(&["-c"]), false));
        assert!(warn.is_some());
    }

    #[test]
    fn the_real_binary_skips_every_agent_dir_and_relative_entries() {
        let path = std::env::join_paths([
            "/home/dev/.tyba/remote-server/agent-aaaa",
            "/srv/x/.tyba/remote-server/agent-bbbb",
            "bin",
            "",
            "/usr/local/bin",
            "/usr/bin",
        ])
        .unwrap();
        let all = |_: &Path| true;
        assert_eq!(
            find_real("claude", Some(&path), all),
            Some(PathBuf::from("/usr/local/bin/claude"))
        );
        let only_usr = |p: &Path| p.starts_with("/usr/bin");
        assert_eq!(
            find_real("codex", Some(&path), only_usr),
            Some(PathBuf::from("/usr/bin/codex"))
        );
        let agents = std::env::join_paths(["/h/.tyba/remote-server/agent-a"]).unwrap();
        assert_eq!(find_real("claude", Some(&agents), all), None);
        assert_eq!(find_real("claude", None, all), None);
    }

    #[test]
    fn the_leading_double_dash_is_dropped_once() {
        assert_eq!(user_args(&os(&["--", "-p", "x"])), &os(&["-p", "x"])[..]);
        assert_eq!(user_args(&os(&["--", "--"])), &os(&["--"])[..]);
        assert_eq!(user_args(&os(&["-p"])), &os(&["-p"])[..]);
    }
}
