//! A CLI pelo tailnet (S6), do lado do app que pergunta: `tyba hosts` (os
//! aparelhos pareados) e `tyba session|tab|pane ls -S <aparelho>` (a lista
//! de sessões do outro aparelho, lida do registro dele pelo portão de lá).
//!
//! Só leitura, e só pelo app aberto: a chave do aparelho e o nó do tailnet
//! vivem aqui. Cada `-S` abre uma conexão própria com o portão do outro lado
//! (não o link das abas remotas: nada aparece como aba nem fica de pé) e a
//! larga ao responder. O que vem de lá é entrada de fora: o layout passa
//! pelas regras do registro (tetos, ids repetidos, profundidade) e a lista é
//! montada pela mesma regra do app fechado ([`listing_from_registry`]), que
//! redige de novo rótulos e títulos com a redação deste app.

use std::sync::Arc;
use std::time::Duration;

use tauri::AppHandle;

use super::service::{DeviceView, Service};
use crate::cli::from_daemon::listing_from_registry;
use crate::cli::{ControlResponse, HostEntry, Listing, EXIT_FAILURE, EXIT_TARGET, EXIT_USAGE};
use crate::daemon::client::foreign_label;
use crate::daemon::client::{Connector, DaemonClient};
use crate::session::redact::redact;

/// O prazo de spawn do cliente de uma conexão só de leitura (não abre nada).
const READ_ONLY_SPAWN_TIMEOUT: Duration = Duration::from_secs(20);

const TAILNET_OFF: &str =
    "the tailnet is off in this TYBA (turn on [experimental] tailnet in ~/.tyba/config.toml)";

/// Os aparelhos pareados como a CLI os mostra.
pub fn host_entries(devices: &[DeviceView]) -> Vec<HostEntry> {
    devices
        .iter()
        .map(|d| HostEntry {
            id: d.id.clone(),
            name: foreign_label(d.name.clone()),
            needs_repair: d.needs_repair,
            connected_here: d.connected_here,
            last_used_at: d.last_used_at,
        })
        .collect()
}

/// O id (`tailnet:<chave>`) do aparelho que o dono digitou em `-S`: o id
/// inteiro ou o nome no tailnet, exato. Nome repetido não escolhe sozinho.
pub fn resolve_device(devices: &[DeviceView], wanted: &str) -> Result<String, ControlResponse> {
    let wanted = wanted.trim();
    let by_id: Vec<_> = devices.iter().filter(|d| d.id == wanted).collect();
    let found = if by_id.is_empty() {
        devices
            .iter()
            .filter(|d| d.name.as_deref() == Some(wanted))
            .collect()
    } else {
        by_id
    };
    match found.as_slice() {
        [d] if d.needs_repair => Err(ControlResponse::error(
            EXIT_FAILURE,
            format!("{wanted} must be paired again before it can be reached"),
        )),
        [d] => Ok(d.id.clone()),
        [] => Err(ControlResponse::error(
            EXIT_TARGET,
            format!("no paired device '{wanted}' (see `tyba hosts`)"),
        )),
        _ => Err(ControlResponse::error(
            EXIT_TARGET,
            format!(
                "more than one paired device is named '{wanted}'; use its id from `tyba hosts`"
            ),
        )),
    }
}

/// A lista de sessões do daemon do outro lado, pelo `client` já conectado
/// ao portão de lá. O layout que chega é conferido como entrada de fora.
pub fn remote_listing(client: &DaemonClient) -> Result<Listing, String> {
    let (_, layout) = client.registry_get()?;
    layout.validate().map_err(|e| {
        format!(
            "the other device sent an invalid list: {}",
            e.public_message()
        )
    })?;
    if layout.max_pane_depth() > tyba_registry::tree::MAX_PANE_DEPTH {
        return Err("the other device sent an invalid list: panes too deep".into());
    }
    let ptys = client.list()?;
    Ok(listing_from_registry(&layout, &ptys))
}

/// Texto que pode ter vindo do outro aparelho (erro do cliente): redigido e
/// sem caractere de controle, antes de ir ao terminal de quem chamou.
fn clean(text: &str) -> String {
    redact(text)
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn service(app: &AppHandle) -> Result<Arc<Service>, ControlResponse> {
    super::commands::service(app).map_err(|_| ControlResponse::error(EXIT_FAILURE, TAILNET_OFF))
}

/// O código do serviço como mensagem da CLI.
fn failed(code: String) -> ControlResponse {
    let message = match code.as_str() {
        "disabled" => TAILNET_OFF.to_string(),
        "not_running" => "the tailnet node is not running in this TYBA".to_string(),
        other => format!("tailnet: {}", clean(other)),
    };
    ControlResponse::error(EXIT_FAILURE, message)
}

fn to_response<T: serde::Serialize>(value: &T) -> ControlResponse {
    match serde_json::to_value(value) {
        Ok(v) => ControlResponse::ok(v),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// `tyba hosts`.
pub fn hosts(app: &AppHandle) -> ControlResponse {
    let s = match service(app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match s.devices() {
        Ok(devices) => to_response(&host_entries(&devices)),
        Err(code) => failed(code),
    }
}

/// `tyba session|tab|pane ls -S <aparelho>`: o pedido é um `ls` com
/// `server`. Qualquer outro comando com `server` é recusado (a CLI já não o
/// manda).
pub fn listing(app: &AppHandle, op: &str, server: &str) -> ControlResponse {
    if op != "ls" {
        return ControlResponse::error(
            EXIT_USAGE,
            "-S/--server works only with `tyba session|tab|pane ls`",
        );
    }
    let s = match service(app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let devices = match s.devices() {
        Ok(d) => d,
        Err(code) => return failed(code),
    };
    let id = match resolve_device(&devices, server) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let (dial, name) = match s.dial_for(&id) {
        Ok(x) => x,
        Err(code) => return failed(code),
    };
    let name = foreign_label(name).unwrap_or_else(|| id.clone());
    let client = match DaemonClient::connect_via(
        Connector::Tailnet(Arc::new(dial)),
        READ_ONLY_SPAWN_TIMEOUT,
    ) {
        Ok(c) => c,
        Err(e) => {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("could not reach {name}: {}", clean(&e.to_string())),
            )
        }
    };
    match remote_listing(&client) {
        Ok(listing) => to_response(&listing),
        Err(e) => ControlResponse::error(EXIT_FAILURE, format!("{name}: {}", clean(&e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: Option<&str>, needs_repair: bool) -> DeviceView {
        DeviceView {
            id: id.into(),
            name: name.map(String::from),
            stable_node_id: "nX".into(),
            login: "dono@example.com".into(),
            created_at: 1,
            last_used_at: None,
            needs_repair,
            connected_here: 0,
        }
    }

    const A: &str = "tailnet:aaaa";
    const B: &str = "tailnet:bbbb";
    const C: &str = "tailnet:cccc";

    #[test]
    fn a_device_is_found_by_its_id_or_its_exact_name() {
        let devices = [
            device(A, Some("tyba-a1b2c3"), false),
            device(B, Some("twin"), false),
            device(C, Some("twin"), false),
        ];
        assert_eq!(resolve_device(&devices, A).unwrap(), A);
        assert_eq!(resolve_device(&devices, " tyba-a1b2c3 ").unwrap(), A);
        // O id vence o nome; nome repetido não escolhe.
        let twin = resolve_device(&devices, "twin").unwrap_err();
        assert_eq!(twin.code, Some(EXIT_TARGET));
        assert!(twin.error.unwrap().contains("tyba hosts"));
        assert_eq!(resolve_device(&devices, B).unwrap(), B);
        // Prefixo do nome ou do id não vale.
        for partial in ["tyba-a1", "tailnet:aa", "aaaa", ""] {
            let r = resolve_device(&devices, partial).unwrap_err();
            assert_eq!(r.code, Some(EXIT_TARGET), "{partial}");
        }
    }

    #[test]
    fn a_device_that_needs_repairing_is_refused() {
        let devices = [device(A, Some("tyba-a1b2c3"), true)];
        let r = resolve_device(&devices, "tyba-a1b2c3").unwrap_err();
        assert_eq!(r.code, Some(EXIT_FAILURE));
        assert!(r.error.unwrap().contains("paired again"));
    }

    /// O nome vem do coordenador (texto de fora): sai redigido.
    #[test]
    fn host_names_leave_redacted() {
        let devices = [device(A, Some("box AKIAZZZZEXAMPLE00000"), false)];
        let hosts = host_entries(&devices);
        assert!(!hosts[0].name.as_deref().unwrap().contains("AKIAZZZZ"));
        assert_eq!(hosts[0].id, A);
    }
}
