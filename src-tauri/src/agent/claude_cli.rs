//! O que fazer com cada forma de chamar `claude` dentro de um pane do TYBA
//! (M6-A do claude-monitor): toda chamada passa por `tyba _jail -- "$@"`, e
//! esta é a decisão — pura, sobre o argv — que o cliente (`_jail`) e o core
//! (`channel_host`) tomam, cada um do seu lado. O core nunca confia na
//! decisão do cliente: refaz a mesma conta sobre os args que chegaram.
//!
//! Os argumentos viajam sempre como argv (um elemento por argumento), nunca
//! por uma string de shell: nada aqui é interpolado.

use std::path::{Path, PathBuf};

// A classificação pura (`route`, `ClaudeRoute`, `FORBIDDEN_FLAGS`) mora no
// crate `tyba-ptyd`, para o servidor remoto usar a mesma; daqui, os caminhos
// de sempre.
pub use tyba_ptyd::claude_cli::{route, ClaudeRoute, HOOK_DISABLING_ENV};

/// Os args de um `claude` aberto de DENTRO do claude hospedado (o Bash dele,
/// um script, `claude -p`): sessão de agente ganha o `--settings` só com o
/// guarda-corpo (`settings`, ver `hooks_settings::guard_only_settings`). O
/// resto segue intacto, como antes: `Passthrough` não abre sessão;
/// `Ungated` roda fora do processo; e `Forbidden` (`--bare`, `--safe-mode`,
/// `--settings`, `--setting-sources`) desligaria ou trocaria esses hooks de
/// qualquer jeito — limite conhecido: o aninhado com essas flags roda sem
/// guarda-corpo.
pub fn nested_args(args: &[String], settings: &str) -> Vec<String> {
    if route(args) != ClaudeRoute::Host {
        return args.to_vec();
    }
    let mut out = vec!["--settings".to_string(), settings.to_string()];
    out.extend_from_slice(args);
    out
}

/// O `claude` de verdade, nunca o wrapper do TYBA: primeiro o que o core
/// resolveu ao abrir o pane (`TYBA_REAL_CLAUDE`), depois o `PATH` pulando o
/// diretório do wrapper. Recusa qualquer candidato dentro do diretório do
/// wrapper — é isso que impede `_jail` → wrapper → `_jail` em loop.
pub fn real_claude(
    resolved: Option<&str>,
    path: Option<&str>,
    wrapper_dir: Option<&Path>,
    is_executable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let wrapper = wrapper_dir.map(crate::repo::canonicalize_or);
    let not_wrapper = |p: &Path| {
        let dir = p.parent().map(crate::repo::canonicalize_or);
        wrapper.is_none() || dir != wrapper
    };
    if let Some(p) = resolved.map(PathBuf::from) {
        if p.is_absolute() && not_wrapper(&p) && is_executable(&p) {
            return Some(p);
        }
    }
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("claude"))
        .find(|p| not_wrapper(p) && is_executable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn nested_sessions_get_the_guard_only_settings_and_the_rest_stays_intact() {
        for form in [&[][..], &["-p", "explica"], &["--continue"]] {
            let out = nested_args(&args(form), "{\"hooks\":{}}");
            assert_eq!(
                out[..2],
                args(&["--settings", "{\"hooks\":{}}"])[..],
                "{form:?}"
            );
            assert_eq!(out[2..], args(form)[..], "{form:?}");
        }
        for form in [
            &["--version"][..],
            &["mcp", "list"],
            &["--bg", "tarefa"],
            &["--bare", "-p", "x"],
            &["--settings", "{}"],
            &["--setting-sources=user"],
            &["--safe-mode"],
        ] {
            assert_eq!(nested_args(&args(form), "{}"), args(form), "{form:?}");
        }
    }

    #[test]
    fn real_claude_prefers_the_resolved_binary_and_never_the_wrapper() {
        let wrapper = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        let wrapper_claude = wrapper.path().join("claude");
        let real_claude_path = real.path().join("claude");
        let exists = |p: &Path| p == wrapper_claude || p == real_claude_path;

        // O resolvido pelo core vence.
        assert_eq!(
            real_claude(
                Some(real_claude_path.to_str().unwrap()),
                None,
                Some(wrapper.path()),
                exists
            ),
            Some(real_claude_path.clone())
        );
        // Resolvido apontando para o wrapper é ignorado: cai no PATH, que
        // também pula o wrapper mesmo vindo primeiro.
        let path = std::env::join_paths([wrapper.path(), real.path()]).unwrap();
        assert_eq!(
            real_claude(
                Some(wrapper_claude.to_str().unwrap()),
                path.to_str(),
                Some(wrapper.path()),
                exists
            ),
            Some(real_claude_path.clone())
        );
        // Só o wrapper no PATH: nenhum claude real, nunca o wrapper.
        let only_wrapper = wrapper.path().to_str().unwrap().to_string();
        assert_eq!(
            real_claude(None, Some(&only_wrapper), Some(wrapper.path()), exists),
            None
        );
    }

    #[test]
    fn real_claude_ignores_relative_entries() {
        assert_eq!(
            real_claude(Some("claude"), Some(".:bin"), None, |_| true),
            None
        );
    }
}
