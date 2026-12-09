//! A classificação de cada forma de chamar `claude` (M6-A do claude-monitor):
//! pura, sobre o argv. Mora aqui, sem Tauri, para o app (`tyba _jail` e o
//! `channel_host` do core) e o servidor remoto tomarem a mesma decisão; o app
//! reexporta por `agent::claude_cli`.
//!
//! Os argumentos viajam sempre como argv (um elemento por argumento), nunca
//! por uma string de shell: nada aqui é interpolado.

/// Subcomandos que não abrem sessão de agente local: configuração, conta,
/// manutenção. Rodam crus e intactos. Conferido contra `claude --help` da
/// 2.1.296; `config` fica pela compatibilidade com versões anteriores.
const PASSTHROUGH_SUBCOMMANDS: &[&str] = &[
    "auth",
    "auto-mode",
    "config",
    "doctor",
    "gateway",
    "import",
    "install",
    "logs",
    "mcp",
    "plugin",
    "plugins",
    "purge",
    "rm",
    "setup-token",
    "stop",
    "kill",
    "ultrareview",
    "update",
    "upgrade",
];

/// Flags que só imprimem e saem.
const PASSTHROUGH_FLAGS: &[&str] = &["-v", "--version", "-h", "--help"];

/// Sessões em segundo plano: o agente roda num processo do próprio Claude,
/// fora do pane, onde o TYBA não hospeda. Rodam cruas, sem os hooks do TYBA,
/// com um aviso no terminal.
const BACKGROUND_SUBCOMMANDS: &[&str] = &["agents", "attach", "respawn"];
const BACKGROUND_FLAGS: &[&str] = &["--bg", "--background"];

/// Flags que tiram os hooks do TYBA da sessão: pular hooks, trocar as
/// settings que carregam os hooks. Sem eles some o monitor e o guarda-corpo,
/// então dentro do TYBA não rodam — nem hospedadas, nem cruas. Pular a
/// permissão do próprio Claude (`--dangerously-skip-permissions`,
/// `--permission-mode bypassPermissions`) é escolha de quem digita (agente
/// livre): o `PreToolUse` do guarda-corpo roda mesmo assim.
const FORBIDDEN_FLAGS: &[&str] = &["--bare", "--safe-mode", "--settings", "--setting-sources"];

/// As variáveis de ambiente que fazem o mesmo que as flags proibidas:
/// `CLAUDE_CODE_SIMPLE` é o modo `--bare` e `CLAUDE_CODE_SAFE_MODE` é o
/// `--safe-mode`; as duas pulam os hooks do `--settings`, e com eles o
/// guarda-corpo. Saem do env de todo claude que o TYBA sobe com hooks: o do
/// app (`agent::session`) e o `tyba-ptyd _jail` do servidor (a mesma lista).
pub const HOOK_DISABLING_ENV: &[&str] = &["CLAUDE_CODE_SIMPLE", "CLAUDE_CODE_SAFE_MODE"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeRoute {
    /// Sessão de agente: o core hospeda (sem jaula, com os hooks que só
    /// observam e o guarda-corpo), args repassados.
    Host,
    /// Não abre sessão (versão, ajuda, `mcp`, `doctor`...): roda cru.
    Passthrough,
    /// Abre sessão fora do pane (segundo plano): roda cru, com aviso.
    Ungated,
    /// Tiraria os hooks do TYBA: recusado, com o motivo para o usuário.
    Forbidden(String),
}

/// Classifica a chamada pelo argv (sem o `claude`).
pub fn route(args: &[String]) -> ClaudeRoute {
    if let Some(reason) = forbidden(args) {
        return ClaudeRoute::Forbidden(reason);
    }
    if args.iter().any(|a| PASSTHROUGH_FLAGS.contains(&a.as_str())) {
        return ClaudeRoute::Passthrough;
    }
    let first = args.first().map(String::as_str);
    if first.is_some_and(|f| PASSTHROUGH_SUBCOMMANDS.contains(&f)) {
        return ClaudeRoute::Passthrough;
    }
    if first.is_some_and(|f| BACKGROUND_SUBCOMMANDS.contains(&f))
        || args.iter().any(|a| BACKGROUND_FLAGS.contains(&a.as_str()))
    {
        return ClaudeRoute::Ungated;
    }
    ClaudeRoute::Host
}

fn flag_name(arg: &str) -> &str {
    arg.split_once('=').map_or(arg, |(name, _)| name)
}

fn forbidden(args: &[String]) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        let name = flag_name(arg);
        if FORBIDDEN_FLAGS.contains(&name) {
            return Some(format!("`{name}` desliga os hooks do TYBA"));
        }
        if name == "-r" || name == "--resume" {
            let value = match arg.split_once('=') {
                Some((_, v)) => Some(v),
                None => args
                    .get(i + 1)
                    .map(String::as_str)
                    .filter(|v| !v.starts_with('-')),
            };
            if let Some(id) = value {
                if !crate::conversation_id::is_plausible(id) {
                    return Some(format!("`{name}` espera um id de conversa válido"));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_session_form_is_hosted() {
        for form in [
            &[][..],
            &["-c"],
            &["--continue"],
            &["--resume", "11111111-2222-3333-4444-555555555555"],
            &["-r"],
            &["--resume"],
            &["-p", "explica o diff"],
            &["--print", "--output-format", "json", "oi"],
            &["corrige o teste"],
            &["--model", "opus", "-n", "tarefa"],
            &["--permission-mode", "plan"],
            &["-w", "minha-arvore"],
        ] {
            assert_eq!(route(&args(form)), ClaudeRoute::Host, "{form:?}");
        }
    }

    #[test]
    fn non_session_commands_pass_through_untouched() {
        for form in [
            &["--version"][..],
            &["-v"],
            &["-h"],
            &["--help"],
            &["mcp", "list"],
            &["plugin", "install", "x"],
            &["doctor"],
            &["update"],
            &["install", "stable"],
            &["setup-token"],
            &["config", "get", "theme"],
        ] {
            assert_eq!(route(&args(form)), ClaudeRoute::Passthrough, "{form:?}");
        }
    }

    #[test]
    fn a_subcommand_name_inside_a_prompt_is_still_a_session() {
        // Só o PRIMEIRO argumento é subcomando; "mcp" no meio do prompt não.
        assert_eq!(route(&args(&["-p", "mcp"])), ClaudeRoute::Host);
        assert_eq!(route(&args(&["explica o --help"])), ClaudeRoute::Host);
    }

    #[test]
    fn background_sessions_run_raw_but_marked_ungated() {
        for form in [&["--bg", "tarefa"][..], &["attach", "x1"], &["agents"]] {
            assert_eq!(route(&args(form)), ClaudeRoute::Ungated, "{form:?}");
        }
    }

    #[test]
    fn gate_disabling_flags_are_forbidden_in_any_form() {
        for form in [
            &["--bare"][..],
            &["--safe-mode"],
            &["--settings", "/tmp/x.json"],
            &["--settings={\"disableAllHooks\":true}"],
            &["--setting-sources", "user"],
            // Forbidden vence passthrough: `--help` não serve de escotilha.
            &["--settings", "/tmp/x.json", "--help"],
        ] {
            assert!(
                matches!(route(&args(form)), ClaudeRoute::Forbidden(_)),
                "{form:?}"
            );
        }
    }

    /// Agente livre: pular a permissão do próprio Claude é de quem digita.
    #[test]
    fn skipping_claudes_own_permissions_is_hosted() {
        for form in [
            &["--dangerously-skip-permissions"][..],
            &["-p", "oi", "--allow-dangerously-skip-permissions"],
            &["--permission-mode", "bypassPermissions"],
            &["--permission-mode=bypassPermissions"],
            &["-c", "--dangerously-skip-permissions"],
        ] {
            assert_eq!(route(&args(form)), ClaudeRoute::Host, "{form:?}");
        }
    }

    #[test]
    fn resume_id_must_be_plausible() {
        for bad in [
            &["--resume", "x"][..],
            &["-r", "a b c d e f g h"],
            &["--resume=../../etc/passwd"],
            &["--resume", "$(rm -rf ~)"],
        ] {
            assert!(
                matches!(route(&args(bad)), ClaudeRoute::Forbidden(_)),
                "{bad:?}"
            );
        }
        // Valor que começa com `-` é a próxima flag, não o id: `-r` sozinho
        // abre o seletor.
        assert_eq!(route(&args(&["-r", "--fork-session"])), ClaudeRoute::Host);
        assert_eq!(
            route(&args(&["--resume=11111111-2222-3333-4444-555555555555"])),
            ClaudeRoute::Host
        );
    }
}
