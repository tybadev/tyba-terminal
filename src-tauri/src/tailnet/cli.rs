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

use super::gate::registry::{peer_layout, visible_ptys};
use super::service::{DeviceView, Service};
use crate::cli::from_daemon::listing_from_registry;
use crate::cli::{
    ControlResponse, HostEntry, HostListing, HostRef, Listing, EXIT_FAILURE, EXIT_TARGET,
    EXIT_USAGE,
};
use crate::daemon::client::foreign_label;
use crate::daemon::client::{Connector, DaemonClient};
use crate::session::redact::redact;

/// O prazo de spawn do cliente de uma conexão só de leitura (não abre nada).
const READ_ONLY_SPAWN_TIMEOUT: Duration = Duration::from_secs(20);

/// O prazo total do `-S`, do dial ao fim da lista: abaixo do teto de 10 s
/// com que a CLI espera o app (gate de correção da S6a). Os prazos do link
/// das abas remotas não mudam; só este atendimento desiste antes.
pub const LISTING_DEADLINE: Duration = Duration::from_secs(8);

/// Por que a lista de um aparelho não veio.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// O portão de lá não atendeu (ou não no prazo).
    Unreachable(String),
    /// Atendeu, mas a lista não serviu (recusa, layout inválido).
    Refused(String),
}

/// Conecta por `connector` e lê a lista, tudo dentro de `deadline`. Passado
/// o prazo, responde sem esperar: a tentativa segue numa thread até os
/// prazos dela e é largada (a conexão fecha quando ela acaba).
pub fn read_within(connector: Connector, deadline: Duration) -> Result<Listing, ReadFailure> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("tyba-cli-tailnet".into())
        .spawn(move || {
            let r = match DaemonClient::connect_via(connector, READ_ONLY_SPAWN_TIMEOUT) {
                Ok(client) => remote_listing(&client).map_err(ReadFailure::Refused),
                Err(e) => Err(ReadFailure::Unreachable(e.to_string())),
            };
            let _ = tx.send(r);
        });
    if spawned.is_err() {
        return Err(ReadFailure::Unreachable("no thread".into()));
    }
    match rx.recv_timeout(deadline) {
        Ok(r) => r,
        Err(_) => Err(ReadFailure::Unreachable(format!(
            "no answer in {} s",
            deadline.as_secs()
        ))),
    }
}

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
/// ao portão de lá. O layout que chega é conferido como entrada de fora e
/// limpo como o portão limpa.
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
    // O mesmo recorte e a mesma limpeza do portão de lá
    // ([`peer_layout`]): um par forjado (ou de outra versão) não põe
    // controle, bidi nem invisível nos rótulos e títulos deste terminal.
    let layout = peer_layout(layout, &visible_ptys(&ptys));
    Ok(listing_from_registry(&layout, &ptys))
}

/// Texto que pode ter vindo do outro aparelho (erro do cliente): redigido e
/// sem caractere de controle, antes de ir ao terminal de quem chamou.
fn clean(text: &str) -> String {
    redact(text)
        .chars()
        .map(|c| {
            if c.is_control()
                || (tyba_ptyd::protocol::invisible(c) && !tyba_ptyd::protocol::composes(c))
            {
                '?'
            } else {
                c
            }
        })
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
    let host = HostRef {
        id: id.clone(),
        name: foreign_label(name),
    };
    let shown = host.name.clone().unwrap_or_else(|| id.clone());
    match read_within(Connector::Tailnet(Arc::new(dial)), LISTING_DEADLINE) {
        // A resposta leva o aparelho resolvido: é o que a CLI exige para
        // dizer que a lista é dele ([`HostListing`]).
        Ok(listing) => to_response(&HostListing { host, listing }),
        Err(ReadFailure::Unreachable(e)) => ControlResponse::error(
            EXIT_FAILURE,
            format!("could not reach {shown}: {}", clean(&e)),
        ),
        Err(ReadFailure::Refused(e)) => {
            ControlResponse::error(EXIT_FAILURE, format!("{shown}: {}", clean(&e)))
        }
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

    /// Um par forjado: atende como um daemon pelo portão, com um layout cujos
    /// rótulos trazem bidi e invisíveis.
    struct ForgedPeer(tyba_registry::Layout, uuid::Uuid);

    impl crate::daemon::client::Dial for ForgedPeer {
        fn dial(
            &self,
        ) -> Result<(std::os::unix::net::UnixStream, crate::daemon::client::Keep), String> {
            use tyba_ptyd::protocol::{
                read_frame, write_frame, Frame, PtyInfo, RegistryVersion, Reply, Request, Sweep,
            };
            let (ours, theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            let (layout, pty) = (self.0.clone(), self.1);
            std::thread::spawn(move || {
                let mut out = theirs.try_clone().unwrap();
                let mut input = std::io::BufReader::new(theirs);
                while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                    let frame = match f.header {
                        Request::Hello { v } => Frame::new(Reply::HelloOk { v, pid: 1 }),
                        Request::List { seq } => Frame::new(Reply::Ptys {
                            seq,
                            ptys: vec![PtyInfo {
                                id: pty,
                                pid: None,
                                cols: 80,
                                rows: 24,
                                exited: None,
                                meta: None,
                                sweep: Sweep::Never,
                                attached: false,
                                label: None,
                            }],
                        }),
                        Request::RegistryGet { seq } => Frame::with_body(
                            Reply::Registry {
                                seq,
                                version: RegistryVersion {
                                    instance: uuid::Uuid::nil(),
                                    generation: 1,
                                },
                            },
                            serde_json::to_vec(&layout).unwrap(),
                        ),
                        _ => continue,
                    };
                    if write_frame(&mut out, &frame).is_err() {
                        return;
                    }
                }
            });
            Ok((ours, Arc::new(())))
        }
    }

    /// Gate da S6a: o lado que lê limpa como o portão. Um par forjado manda
    /// `"ok\u{202E}txt.exe"` e invisíveis no rótulo e no título; nada disso
    /// chega à lista nem à tabela do `tyba session|tab ls -S`.
    #[test]
    fn a_forged_peer_cannot_put_bidi_or_invisibles_in_the_listing() {
        use tyba_registry::{Layout, Session, Tab};
        let pty = uuid::Uuid::new_v4();
        let mut tab = Tab::from_pty(pty);
        tab.title = Some("build\u{2066}x\u{2069}".into());
        let mut zero_width = Tab::from_view("diff\u{200B}:x");
        zero_width.title = Some("a\u{200B}b".into());
        let mut session = Session::new("ok\u{202E}txt.exe", None, tab, Default::default());
        session.tabs.push(zero_width);
        let layout = Layout {
            active_session: Some(session.id),
            sessions: vec![session],
        };
        let client = DaemonClient::connect_via(
            Connector::Bridge(Arc::new(ForgedPeer(layout, pty))),
            Duration::from_secs(5),
        )
        .unwrap();
        let listing = remote_listing(&client).unwrap();
        let json = serde_json::to_string(&listing).unwrap();
        for bad in ['\u{202E}', '\u{2066}', '\u{2069}', '\u{200B}'] {
            assert!(!json.contains(bad), "{bad:?} saiu: {json:?}");
        }
        assert_eq!(listing.workspaces[0].panes[0].id, pty.to_string());
    }

    /// Um portão que aceita a conexão e nunca responde (aparelho fora do
    /// ar, ou travado).
    struct Silent(std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>);

    impl crate::daemon::client::Dial for Silent {
        fn dial(
            &self,
        ) -> Result<(std::os::unix::net::UnixStream, crate::daemon::client::Keep), String> {
            let (ours, theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            self.0.lock().unwrap().push(theirs);
            Ok((ours, Arc::new(())))
        }
    }

    /// Gate de correção da S6a: o `-S` responde "não alcançou" dentro do
    /// prazo dele, sem esperar os prazos do cliente remoto (20 s e mais).
    #[test]
    fn an_unreachable_device_answers_within_the_deadline() {
        let dial = Arc::new(Silent(Default::default()));
        let started = std::time::Instant::now();
        let r = read_within(Connector::Bridge(dial), Duration::from_millis(300));
        assert!(matches!(r, Err(ReadFailure::Unreachable(_))), "{r:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            LISTING_DEADLINE < Duration::from_secs(10),
            "abaixo do teto da CLI"
        );
    }

    /// As mensagens de erro vindas do par também saem sem bidi e invisíveis.
    #[test]
    fn error_text_from_the_peer_is_cleaned() {
        let shown = clean("ok\u{202E}txt.exe \u{200B}\u{2066}\u{1b}[31m");
        assert!(!shown
            .chars()
            .any(|c| c.is_control() || tyba_ptyd::protocol::invisible(c)));
        assert!(shown.starts_with("ok?txt.exe"), "{shown:?}");
        // Emoji composto passa inteiro.
        assert_eq!(clean("👩\u{200D}💻 ⚙\u{FE0F}"), "👩\u{200D}💻 ⚙\u{FE0F}");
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
