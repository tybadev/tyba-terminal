//! O daemon remoto de cada Host, como o TYBA o guarda (bloco R1, tela):
//! o consentimento do dono e a última conferência. Configurações › Hosts SSH
//! mostra isto sem conectar a nada (escolha 4 do quadro RemotoR1); só
//! "Conferir de novo", "Instalar", "Remover do servidor" e o login de uma
//! sessão integrada atualizam.
//!
//! Mora na tabela `settings`, chave [`SETTING_KEY`], fora do `pref.*`: o
//! `set_pref` genérico do webview não a alcança, e o consentimento só muda
//! pelos commands do [`super::flow`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::hello_list::{HelloList, HelloListError, RemoteSession, Via};
use super::locate::{Component, Located, UnsafeReason};
use crate::session::store::Store;

pub const SETTING_KEY: &str = "remote.daemon";

/// O que o dono respondeu ao "Instalar o daemon do TYBA em <host>?".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Consent {
    /// Ainda não respondeu, "Agora não", ou removeu o daemon: pergunta na
    /// próxima conexão.
    #[default]
    Ask,
    /// "Instalar": vale para esta versão do TYBA; a próxima pergunta de novo.
    Version { version: String },
    /// "Sempre neste host": instala e atualiza sem perguntar.
    Always,
    /// "Nunca neste host": não pergunta mais; "Permitir" desfaz.
    Never,
}

/// O que fazer quando uma sessão integrada loga num host sem o daemon desta
/// versão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Nada: "Nunca neste host".
    Quiet,
    /// O cartão de consentimento no pane.
    Ask,
    /// Instala sem perguntar ("Sempre", ou "Instalar" desta mesma versão).
    Install,
}

impl Consent {
    pub fn offer(&self, version: &str) -> Offer {
        match self {
            Self::Never => Offer::Quiet,
            Self::Always => Offer::Install,
            Self::Version { version: v } if v == version => Offer::Install,
            Self::Version { .. } | Self::Ask => Offer::Ask,
        }
    }
}

/// Como o TYBA falou com o daemon na última conferência.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// Socket Unix encaminhado pelo `ssh`.
    Forwarded,
    /// O servidor recusa encaminhar socket Unix (`AllowStreamLocalForwarding
    /// no`), e o TYBA fala pela ponte por stdio (escolha 9: a linha azul).
    Bridged,
}

/// O estado do daemon no host, como a última conferência viu. Texto que veio
/// do host (`os`, `arch`, `detail`) já chega redigido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Daemon {
    /// O `tyba-ptyd` desta versão está lá com o sha256 deste TYBA. Os campos
    /// opcionais só existem quando o daemon atendeu (ou recusou o túnel).
    Installed {
        version: String,
        /// `~/.tyba/remote-server/tyba-ptyd-<versão>`.
        path: String,
        /// A pasta do socket no host, com a barra final.
        socket_dir: Option<String>,
        /// `false` quando o socket caiu na `/tmp` (o host não tem linger
        /// para o usuário).
        linger: Option<bool>,
        link: Option<Link>,
        sessions: Option<Vec<RemoteSession>>,
        /// Um daemon anterior (protocolo v7) vivo no host, com sessões (SSH
        /// fase 2, decisão 7): o aviso com "Encerrar daemon anterior".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<super::previous::PreviousDaemon>,
    },
    /// Sem o binário desta versão (ou com um que não confere): "Sem daemon",
    /// com "Instalar". Daemon de outra versão também cai aqui (escolha 5).
    Missing,
    /// Um elo da cadeia não se confere: nunca se usa nem sobrescreve.
    Unsafe {
        component: Component,
        reason: UnsafeReason,
    },
    /// SO/arquitetura sem binário neste TYBA.
    Unsupported { os: String, arch: String },
    /// Sem `sha256sum` nem `shasum` no host: "Não suportado" (escolha 6).
    NoHashTool,
    /// A conferência não chegou ao fim (ssh, ensure, daemon), ou a pasta de
    /// hooks não se confere.
    Failed {
        detail: String,
        /// `Some`: o binário confere e o daemon atendeu, só a pasta de hooks
        /// falhou. A linha mostra "Remover do servidor" (o único reparo de
        /// uma pasta mexida), e estas são as sessões que a confirmação conta.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remove: Option<Vec<RemoteSession>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    pub at_ms: i64,
    pub daemon: Daemon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HostDaemon {
    #[serde(default)]
    pub consent: Consent,
    /// "Não avisar de novo em <host>": o cartão de "instalado" não volta ao
    /// pane; o aviso de linger segue no detalhe do host.
    #[serde(default)]
    pub quiet_installed: bool,
    #[serde(default)]
    pub checked: Option<Checked>,
}

/// O socket do daemon remoto fora do runtime dir: a pasta por uid sob
/// `temp_dir()` (`<tag>-channel-<uid>`, `tyba_ptyd::paths`), que o `ensure`
/// só usa quando o usuário não tem linger.
pub fn without_linger(socket: &str) -> bool {
    let Some(dir) = std::path::Path::new(socket)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    else {
        return false;
    };
    ["tyba-channel-", "tyba-dev-channel-"].iter().any(|tag| {
        dir.strip_prefix(tag)
            .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn socket_dir(socket: &str) -> Option<String> {
    let parent = std::path::Path::new(socket).parent()?.to_str()?;
    Some(format!("{}/", parent.trim_end_matches('/')))
}

fn installed(path: &str) -> Daemon {
    Daemon::Installed {
        version: tyba_ptyd::VERSION.to_string(),
        path: format!("~/{path}"),
        socket_dir: None,
        linger: None,
        link: None,
        sessions: None,
        previous: None,
    }
}

fn redacted(text: &str) -> String {
    crate::session::redact::redact(text).into_owned()
}

impl Daemon {
    /// Só o `locate`: nada além do binário.
    pub fn from_located(located: &Located) -> Self {
        match located {
            Located::Ready { path, .. } => installed(path),
            Located::Missing { .. } | Located::Mismatch { .. } => Self::Missing,
            Located::Unsafe {
                component, reason, ..
            } => Self::Unsafe {
                component: *component,
                reason: *reason,
            },
            Located::Unsupported { os, arch } => Self::Unsupported {
                os: redacted(os),
                arch: redacted(arch),
            },
            Located::NoHashTool { .. } => Self::NoHashTool,
        }
    }

    /// A conferência inteira (`remote_daemon_hello_list`).
    pub fn from_hello(result: &Result<HelloList, HelloListError>) -> Self {
        let path = || super::locate::candidate_path(tyba_ptyd::VERSION).unwrap_or_default();
        match result {
            Ok(HelloList::NotReady { located }) => Self::from_located(located),
            Ok(HelloList::Listed {
                socket,
                via,
                sessions,
                ..
            }) => Self::Installed {
                version: tyba_ptyd::VERSION.to_string(),
                path: format!("~/{}", path()),
                socket_dir: socket_dir(socket).map(|d| redacted(&d)),
                linger: Some(!without_linger(socket)),
                link: Some(match via {
                    Via::Forward => Link::Forwarded,
                    Via::Bridge => Link::Bridged,
                }),
                sessions: Some(sessions.clone()),
                previous: None,
            },
            // Túnel e ponte recusados (`StreamLocalRefused`) = nenhuma
            // conversa com o daemon: falha, nunca "instalado".
            Err(e) => Self::Failed {
                detail: redacted(&e.to_string()),
                remove: None,
            },
        }
    }
}

pub type States = BTreeMap<String, HostDaemon>;

/// Valor ausente ou quebrado vira vazio: tudo volta a "perguntar". Uma
/// entrada ilegível some sozinha; os outros hosts ficam (gate do #512).
pub fn load(store: &Store) -> States {
    let Some(raw) = store.get_setting(SETTING_KEY).ok().flatten() else {
        return States::new();
    };
    let Ok(entries) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&raw) else {
        return States::new();
    };
    entries
        .into_iter()
        .filter_map(|(id, value)| Some((id, serde_json::from_value(value).ok()?)))
        .collect()
}

/// Ler, mudar o host e gravar sob um lock: o login de uma sessão e um clique
/// nas Configurações não perdem um ao outro.
static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn save(store: &Store, all: &States) -> Result<(), String> {
    let raw = serde_json::to_string(all).map_err(|e| e.to_string())?;
    store
        .set_setting(SETTING_KEY, &raw)
        .map_err(|e| e.to_string())
}

pub fn update(
    store: &Store,
    host_id: &str,
    change: impl FnOnce(&mut HostDaemon),
) -> Result<HostDaemon, String> {
    let _guard = LOCK.lock();
    let mut all = load(store);
    let entry = all.entry(host_id.to_string()).or_default();
    change(entry);
    let out = entry.clone();
    save(store, &all)?;
    Ok(out)
}

/// Esquece o host (registro apagado, ou o destino mudou): o consentimento
/// era dado àquele servidor, não ao id. `true` se havia entrada.
pub fn forget(store: &Store, host_id: &str) -> Result<bool, String> {
    let _guard = LOCK.lock();
    let mut all = load(store);
    if all.remove(host_id).is_none() {
        return Ok(false);
    }
    save(store, &all)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::locate::Target;

    #[test]
    fn oferta_por_consentimento() {
        let v = "2.0.1";
        assert_eq!(Consent::Ask.offer(v), Offer::Ask);
        assert_eq!(Consent::Never.offer(v), Offer::Quiet);
        assert_eq!(Consent::Always.offer(v), Offer::Install);
        let once = Consent::Version { version: v.into() };
        assert_eq!(once.offer(v), Offer::Install);
        // "Instalar" vale só para esta versão: a próxima pergunta de novo.
        assert_eq!(once.offer("2.0.2"), Offer::Ask);
    }

    #[test]
    fn linger_pela_pasta_do_socket() {
        assert!(without_linger("/tmp/tyba-channel-1000/daemon-2.0.1.sock"));
        assert!(without_linger("/var/tmp/tyba-dev-channel-42/d.sock"));
        assert!(!without_linger("/run/user/1000/tyba/daemon-2.0.1.sock"));
        assert!(!without_linger("/tmp/tyba-channel-/d.sock"));
        assert!(!without_linger("/tmp/tyba-channel-10a/d.sock"));
        assert!(!without_linger("/tmp/outro-channel-1000/d.sock"));
        assert!(!without_linger("d.sock"));
        assert_eq!(
            socket_dir("/tmp/tyba-channel-1000/d.sock").as_deref(),
            Some("/tmp/tyba-channel-1000/")
        );
    }

    #[test]
    fn conferencia_listada_guarda_socket_linger_e_sessoes() {
        let got = Daemon::from_hello(&Ok(HelloList::Listed {
            v: 6,
            app: tyba_ptyd::VERSION.into(),
            socket: "/tmp/tyba-channel-1000/d.sock".into(),
            via: Via::Forward,
            sessions: vec![],
        }));
        match got {
            Daemon::Installed {
                path,
                socket_dir,
                linger,
                link,
                sessions,
                ..
            } => {
                assert!(
                    path.starts_with("~/.tyba/remote-server/tyba-ptyd-"),
                    "{path}"
                );
                assert_eq!(socket_dir.as_deref(), Some("/tmp/tyba-channel-1000/"));
                assert_eq!(linger, Some(false));
                assert_eq!(link, Some(Link::Forwarded));
                assert_eq!(sessions, Some(vec![]));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Encaixe com o #511: a conversa que passou pela ponte fica marcada
    /// (a linha azul da escolha 9).
    #[test]
    fn conferencia_pela_ponte_marca_a_ligacao() {
        let got = Daemon::from_hello(&Ok(HelloList::Listed {
            v: 6,
            app: tyba_ptyd::VERSION.into(),
            socket: "/tmp/tyba-channel-1000/d.sock".into(),
            via: Via::Bridge,
            sessions: vec![],
        }));
        assert!(matches!(
            got,
            Daemon::Installed {
                link: Some(Link::Bridged),
                ..
            }
        ));
    }

    /// Encaixe com o #511: túnel e ponte recusados = sem conversa, e o texto
    /// do host chega redigido.
    #[test]
    fn tunel_e_ponte_recusados_nao_e_instalado() {
        let secret = format!("sk-{}", "c".repeat(40));
        let got = Daemon::from_hello(&Err(HelloListError::StreamLocalRefused {
            bridge: format!("recusado {secret}"),
        }));
        match got {
            Daemon::Failed { detail, .. } => {
                assert!(detail.contains("AllowStreamLocalForwarding"), "{detail}");
                assert!(!detail.contains(&secret), "{detail}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn locate_vira_estado_da_tela() {
        let t = Target::LinuxX86_64;
        assert_eq!(
            Daemon::from_located(&Located::Mismatch {
                target: t,
                path: "p".into()
            }),
            Daemon::Missing
        );
        assert_eq!(
            Daemon::from_located(&Located::NoHashTool {
                target: t,
                path: "p".into()
            }),
            Daemon::NoHashTool
        );
        assert_eq!(
            Daemon::from_located(&Located::Unsafe {
                target: t,
                path: "p".into(),
                component: Component::TybaDir,
                reason: UnsafeReason::Writable,
            }),
            Daemon::Unsafe {
                component: Component::TybaDir,
                reason: UnsafeReason::Writable
            }
        );
    }

    #[test]
    fn erro_com_texto_do_host_chega_redigido() {
        let secret = format!("sk-{}", "a".repeat(40));
        let got = Daemon::from_hello(&Err(HelloListError::Daemon(format!("falhou {secret}"))));
        match got {
            Daemon::Failed { detail, .. } => assert!(!detail.contains(&secret), "{detail}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn grava_por_host_e_valor_quebrado_vira_padrao() {
        let store = Store::open_in_memory().unwrap();
        assert!(load(&store).is_empty());
        update(&store, "h1", |h| h.consent = Consent::Never).unwrap();
        update(&store, "h2", |h| h.quiet_installed = true).unwrap();
        let all = load(&store);
        assert_eq!(all["h1"].consent, Consent::Never);
        assert!(all["h2"].quiet_installed);
        assert_eq!(all["h2"].consent, Consent::Ask);

        store.set_setting(SETTING_KEY, "{quebrado").unwrap();
        assert!(load(&store).is_empty());
    }

    /// Gate do #512 (7): uma entrada ilegível não leva os outros hosts.
    #[test]
    fn entrada_ilegivel_nao_zera_os_outros_hosts() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting(
                SETTING_KEY,
                r#"{"h1":{"consent":{"kind":"always"}},"h2":{"consent":{"kind":"de-outra-versao"}},"h3":7}"#,
            )
            .unwrap();
        let all = load(&store);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all["h1"].consent, Consent::Always);
        update(&store, "h4", |h| h.quiet_installed = true).unwrap();
        assert_eq!(load(&store)["h1"].consent, Consent::Always);
    }

    /// Gate do #512 (3): esquecer um host só tira a entrada dele.
    #[test]
    fn esquecer_tira_so_o_host() {
        let store = Store::open_in_memory().unwrap();
        update(&store, "h1", |h| h.consent = Consent::Always).unwrap();
        update(&store, "h2", |h| h.consent = Consent::Never).unwrap();
        assert!(forget(&store, "h1").unwrap());
        assert!(!forget(&store, "h1").unwrap());
        let all = load(&store);
        assert!(!all.contains_key("h1"));
        assert_eq!(all["h2"].consent, Consent::Never);
    }

    /// Gate do #512 (8): a pasta do socket passa pela redação antes de
    /// ser gravada.
    #[test]
    fn pasta_do_socket_gravada_redigida() {
        let secret = format!("sk-{}", "b".repeat(40));
        let got = Daemon::from_hello(&Ok(HelloList::Listed {
            v: 6,
            app: tyba_ptyd::VERSION.into(),
            socket: format!("/run/user/{secret}/tyba/d.sock"),
            via: Via::Forward,
            sessions: vec![],
        }));
        match got {
            Daemon::Installed { socket_dir, .. } => {
                let dir = socket_dir.unwrap();
                assert!(!dir.contains(&secret), "{dir}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn forma_do_ipc_ts() {
        let json = serde_json::to_value(HostDaemon {
            consent: Consent::Version {
                version: "2.0.1".into(),
            },
            quiet_installed: false,
            checked: Some(Checked {
                at_ms: 1,
                daemon: Daemon::Unsupported {
                    os: "Darwin".into(),
                    arch: "arm64".into(),
                },
            }),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "consent": { "kind": "version", "version": "2.0.1" },
                "quiet_installed": false,
                "checked": {
                    "at_ms": 1,
                    "daemon": { "state": "unsupported", "os": "Darwin", "arch": "arm64" }
                }
            })
        );
    }
}
