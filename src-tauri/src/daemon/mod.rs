//! `tyba _daemon`: o processo que segura os PTYs para eles sobreviverem ao
//! app fechado. Só o dono dos terminais — sessões, status, hooks, blocos,
//! guarda-corpo e SQLite continuam no app. Plano em
//! `swell-docs/tyba/features/daemon/daemon.md`.
//!
//! D1: o daemon sozinho. D2: o app fala com ele pelo [`client`]. D4: o ⌘Q
//! desliga as sessões que moram nele sem matá-las e o boot as religa. D5: a
//! sessão do Orbit também nasce nele (e ele varre o SID) e atravessa o ⌘Q
//! como as da grade. D6: sem PTY e sem app ligado por
//! [`server::IDLE_EXIT`], ele sai sozinho. D7: é o caminho padrão no macOS e
//! no Linux; sem daemon (não subiu) e no Windows, os PTYs nascem no app.

pub mod client;
pub mod previous;
// O lado servidor mora no crate `tyba-ptyd` (sem Tauri); daqui, os caminhos
// de sempre.
pub use tyba_ptyd::{endpoint, host, protocol, server};

#[cfg(test)]
mod tests;

use std::path::PathBuf;

// O laço do daemon mora no crate, o mesmo do `tyba-ptyd` remoto; os testes
// o chamam daqui.
#[cfg(test)]
use tyba_ptyd::run::{raise_open_files_limit, serve_until_idle, MAX_OPEN_FILES};

const DAEMON_MODE: &str = "_daemon";

/// Na mesma pasta privada do canal e da CLI (`tyba` ou `tyba-dev`, por
/// usuário): o app instalado e o build de dev têm daemons separados. Um
/// socket (e uma trava) por versão do protocolo e por versão do app (D6; a
/// do app no D7, decisão (c) do dono): o app atualizado sobe o daemon dele
/// com o de antes ainda vivo, e encontra o de antes pelo nome
/// ([`previous`]). Builds Dev da mesma versão dividem o daemon. O endereço
/// sai do crate `tyba-ptyd`, com a versão dele — igual à do app (teste
/// abaixo).
pub fn resolve_daemon_socket_path() -> PathBuf {
    tyba_ptyd::paths::local_daemon_socket(crate::profile::CHANNEL_TAG)
}

/// `tyba _daemon` no `main`, antes do app.
pub fn maybe_run_daemon_mode() -> Option<i32> {
    if std::env::args().nth(1).as_deref() != Some(DAEMON_MODE) {
        return None;
    }
    Some(tyba_ptyd::run::run(&resolve_daemon_socket_path()))
}

#[cfg(test)]
mod version_tests {
    /// O nome do socket leva a versão do app: o `tyba-ptyd` remoto só acha o
    /// mesmo socket se as versões andarem juntas.
    #[test]
    fn ptyd_crate_version_matches_the_app() {
        assert_eq!(tyba_ptyd::VERSION, env!("CARGO_PKG_VERSION"));
    }

    /// SSH fase 2, bloco 3: a v8 traz o `AgentEvent` e o `Agent`. O nome do
    /// socket muda com ela, e o daemon v7 da mesma versão do app segue sendo
    /// de outra versão (o `previous` lista e encerra o dele).
    #[test]
    fn the_protocol_is_v8_and_a_v7_daemon_is_another_version() {
        use tyba_ptyd::paths::socket_name;
        use tyba_ptyd::protocol::PROTOCOL_VERSION;
        assert_eq!(PROTOCOL_VERSION, 8);
        let app = env!("CARGO_PKG_VERSION");
        let current = socket_name(PROTOCOL_VERSION, app);
        assert_eq!(current, format!("daemon-v8-{app}.sock"));
        assert_ne!(socket_name(7, app), current);
    }
}
