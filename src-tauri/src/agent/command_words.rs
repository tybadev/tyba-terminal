//! O "Comando do agente" das Configurações (agente de review e de conflitos)
//! vira argv aqui, sem shell: palavras separadas por espaço, aspas simples
//! literais, aspas duplas agrupam (com `\"` e `\\`), barra invertida fora de
//! aspas escapa o próximo caractere. Nada se expande — `$VAR`, `~`, `*`,
//! `;`, `|` e `$(...)` chegam ao agente como texto.
//!
//! O nome do programa (primeira palavra) só escolhe o runner, no front
//! (`runnerFromCommand`); o binário é sempre o do runner. Os argumentos
//! passam pela mesma classificação do agente digitado no pane
//! ([`super::claude_cli::route`], [`super::codex_cli::hosts`] e
//! [`super::codex_cli::breaks_guard`]): flag que tiraria os hooks do TYBA é
//! recusada.

use crate::error::AppError;
use crate::session::AgentRunnerKind;

/// Divide a linha em palavras. Aspas sem fechar é erro, não adivinhação.
pub fn split(line: &str) -> Result<Vec<String>, AppError> {
    let mut words = Vec::new();
    let mut word = String::new();
    // Palavra começada, mesmo que vazia (`""` é um argumento vazio).
    let mut started = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err(AppError::new("agent_command.unclosed_quote")),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err(AppError::new("agent_command.unclosed_quote")),
                        },
                        Some(c) => word.push(c),
                        None => return Err(AppError::new("agent_command.unclosed_quote")),
                    }
                }
            }
            '\\' => {
                started = true;
                if let Some(c) = chars.next() {
                    word.push(c);
                }
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

/// Os argumentos (sem o programa) que o agente recebe, já validados para o
/// runner. Agente de review sempre abre conversa nova: retomar (`--resume`,
/// `--continue`) brigaria com o `--session-id` que o TYBA fixa.
pub fn agent_args(runner: &AgentRunnerKind, line: &str) -> Result<Vec<String>, AppError> {
    let args: Vec<String> = split(line)?.into_iter().skip(1).collect();
    if args.is_empty() {
        return Ok(args);
    }
    let refused = |arg: &str| AppError::new("agent_command.forbidden_arg").with("arg", arg);
    match runner {
        AgentRunnerKind::ClaudeCode => {
            if let Some(a) = args.iter().find(|a| {
                let name = a.split_once('=').map_or(a.as_str(), |(n, _)| n);
                matches!(name, "-r" | "--resume" | "-c" | "--continue")
            }) {
                return Err(refused(a));
            }
            if super::claude_cli::route(&args) != super::claude_cli::ClaudeRoute::Host {
                return Err(refused(&args.join(" ")));
            }
        }
        AgentRunnerKind::Codex => {
            if let Some(a) = super::codex_cli::breaks_guard(&args) {
                return Err(refused(&a));
            }
            // Retomar é recusado como no Claude: o review abre conversa nova.
            if let Some(a) = args
                .iter()
                .find(|a| matches!(a.as_str(), "resume" | "fork"))
            {
                return Err(refused(a));
            }
            if !super::codex_cli::hosts(&args) {
                return Err(refused(&args.join(" ")));
            }
        }
        // Só Claude Code e Codex saem deste campo (`runnerFromCommand`).
        _ => return Err(refused(&args.join(" "))),
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        split(line).expect("split")
    }

    #[test]
    fn splits_on_whitespace() {
        assert_eq!(
            words("  claude   --model opus "),
            ["claude", "--model", "opus"]
        );
        assert!(words("").is_empty());
        assert!(words("   ").is_empty());
    }

    #[test]
    fn quotes_group_words() {
        assert_eq!(
            words(r#"claude --append-system-prompt "seja breve, por favor""#),
            ["claude", "--append-system-prompt", "seja breve, por favor"]
        );
        assert_eq!(
            words("codex -c 'model=\"o3\"'"),
            ["codex", "-c", "model=\"o3\""]
        );
        assert_eq!(words(r#"a "x \"y\" \\ \n""#), ["a", r#"x "y" \ \n"#]);
        assert_eq!(words(r"a b\ c"), ["a", "b c"]);
        assert_eq!(words(r#"a "" ''"#), ["a", "", ""]);
        assert_eq!(words(r#"a--x="1 2"y"#), ["a--x=1 2y"]);
    }

    #[test]
    fn nothing_is_expanded() {
        assert_eq!(
            words("claude $HOME ~ * ; rm -rf $(x) `y` | z"),
            ["claude", "$HOME", "~", "*", ";", "rm", "-rf", "$(x)", "`y`", "|", "z"]
        );
    }

    #[test]
    fn unclosed_quote_is_an_error() {
        for line in [r#"claude "aberta"#, "claude 'aberta", r#"claude "x\"#] {
            assert_eq!(
                split(line).unwrap_err().code,
                "agent_command.unclosed_quote",
                "{line}"
            );
        }
    }

    #[test]
    fn args_skip_the_program_and_pass_the_classifier() {
        let claude = AgentRunnerKind::ClaudeCode;
        assert!(agent_args(&claude, "claude").unwrap().is_empty());
        assert_eq!(
            agent_args(&claude, "claude --model opus").unwrap(),
            ["--model", "opus"]
        );
        assert_eq!(
            agent_args(&claude, "claude --dangerously-skip-permissions").unwrap(),
            ["--dangerously-skip-permissions"]
        );
        assert_eq!(
            agent_args(&AgentRunnerKind::Codex, "codex -m gpt-5.5-codex").unwrap(),
            ["-m", "gpt-5.5-codex"]
        );
    }

    #[test]
    fn args_that_drop_the_hooks_or_resume_are_refused() {
        let claude = AgentRunnerKind::ClaudeCode;
        for line in [
            "claude --settings /tmp/sem-hooks.json",
            "claude --bare",
            "claude --version",
            "claude --resume 11111111-2222-3333-4444-555555555555",
            "claude -c",
            "claude --continue",
        ] {
            assert_eq!(
                agent_args(&claude, line).unwrap_err().code,
                "agent_command.forbidden_arg",
                "{line}"
            );
        }
        assert!(agent_args(&AgentRunnerKind::Codex, "codex --version").is_err());
        for line in [
            "codex --disable hooks",
            "codex --disable=hooks",
            "codex -c 'shell_environment_policy.set.GIT_CONFIG_COUNT=\"0\"'",
            "codex --config=hooks.state={}",
            "codex -c features.hooks=false",
            "codex resume --last",
            "codex fork --last",
        ] {
            assert_eq!(
                agent_args(&AgentRunnerKind::Codex, line).unwrap_err().code,
                "agent_command.forbidden_arg",
                "{line}"
            );
        }
        assert_eq!(
            agent_args(
                &AgentRunnerKind::Codex,
                "codex -c model=\"o3\" --sandbox workspace-write"
            )
            .unwrap(),
            ["-c", "model=o3", "--sandbox", "workspace-write"]
        );
        assert!(agent_args(&AgentRunnerKind::Opencode, "opencode --x").is_err());
    }
}
