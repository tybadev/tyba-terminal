pub mod channel;
mod client;
mod framing;
// O canal shim↔core (shim v2) existe no Linux (SO_PEERCRED) e, desde o M3 do
// claude-monitor, no macOS (getpeereid + LOCAL_PEERPID). Windows não tem shim.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use tyba_ptyd::peercred;
#[cfg(windows)]
mod pipe;
mod protocol;
mod server;

use std::path::PathBuf;
use std::sync::Arc;

pub use client::{request, run_client, run_guard_only_client, run_observer_client};
#[cfg(test)]
pub(crate) use protocol::hook_event_from_value;
pub use protocol::ResponseEnvelope;
pub use server::HookServer;

pub type Handler = Arc<dyn Fn(HookEvent) -> HookAction + Send + Sync>;

pub struct HookEvent {
    pub hook_event_name: String,
    pub tool_name: Option<String>,
    pub tool_input: Option<serde_json::Value>,
    pub notification_type: Option<String>,
    pub cwd: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub raw: serde_json::Value,
}

pub enum HookAction {
    Allow {
        reason: Option<String>,
    },
    Deny {
        reason: String,
    },
    Ack,
    /// Sem decisão: o cliente sai calado e valem as regras do próprio agente
    /// (amarelo do Claude no fluxo híbrido).
    Pass,
    /// Força a pergunta nativa do agente, com o motivo (amarelo do Claude
    /// quando a config dele dispensaria a pergunta).
    Ask {
        reason: String,
    },
    /// Resposta de uma ferramenta do Orbit (`tyba _orbit-mcp`): o nó
    /// criado, o estado de um nó. Só a sessão de um nó de agente do Orbit
    /// chega aqui — nas outras o pedido é recusado (ver
    /// `agent::session::on_orbit_tool`).
    Result {
        value: serde_json::Value,
    },
}

/// `tyba _hook --observe`: o hook do claude digitado num pane (agente livre).
/// Ver [`client::run_observer_client`].
pub const OBSERVE_FLAG: &str = "--observe";

/// `tyba _hook --guard-only`: o hook do claude aberto de dentro do claude
/// hospedado. Só o guarda-corpo, nunca o socket. Ver
/// [`client::run_guard_only_client`].
pub const GUARD_ONLY_FLAG: &str = "--guard-only";

pub fn maybe_run_hook_mode() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("_hook") {
        return None;
    }
    let mode = args.next();
    let socket = || std::env::var_os("TYBA_HOOK_SOCKET").map(PathBuf::from);
    // Lido inteiro antes: o `SessionStart` abaixo olha o mesmo payload que o
    // cliente recebe.
    let mut input = Vec::new();
    let _ = std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut input);
    let stdout = std::io::stdout();
    // O guarda-corpo é multiplataforma: no Windows também recusa push para
    // main/master e merge de PR (princípio 5).
    let guard = &crate::agent::guard_rail::guard_rail_output;
    let code = match mode.as_deref() {
        Some(GUARD_ONLY_FLAG) => run_guard_only_client(input.as_slice(), stdout.lock(), guard),
        Some(OBSERVE_FLAG) => {
            run_observer_client(input.as_slice(), stdout.lock(), socket().as_deref(), guard)
        }
        _ => run_client(input.as_slice(), stdout.lock(), socket().as_deref()),
    };
    // O aninhado (guard-only) não tem `SessionStart`, e o pane é do pai. A
    // CLI só existe no macOS e no Linux.
    if cfg!(any(target_os = "linux", target_os = "macos"))
        && mode.as_deref() != Some(GUARD_ONLY_FLAG)
    {
        let pane = std::env::var("TYBA_PANE").ok();
        if let Some(out) = client::session_start_context(&input, pane.as_deref()) {
            let mut stdout = stdout.lock();
            let _ = std::io::Write::write_all(&mut stdout, out.as_bytes());
            let _ = std::io::Write::write_all(&mut stdout, b"\n");
            let _ = std::io::Write::flush(&mut stdout);
        }
    }
    Some(code)
}

#[cfg(all(test, unix))]
mod tests;
