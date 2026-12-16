// Prevents additional console window on Windows in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Primeiro de todos: o gancho do perfil roda a cada `cd`, inline no
    // prompt, e não pode pagar por nada do resto do binário.
    if let Some(code) = tyba_lib::hook_ipc::channel::maybe_run_profile_env_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::cli::maybe_run_cli_mode() {
        std::process::exit(code);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(code) = tyba_lib::daemon::maybe_run_daemon_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::hook_ipc::maybe_run_hook_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::agent::statusline::maybe_run_statusline_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::agent::browser_bridge::maybe_run_open_url_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::orbit::mcp::maybe_run_orbit_mcp_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::orbit::mcp::maybe_run_orbit_open_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::hook_ipc::channel::maybe_run_jail_mode() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::agent::codex_shim::maybe_run_codex_mode() {
        std::process::exit(code);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(code) = tyba_lib::agent::claude_plugin::maybe_run_plugin_hook() {
        std::process::exit(code);
    }
    if let Some(code) = tyba_lib::sandbox::bwrap::maybe_run_seccomp_exec() {
        std::process::exit(code);
    }
    // Só o app: os modos acima rodam dentro de um pane e precisam do env dele.
    tyba_lib::agent::inherited_env::scrub_inherited_session_markers();
    tyba_lib::apply_linux_webkit_defaults();
    tyba_lib::run()
}
