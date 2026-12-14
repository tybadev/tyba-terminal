//! Estados do nó e o que o core mostra deles. Puro: sem processo nem E/S.
//!
//! Todo texto que vem do coordenador ou do par (`login`, `node_name`, `tags`,
//! `stable_node_id`, `dns_name`) passa por `clean_label`; o que não passa vira
//! `None` (ou some da lista). A URL de login só sai daqui se for `https` no
//! host do coordenador oficial ([`login_url`]).

use std::net::{IpAddr, SocketAddr};

use serde::Serialize;
#[cfg(unix)]
use tyba_ptyd::protocol::clean_label;

/// O `tyba-ptyd` (dono do `clean_label`) não existe no Windows, e lá o nó
/// nunca sobe (`Failed("unsupported")`): nenhum texto passa, fecha-se.
#[cfg(not(unix))]
fn clean_label(_: Option<String>) -> Option<String> {
    None
}

use super::proto::{RawPeer, RawSelf, RawStatus};

/// O único coordenador aceito por enquanto. Headscale (coordenador próprio,
/// decisão do dono de 2026-12-10) fica fora do T2: entra com a opção de URL
/// nas Configurações, e aí o host vem dela.
pub const LOGIN_HOST: &str = "login.tailscale.com";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum NodeState {
    Off,
    Starting,
    /// `url` só quando validada; `None` enquanto o coordenador não mandou.
    NeedsLogin {
        url: Option<String>,
    },
    /// Logado, mas o dono do tailnet ainda tem de aprovar a máquina no
    /// painel de admin (`NeedsMachineAuth`). Não é `Starting`: só anda com
    /// uma ação da pessoa fora do app.
    NeedsApproval,
    Running {
        me: SelfInfo,
    },
    Failed {
        reason: String,
    },
}

/// Se o portão escuta (T6b). Falha no `listen` não derruba o nó: ele segue
/// `Running`, só discando, e isto diz que não está servindo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "serving", rename_all = "camelCase")]
pub enum Serving {
    /// Sem portão, ou o nó ainda não chegou a `Running`.
    No,
    Listening,
    /// O `listen` falhou (uma tentativa por subida do auxiliar).
    Failed {
        reason: String,
    },
}

impl NodeState {
    pub fn failed(reason: &str) -> NodeState {
        NodeState::Failed {
            reason: reason.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfInfo {
    pub login: Option<String>,
    pub user_id: i64,
    pub stable_node_id: Option<String>,
    pub dns_name: Option<String>,
    pub ips: Vec<IpAddr>,
    /// RFC 3339; `None` = a chave não expira. Quando passa, o nó volta a
    /// `NeedsLogin` e o core pede um `login` novo.
    pub key_expiry: Option<String>,
}

impl SelfInfo {
    pub fn from_raw(raw: &RawSelf) -> SelfInfo {
        SelfInfo {
            login: label(&raw.login),
            user_id: raw.user_id,
            stable_node_id: label(&raw.stable_node_id),
            dns_name: label(&raw.dns_name),
            ips: raw.ips.iter().filter_map(|s| s.parse().ok()).collect(),
            key_expiry: raw.key_expiry.as_deref().and_then(|t| {
                chrono::DateTime::parse_from_rfc3339(t)
                    .ok()
                    .map(|d| d.to_rfc3339())
            }),
        }
    }
}

/// O par de uma conexão (WhoIs), já limpo. Informação, não decisão: quem
/// autoriza é o portão (T5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub login: Option<String>,
    pub user_id: i64,
    pub stable_node_id: Option<String>,
    pub node_name: Option<String>,
    /// Só as tags que passam no `clean_label`, para mostrar.
    pub tags: Vec<String>,
    /// Se o par tem **alguma** tag, inclusive as que o `clean_label` tirou de
    /// `tags`: a recusa de nó com tag (T4) olha este, nunca a lista limpa.
    pub tagged: bool,
    pub shared: bool,
    pub addr: Option<SocketAddr>,
}

impl PeerInfo {
    pub fn from_raw(raw: &RawPeer) -> PeerInfo {
        PeerInfo {
            login: label(&raw.login),
            user_id: raw.user_id,
            stable_node_id: label(&raw.stable_node_id),
            node_name: label(&raw.node_name),
            tags: raw.tags.iter().filter_map(|t| label(t)).collect(),
            tagged: !raw.tags.is_empty(),
            shared: raw.shared,
            addr: raw.addr.parse().ok(),
        }
    }
}

fn label(s: &str) -> Option<String> {
    clean_label(Some(s.to_string()))
}

/// A URL de login que pode ir para a tela: `https`, host exatamente
/// [`LOGIN_HOST`], sem usuário/senha, sem porta fora da padrão, sem
/// fragmento, e só ASCII visível (nada de controle, branco, bidi ou letra que
/// imita outra). Devolve a forma normalizada.
pub fn login_url(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 2048 || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let u = reqwest::Url::parse(raw).ok()?;
    let ok = u.scheme() == "https"
        && u.host_str() == Some(LOGIN_HOST)
        && u.username().is_empty()
        && u.password().is_none()
        && u.port().is_none()
        && u.fragment().is_none();
    ok.then(|| u.to_string())
}

/// Quantas leituras em `NeedsLogin` sem URL antes de pedir um `login` num nó
/// novo (o `tsnet` costuma começar o login sozinho).
const EMPTY_URL_POLLS: u32 = 5;

/// O que a última leitura disse e o que fazer em seguida.
#[derive(Debug, Default)]
pub struct Tracker {
    was_running: bool,
    login_sent: bool,
    empty_polls: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub state: NodeState,
    /// Mandar `login` agora (uma vez por queda).
    pub request_login: bool,
}

impl Tracker {
    /// `url` é a resposta crua de `login-url` (só pedida em `NeedsLogin`).
    pub fn step(&mut self, st: &RawStatus, url: Option<&str>) -> Step {
        let state = match (st.state.as_str(), &st.self_) {
            ("Running", Some(me)) => {
                self.was_running = true;
                self.login_sent = false;
                self.empty_polls = 0;
                NodeState::Running {
                    me: SelfInfo::from_raw(me),
                }
            }
            ("NeedsLogin", _) => {
                let raw = url.unwrap_or("");
                if raw.is_empty() {
                    self.empty_polls = self.empty_polls.saturating_add(1);
                    let need = !self.login_sent
                        && (self.was_running || self.empty_polls >= EMPTY_URL_POLLS);
                    if need {
                        self.login_sent = true;
                    }
                    return Step {
                        state: NodeState::NeedsLogin { url: None },
                        request_login: need,
                    };
                }
                self.empty_polls = 0;
                match login_url(raw) {
                    Some(url) => NodeState::NeedsLogin { url: Some(url) },
                    None => NodeState::failed("bad_login_url"),
                }
            }
            ("NeedsMachineAuth", _) => NodeState::NeedsApproval,
            ("Running", None) | ("NoState", _) | ("Starting", _) => NodeState::Starting,
            ("Stopped", _) => NodeState::failed("stopped"),
            _ => NodeState::failed("unknown_state"),
        };
        Step {
            state,
            request_login: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_self() -> RawSelf {
        RawSelf {
            login: "dono@example.com".into(),
            user_id: 7,
            stable_node_id: "nSynth1".into(),
            dns_name: "tyba-abc123.example.ts.net.".into(),
            ips: vec![
                "100.64.0.1".into(),
                "fd7a:115c:a1e0::1".into(),
                "lixo".into(),
            ],
            key_expiry: Some("2027-06-01T00:00:00Z".into()),
        }
    }

    fn status(state: &str, me: bool) -> RawStatus {
        RawStatus {
            state: state.into(),
            self_: me.then(raw_self),
        }
    }

    #[test]
    fn login_url_accepts_only_the_official_https_host() {
        assert_eq!(
            login_url("https://login.tailscale.com/a/abc123").as_deref(),
            Some("https://login.tailscale.com/a/abc123")
        );
        assert!(login_url("https://LOGIN.tailscale.com/a/x").is_some());
        assert!(login_url("https://login.tailscale.com:443/a/x").is_some());
        for bad in [
            "",
            "http://login.tailscale.com/a/x",
            "https://login.tailscale.com.evil.example/a/x",
            "https://evil.example/login.tailscale.com",
            "https://login.tailscale.com@evil.example/a/x",
            "https://user@login.tailscale.com/a/x",
            "https://login.tailscale.com:8443/a/x",
            "https://login.tailscale.com./a/x",
            "https://lоgin.tailscale.com/a/x", // 'о' cirílico
            "https://login.tailscale.com/a/x#frag",
            "https://login.tailscale.com/a/x\u{202e}",
            "https://login.tailscale.com/a/x y",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://headscale.example/register/x",
        ] {
            assert_eq!(login_url(bad), None, "{bad:?}");
        }
        assert_eq!(
            login_url(&format!(
                "https://login.tailscale.com/a/{}",
                "x".repeat(2100)
            )),
            None
        );
    }

    #[test]
    fn untrusted_text_goes_through_clean_label() {
        let peer = PeerInfo::from_raw(&RawPeer {
            login: "a\u{202e}b@x".into(),
            user_id: 1,
            stable_node_id: "n\u{0}1".into(),
            node_name: "ok-name".into(),
            tags: vec!["tag:ci".into(), "tag:\u{200b}x".into(), "".into()],
            shared: true,
            addr: "100.64.0.9:41641".into(),
        });
        assert_eq!(peer.login, None);
        assert_eq!(peer.stable_node_id, None);
        assert_eq!(peer.node_name.as_deref(), Some("ok-name"));
        assert_eq!(peer.tags, vec!["tag:ci"]);
        assert!(peer.tagged);
        // Só tags que o `clean_label` tira: a lista fica vazia, mas o par
        // continua marcado como com tag.
        let hidden = PeerInfo::from_raw(&RawPeer {
            login: "a@x".into(),
            user_id: 1,
            stable_node_id: "n1".into(),
            node_name: "x".into(),
            tags: vec!["tag:\u{200b}ci".into()],
            shared: false,
            addr: "".into(),
        });
        assert!(hidden.tags.is_empty() && hidden.tagged);
        assert!(peer.shared);
        assert!(peer.addr.is_some());
        let me = SelfInfo::from_raw(&RawSelf {
            dns_name: "x\ny".into(),
            key_expiry: Some("amanhã".into()),
            ..raw_self()
        });
        assert_eq!(me.dns_name, None);
        assert_eq!(me.key_expiry, None);
        assert_eq!(me.ips.len(), 2);
    }

    #[test]
    fn running_exposes_self_and_key_expiry() {
        let mut t = Tracker::default();
        let s = t.step(&status("Running", true), None);
        let NodeState::Running { me } = s.state else {
            panic!("{s:?}")
        };
        assert_eq!(me.key_expiry.as_deref(), Some("2027-06-01T00:00:00+00:00"));
        assert_eq!(me.login.as_deref(), Some("dono@example.com"));
        assert!(!s.request_login);
    }

    #[test]
    fn starting_states() {
        let mut t = Tracker::default();
        for st in ["NoState", "Starting"] {
            assert_eq!(t.step(&status(st, false), None).state, NodeState::Starting);
        }
        assert_eq!(
            t.step(&status("Running", false), None).state,
            NodeState::Starting
        );
        assert_eq!(
            t.step(&status("Stopped", false), None).state,
            NodeState::failed("stopped")
        );
        assert_eq!(
            t.step(&status("Weird", false), None).state,
            NodeState::failed("unknown_state")
        );
    }

    #[test]
    fn needs_machine_auth_is_its_own_state() {
        let mut t = Tracker::default();
        let s = t.step(&status("NeedsMachineAuth", true), None);
        assert_eq!(s.state, NodeState::NeedsApproval);
        assert!(!s.request_login);
        assert_eq!(
            serde_json::to_value(&s.state).unwrap(),
            serde_json::json!({"state": "needsApproval"})
        );
    }

    #[test]
    fn fresh_node_waits_for_url_then_asks_login_once() {
        let mut t = Tracker::default();
        for _ in 1..EMPTY_URL_POLLS {
            let s = t.step(&status("NeedsLogin", false), Some(""));
            assert_eq!(s.state, NodeState::NeedsLogin { url: None });
            assert!(!s.request_login);
        }
        assert!(t.step(&status("NeedsLogin", false), Some("")).request_login);
        assert!(!t.step(&status("NeedsLogin", false), Some("")).request_login);
        let s = t.step(
            &status("NeedsLogin", false),
            Some("https://login.tailscale.com/a/abc"),
        );
        assert_eq!(
            s.state,
            NodeState::NeedsLogin {
                url: Some("https://login.tailscale.com/a/abc".into())
            }
        );
    }

    #[test]
    fn expiry_after_running_asks_login_at_once_and_again_after_next_run() {
        let mut t = Tracker::default();
        t.step(&status("Running", true), None);
        let s = t.step(&status("NeedsLogin", true), Some(""));
        assert!(s.request_login, "Running → NeedsLogin pede login na hora");
        assert!(!t.step(&status("NeedsLogin", true), Some("")).request_login);
        t.step(&status("Running", true), None);
        assert!(t.step(&status("NeedsLogin", true), Some("")).request_login);
    }

    #[test]
    fn bad_url_fails_instead_of_showing() {
        let mut t = Tracker::default();
        let s = t.step(&status("NeedsLogin", false), Some("https://evil.example/a"));
        assert_eq!(s.state, NodeState::failed("bad_login_url"));
    }
}
