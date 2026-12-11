//! O `codex` digitado no shell de um nó Terminal do Orbit (fatia 4): a
//! função `codex` do rc só existe nesse shell e chama `tyba _jail-codex --
//! "$@"`. Esta é a decisão — pura, sobre o argv — de quais chamadas o core
//! hospeda com as ferramentas do Orbit. O cliente e o core fazem a mesma
//! conta, cada um do seu lado; o core nunca confia na do cliente.
//!
//! O que não é sessão (versão, ajuda, conta, config) roda o `codex` de
//! verdade, intacto. O guarda-corpo do TYBA no codex vai por `--config`
//! (`hooks.*` e `shell_environment_policy.set.GIT_CONFIG_*`, ver
//! `CodexRunner` e `codex_shim::codex_argv`), e argumento do usuário pode
//! desfazê-lo: [`breaks_guard`] diz qual, para quem chama recusar.

/// Subcomandos que não abrem sessão de agente: conta, config, manutenção.
/// Conferido contra `codex --help` do codex-cli 0.144.1. Subcomando novo que
/// não esteja aqui só ganha as `--config` do Orbit (inofensivas fora de
/// sessão), nunca deixa de rodar.
const PASSTHROUGH_SUBCOMMANDS: &[&str] = &[
    "login",
    "logout",
    "mcp",
    "plugin",
    "mcp-server",
    "app-server",
    "remote-control",
    "app",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "apply",
    "a",
    "archive",
    "delete",
    "unarchive",
    "cloud",
    "exec-server",
    "features",
    "help",
];

/// Flags que só imprimem e saem.
const PASSTHROUGH_FLAGS: &[&str] = &["-h", "--help", "-V", "--version"];

/// Sessão de agente (`codex`, `codex "<prompt>"`, flags, `resume`, `fork`,
/// `exec`, `review`): o core hospeda com as ferramentas do Orbit. O resto
/// roda o `codex` de verdade, intacto.
pub fn hosts(args: &[String]) -> bool {
    if args.iter().any(|a| PASSTHROUGH_FLAGS.contains(&a.as_str())) {
        return false;
    }
    !args
        .first()
        .is_some_and(|f| PASSTHROUGH_SUBCOMMANDS.contains(&f.as_str()))
}

/// O primeiro argumento que desligaria o guarda-corpo do TYBA no codex, ou
/// `None`. O `--disable hooks` vence o `--enable` em qualquer ordem, e o
/// último `-c` de uma chave vence (conferido no codex 0.163): por isso
/// recusar, não reordenar. Recusa, em todas as formas que o clap aceita
/// (`--x v`, `--x=v`, `-cv`, `-c=v`), inclusive depois de `--`:
///
/// - `--disable`/`--enable` de qualquer feature com `hooks` no nome;
/// - `-c`/`--config` cuja chave comece com `hooks`, `features.hooks` ou
///   `shell_environment_policy`, ou que troque a tabela `features` inteira —
///   qualquer valor: é TOML, e chave entre aspas aceita escape unicode
///   (`{"\u0068ooks"=false}`), então procurar `hooks` no texto não basta.
pub fn breaks_guard(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg, None),
        };
        let (kind, value) = match flag {
            "--disable" | "--enable" => ("feature", inline.or_else(|| args.get(i + 1).cloned())),
            "--config" | "-c" => ("config", inline.or_else(|| args.get(i + 1).cloned())),
            _ if arg.starts_with("-c") && !arg.starts_with("--") => {
                let v = &arg[2..];
                ("config", Some(v.strip_prefix('=').unwrap_or(v).to_string()))
            }
            _ => {
                i += 1;
                continue;
            }
        };
        let value = value.unwrap_or_default();
        let bad = match kind {
            "feature" => normalized(&value).contains("hooks"),
            _ => config_touches_guard(&value),
        };
        if bad {
            return Some(if arg.contains(&value) || value.is_empty() {
                arg.to_string()
            } else {
                format!("{arg} {value}")
            });
        }
        i += 1;
    }
    None
}

fn normalized(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect::<String>()
        .to_ascii_lowercase()
}

fn config_touches_guard(kv: &str) -> bool {
    let key = normalized(kv.split_once('=').map_or(kv, |(k, _)| k));
    key == "features"
        || key.starts_with("hooks")
        || key.starts_with("features.hooks")
        || key.starts_with("shell_environment_policy")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaks_guard_refuses_every_form_that_touches_the_hooks() {
        for form in [
            &["--disable", "hooks"][..],
            &["--disable=hooks"],
            &["--enable", "hooks"],
            &["--enable=Hooks"],
            &["--disable", "plugin_hooks"],
            &["-c", "hooks.PreToolUse=[]"],
            &["-chooks.state={}"],
            &["-c=hooks.state={}"],
            &["--config", "hooks={}"],
            &["--config=hooks.PreToolUse=[]"],
            &["-c", "features.hooks=false"],
            &["-c", "\"features\".hooks=false"],
            &["-c", " features . hooks =false"],
            &["-c", "features={hooks=false}"],
            // Valor TOML: escape unicode em chave entre aspas. Qualquer troca
            // da tabela `features` inteira é recusada.
            &["-c", "features={\"\\u0068ooks\"=false}"],
            &["-c", "features={\"\\U00000068ooks\"=false}"],
            &["-c", "features = {\"\\u0068ooks\" = false}"],
            &["--config=features={}"],
            &["-c", "\"features\"={web_search=true}"],
            &["-c", "shell_environment_policy.set.GIT_CONFIG_COUNT=\"0\""],
            &["-c", "shell_environment_policy.inherit=\"none\""],
            &["--config=shell_environment_policy={}"],
            &["exec", "faz x", "-c", "hooks={}"],
            &["--", "--disable", "hooks"],
            &["-m", "o3", "--disable", "hooks"],
        ] {
            assert!(breaks_guard(&args(form)).is_some(), "{form:?}");
        }
    }

    #[test]
    fn breaks_guard_lets_the_rest_through() {
        for form in [
            &[][..],
            &["-c", "model=\"o3\""],
            &["-cmodel=o3"],
            &["--config=model_reasoning_effort=high"],
            &["-c", "features.web_search=true"],
            &["--enable", "web_search_request"],
            &["--disable", "unified_exec"],
            &["--sandbox", "workspace-write"],
            &["-m", "gpt-5.5-codex", "conserte os hooks do teste"],
            &["exec", "rode os testes"],
        ] {
            assert_eq!(breaks_guard(&args(form)), None, "{form:?}");
        }
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_session_form_is_hosted() {
        for form in [
            &[][..],
            &["conserte o teste"],
            &["-m", "gpt-5.5-codex"],
            &["--sandbox", "workspace-write", "faça o plano"],
            &["resume", "--last"],
            &["fork", "--last"],
            &["exec", "rode os testes"],
            &["e", "rode os testes"],
            &["review"],
        ] {
            assert!(hosts(&args(form)), "{form:?}");
        }
    }

    #[test]
    fn version_help_and_config_run_the_real_codex() {
        for form in [
            &["--version"][..],
            &["-V"],
            &["--help"],
            &["resume", "-h"],
            &["login"],
            &["logout"],
            &["mcp", "list"],
            &["features", "list"],
            &["help"],
        ] {
            assert!(!hosts(&args(form)), "{form:?}");
        }
    }
}
