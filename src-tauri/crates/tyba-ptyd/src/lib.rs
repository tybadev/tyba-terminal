//! O lado servidor do daemon de PTY (`tyba _daemon`), sem Tauri: protocolo,
//! host dos PTYs, servidor e endpoint, e os ajudantes que eles usam. O app
//! depende deste crate e reexporta os módulos de onde sempre estiveram
//! (`daemon::*`, `pty::session_kill`, `hook_ipc::peercred`). O laço do
//! daemon ([`run`]) e o endereço do socket ([`paths`]) são os mesmos para o
//! `tyba _daemon` do app e para o binário `tyba-ptyd` do servidor remoto
//! (bloco R1), que acrescenta o `_remote ensure` e a `_remote bridge` ([`remote`]).
//! O guarda-corpo de texto ([`guard_rail`]) e a classificação do `claude`
//! ([`claude_cli`]) também moram aqui, puros, para o servidor usar os mesmos
//! do app (`agent::guard_rail`, `agent::claude_cli`); o hook do claude no
//! servidor (`tyba-ptyd _hook --observe`, [`hook`]) aplica esse guarda-corpo
//! e manda o estado do agente ao daemon.
//!
//! Nenhuma dependência de Tauri, wry, WebKitGTK ou GTK — um teste confere.

/// Versão do crate. Igual à do app por regra: o nome do socket do daemon
/// leva a versão do app, e o binário remoto tem que achar o mesmo nome.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod claude_cli;
pub mod conversation_id;
pub mod guard_rail;
pub mod hook;
pub mod hook_events;
pub mod jail;
pub mod paths;
pub mod private_dir;
pub mod process_group;
pub mod session_kill;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod endpoint;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod host;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod peercred;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod protocol;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod registry_host;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod relay;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod remote;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod remote_previous;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod run;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod server;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod woken;

#[cfg(test)]
mod tests {
    /// `cargo tree` do crate em todo alvo: nada do Tauri nem do webview pode
    /// entrar, senão o binário remoto deixa de rodar sem interface.
    #[test]
    fn dependency_tree_has_no_tauri_or_webview() {
        let out = std::process::Command::new(env!("CARGO"))
            .args([
                "tree",
                "--locked",
                "-p",
                "tyba-ptyd",
                "-e",
                "normal,build",
                "--target",
                "all",
                "--prefix",
                "none",
                "--format",
                "{p}",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("cargo tree");
        assert!(
            out.status.success(),
            "cargo tree falhou: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tree = String::from_utf8_lossy(&out.stdout);
        let forbidden = ["tauri", "wry", "webkit2gtk", "gtk", "webview2-com"];
        let leaked: Vec<&str> = tree
            .lines()
            .filter(|line| {
                let name = line.split_whitespace().next().unwrap_or("");
                forbidden
                    .iter()
                    .any(|f| name == *f || name.starts_with(&format!("{f}-")))
            })
            .collect();
        assert!(tree.contains("tyba-ptyd"), "árvore vazia: {tree}");
        assert!(
            leaked.is_empty(),
            "dependência de interface vazou: {leaked:?}"
        );
    }
}
