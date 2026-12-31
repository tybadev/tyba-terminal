//! `tyba session|tab|pane ls` com o app fechado (S4): a lista sai do
//! registro de sessões que o daemon de PTYs guarda.
//!
//! Só leitura, e só destes três comandos. Nada sobe aqui: sem daemon, ou com
//! um daemon sem registro (flag `sessions_in_daemon` desligada, registro
//! vazio, geração 0), quem chama segue com o "TYBA is not running" de sempre.
//!
//! O registro não tem título, tipo nem agente do pane: o pane sai com rótulo
//! vazio, `kind` `unknown` e sem agente. Do que o daemon conta de cada PTY só
//! se usa o id — nunca o `meta` (o token do pane) nem o pid.

use tyba_ptyd::protocol::PtyInfo;
use tyba_registry::Layout;

use super::{short_ids, Listing, PaneEntry, TabEntry, WorkspaceEntry};
use crate::session::redact;

/// O `kind` de um pane que só o app saberia dizer.
pub const UNKNOWN_KIND: &str = "unknown";

/// A mesma montagem do [`super::build_listing`] — ordem da lateral, abas na
/// ordem da barra, panes da esquerda para a direita, ids curtos e posições —
/// a partir do registro. O registro é podado como o app o poda ao abrir
/// ([`Layout::prune_ptys`]): pane cujo PTY o daemon não tem sai, aba de
/// terminal que fica sem pane sai, e o foco cai no que ficou (gate da S4).
pub fn listing_from_registry(layout: &Layout, ptys: &[PtyInfo]) -> Listing {
    let mut layout = layout.clone();
    layout.prune_ptys(&ptys.iter().map(|p| p.id).collect());
    let layout = &layout;
    let ws_ids: Vec<String> = layout.sessions.iter().map(|s| s.id.to_string()).collect();
    let ws_short = short_ids(&ws_ids.iter().map(String::as_str).collect::<Vec<_>>());
    let tab_ids: Vec<String> = layout
        .sessions
        .iter()
        .flat_map(|s| s.tabs.iter().map(|t| t.id.to_string()))
        .collect();
    let mut tab_short =
        short_ids(&tab_ids.iter().map(String::as_str).collect::<Vec<_>>()).into_iter();
    let mut position = 0;
    let workspaces = layout
        .sessions
        .iter()
        .zip(ws_short)
        .map(|(session, short_id)| {
            let mut tabs = Vec::new();
            let mut panes = Vec::new();
            for (t_idx, tab) in session.tabs.iter().enumerate() {
                let tab_id = tab.id.to_string();
                let mut tab_panes = Vec::new();
                for pty in tab.ptys() {
                    position += 1;
                    tab_panes.push(pty.to_string());
                    panes.push(PaneEntry {
                        id: pty.to_string(),
                        position,
                        tab: tab_id.clone(),
                        label: String::new(),
                        kind: UNKNOWN_KIND.into(),
                        agent: None,
                    });
                }
                tabs.push(TabEntry {
                    id: tab_id,
                    short_id: tab_short.next().unwrap_or_default(),
                    position: t_idx + 1,
                    label: tab_label(tab),
                    titled: tab.title.as_deref().is_some_and(|t| !t.trim().is_empty()),
                    active: session.active_tab == Some(tab.id),
                    panes: tab_panes,
                });
            }
            // O registro já grava redigido; redige de novo (cinto e
            // suspensório: um daemon de outra versão, um arquivo mexido).
            let label = redact::redact(&session.label).into_owned();
            WorkspaceEntry {
                id: session.id.to_string(),
                short_id,
                name: label.clone(),
                label,
                active: layout.active_session == Some(session.id),
                tabs,
                panes,
            }
        })
        .collect();
    Listing { workspaces }
}

/// O título da aba; numa aba de tela, o tipo da tela. Aba de terminal sem
/// título fica sem rótulo: o do app viria do título do pane, que só ele tem.
fn tab_label(tab: &tyba_registry::Tab) -> String {
    if let Some(title) = tab.title.as_deref().filter(|t| !t.trim().is_empty()) {
        return redact::redact(title).into_owned();
    }
    match tab.view.as_deref() {
        Some(view) => view.split(':').next().unwrap_or(view).to_string(),
        None => String::new(),
    }
}

/// A lista do daemon em `socket`, ou `None` (sem daemon, sem registro,
/// registro nunca gravado ou vazio, ou qualquer falha): aí vale o "not
/// running". Conecta sem subir nada ([`DaemonClient::connect`], que recusa
/// o socket de outro usuário).
///
/// [`DaemonClient::connect`]: crate::daemon::client::DaemonClient::connect
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn read(socket: &std::path::Path) -> Option<Listing> {
    if !socket.exists() {
        return None;
    }
    let client = crate::daemon::client::DaemonClient::connect(socket).ok()?;
    let (version, layout) = client.registry_get().ok()?;
    if version.generation == 0 || layout.sessions.is_empty() {
        return None;
    }
    let ptys = client.list().ok()?;
    Some(listing_from_registry(&layout, &ptys))
}

#[cfg(test)]
mod tests {
    //! Fixtures sintéticas: rótulos, títulos e ids escritos à mão.

    use chrono::Utc;
    use tyba_ptyd::protocol::{Opaque, Sweep};
    use tyba_registry::{PaneNode, Session, SessionKind, SplitKind, Tab};
    use uuid::Uuid;

    use super::*;
    use crate::cli::{pane_rows, resolve_scope, tab_rows, ControlRequest};

    /// Um token de pane inventado: não pode aparecer em nenhuma saída.
    const META: &str = "tyba-pane-token-sintetico-0000";
    /// Uma chave AWS inventada (formato de `AKIA` + 16), no rótulo.
    const FAKE_KEY: &str = "AKIAZZZZEXAMPLE00000";

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn pty(id: Uuid, exited: Option<Option<i32>>) -> PtyInfo {
        PtyInfo {
            id,
            pid: Some(4242),
            cols: 80,
            rows: 24,
            exited,
            meta: Some(Opaque(META.into())),
            sweep: Sweep::Never,
            attached: false,
            label: Some("synthetic label".into()),
        }
    }

    fn leaf(pane: u128, pty: u128) -> PaneNode {
        PaneNode::Leaf {
            id: id(pane),
            pty: id(pty),
        }
    }

    fn tab(tab_id: u128, title: Option<&str>, view: Option<&str>, root: Option<PaneNode>) -> Tab {
        Tab {
            id: id(tab_id),
            title: title.map(String::from),
            view: view.map(String::from),
            active_pane: None,
            root,
            zoomed: None,
            created_at: Utc::now(),
        }
    }

    fn session(sid: u128, label: &str, tabs: Vec<Tab>, active_tab: u128) -> Session {
        let mut s = Session::new(label, None, tabs[0].clone(), Default::default());
        s.id = id(sid);
        s.label = label.into();
        s.kind = SessionKind::User;
        s.tabs = tabs;
        s.active_tab = Some(id(active_tab));
        s
    }

    /// Duas sessões: "api" (aba com split + aba de diff) e "web" (ativa, a
    /// segunda aba ativa), com ids que terminam igual nos 6 últimos hex.
    fn fixture() -> (Layout, Vec<PtyInfo>) {
        let split = PaneNode::Split {
            id: id(0x50),
            split: SplitKind::V,
            ratio: 0.5,
            first: Box::new(leaf(0x51, 0xa1)),
            second: Box::new(leaf(0x52, 0xa2)),
        };
        let api = session(
            0x1_00abcdef,
            "api",
            vec![
                tab(0x10, Some("build"), None, Some(split)),
                tab(0x11, None, Some("diff:xyz"), None),
            ],
            0x10,
        );
        let web = session(
            0x2_00abcdef,
            "web",
            vec![
                tab(0x20, None, None, Some(leaf(0x53, 0xb1))),
                tab(0x21, Some("logs"), None, Some(leaf(0x54, 0xb2))),
            ],
            0x21,
        );
        let layout = Layout {
            sessions: vec![api, web],
            active_session: Some(id(0x2_00abcdef)),
        };
        let ptys = vec![
            pty(id(0xa1), None),
            pty(id(0xa2), Some(Some(0))),
            pty(id(0xb1), None),
            pty(id(0xb2), None),
        ];
        (layout, ptys)
    }

    #[test]
    fn order_positions_and_short_ids_follow_the_registry() {
        let (layout, ptys) = fixture();
        let l = listing_from_registry(&layout, &ptys);
        let ws: Vec<_> = l.workspaces.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(ws[0], "api");
        // Os dois ids terminam em `00abcdef`: o curto cresce até diferir.
        assert_eq!(l.workspaces[0].short_id, "100abcdef");
        assert_eq!(l.workspaces[1].short_id, "200abcdef");
        let panes: Vec<_> = l
            .workspaces
            .iter()
            .flat_map(|w| w.panes.iter().map(|p| (p.id.clone(), p.position)))
            .collect();
        assert_eq!(
            panes,
            vec![
                (id(0xa1).to_string(), 1),
                (id(0xa2).to_string(), 2),
                (id(0xb1).to_string(), 3),
                (id(0xb2).to_string(), 4),
            ]
        );
        let api = &l.workspaces[0];
        assert_eq!(
            api.tabs.iter().map(|t| t.position).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(api.tabs[0].short_id, "000010");
        assert_eq!(
            api.tabs[0].panes,
            [id(0xa1).to_string(), id(0xa2).to_string()]
        );
        assert!(api.tabs[1].panes.is_empty());
    }

    #[test]
    fn active_session_and_active_tab_of_each_session() {
        let (layout, ptys) = fixture();
        let l = listing_from_registry(&layout, &ptys);
        assert!(!l.workspaces[0].active);
        assert!(l.workspaces[1].active);
        assert!(l.workspaces[0].tabs[0].active && !l.workspaces[0].tabs[1].active);
        assert!(!l.workspaces[1].tabs[0].active && l.workspaces[1].tabs[1].active);
    }

    #[test]
    fn panes_are_unknown_without_label_or_agent() {
        let (layout, ptys) = fixture();
        let l = listing_from_registry(&layout, &ptys);
        for p in l.workspaces.iter().flat_map(|w| &w.panes) {
            assert_eq!(p.kind, "unknown");
            assert_eq!(p.label, "");
            assert!(p.agent.is_none());
        }
        // Tab: título, tipo da tela, ou nada (o do pane só o app tem).
        let labels: Vec<_> = l
            .workspaces
            .iter()
            .flat_map(|w| w.tabs.iter().map(|t| t.label.as_str()))
            .collect();
        assert_eq!(labels, ["build", "diff", "", "logs"]);
    }

    #[test]
    fn a_pane_without_its_pty_in_the_daemon_is_left_out() {
        let (layout, mut ptys) = fixture();
        ptys.retain(|p| p.id != id(0xa1));
        let l = listing_from_registry(&layout, &ptys);
        let api = &l.workspaces[0];
        assert_eq!(api.panes.len(), 1);
        assert_eq!(api.panes[0].id, id(0xa2).to_string());
        assert_eq!(api.panes[0].position, 1);
        assert_eq!(l.workspaces[1].panes[0].position, 2);
    }

    /// Gate da S4: a aba que fica sem pane sai, e a aba ativa que saiu cai
    /// na que ficou — a mesma lista que o app mostraria ao abrir.
    #[test]
    fn a_tab_left_without_panes_is_left_out_like_the_app() {
        let (mut layout, ptys) = fixture();
        let gone = Uuid::from_u128(0xdead);
        let mut lone = tyba_registry::Tab::from_pty(gone);
        lone.title = Some("gone".into());
        let lone_id = lone.id;
        layout.sessions[0].tabs.insert(0, lone);
        layout.sessions[0].active_tab = Some(lone_id);
        let l = listing_from_registry(&layout, &ptys);
        let api = &l.workspaces[0];
        assert!(api.tabs.iter().all(|t| t.label != "gone"), "{:?}", api.tabs);
        assert_eq!(api.tabs[0].position, 1);
        assert!(api.tabs.iter().any(|t| t.active));
        assert_eq!(
            l,
            listing_from_registry(&fixture().0, &fixture().1),
            "a aba que some não muda posições nem ids curtos"
        );
    }

    #[test]
    fn labels_are_redacted_again() {
        let (mut layout, ptys) = fixture();
        layout.sessions[1].label = format!("web {FAKE_KEY}");
        layout.sessions[0].tabs[0].title = Some(format!("key {FAKE_KEY}"));
        let l = listing_from_registry(&layout, &ptys);
        let json = serde_json::to_string(&l).unwrap();
        assert!(!json.contains(FAKE_KEY), "{json}");
        assert!(l.workspaces[1].label.starts_with("web "));
        assert!(l.workspaces[0].tabs[0].label.starts_with("key "));
    }

    #[test]
    fn the_pane_token_and_pid_never_leave() {
        let (layout, ptys) = fixture();
        let l = listing_from_registry(&layout, &ptys);
        let all = serde_json::json!({
            "listing": l,
            "panes": pane_rows(&l, Default::default()),
            "tabs": tab_rows(&l, Default::default()),
        })
        .to_string();
        assert!(!all.contains(META), "{all}");
        assert!(!all.contains("4242"), "{all}");
        assert!(!all.contains("synthetic label"), "{all}");
    }

    #[test]
    fn session_and_tab_scopes_work_on_the_daemon_listing() {
        let (layout, ptys) = fixture();
        let l = listing_from_registry(&layout, &ptys);
        let request = ControlRequest {
            session: Some("web".into()),
            ..Default::default()
        };
        let scope = resolve_scope(&l, &request).unwrap();
        let panes = pane_rows(&l, scope);
        assert_eq!(
            panes
                .iter()
                .map(|p| (p.position, p.tab_position))
                .collect::<Vec<_>>(),
            [(1, 1), (2, 2)]
        );
        assert!(tab_rows(&l, scope).iter().all(|t| t.session_label != "api"));
        let request = ControlRequest {
            session: Some("api".into()),
            tab: Some("1".into()),
            ..Default::default()
        };
        let scope = resolve_scope(&l, &request).unwrap();
        let panes = pane_rows(&l, scope);
        assert_eq!(
            panes.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
            [id(0xa1).to_string(), id(0xa2).to_string()]
        );
    }
}

/// De ponta: um daemon de verdade (no processo, num socket num tempdir) e o
/// cliente inteiro, com o socket do app que não existe.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod daemon_tests {
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use portable_pty::{CommandBuilder, PtySize};
    use tyba_ptyd::host::Host;
    use tyba_ptyd::protocol::Sweep;
    use tyba_ptyd::registry_host::RegistrySetup;
    use tyba_ptyd::server::Server;
    use tyba_registry::{Layout, Session, Tab};
    use uuid::Uuid;

    use crate::cli::{run_styled, EXIT_NOT_RUNNING, EXIT_OK};
    use crate::daemon::client::{DaemonClient, RegistryBase};

    struct Daemon {
        server: Arc<Server>,
        socket: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Daemon {
        fn start(with_registry: bool) -> Self {
            // Pasta curta: o caminho do socket tem teto de ~104 bytes.
            let dir = tempfile::Builder::new()
                .prefix("ts4c")
                .tempdir_in("/tmp")
                .unwrap();
            let socket = dir.path().join("d.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let setup = with_registry.then(|| RegistrySetup {
                dir: dir.path().join("registry"),
                redact: Arc::new(|s: &str| s.to_string()),
            });
            let server = Server::with_registry(Arc::new(Host::new()), setup);
            let serving = Arc::clone(&server);
            std::thread::spawn(move || serving.serve(&listener));
            Daemon {
                server,
                socket,
                _dir: dir,
            }
        }

        fn client(&self) -> Arc<DaemonClient> {
            DaemonClient::connect(&self.socket).unwrap()
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            self.server.stop(&self.socket);
        }
    }

    fn cli(args: &[&str], daemon: &Path, app_dir: &Path) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let app = app_dir.join("ctl").join("control.sock");
        let code = run_styled(&args, &app, Some(daemon), &mut out, &mut err, false);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn sleeper() -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("sleep 30");
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        cmd
    }

    #[test]
    fn with_the_app_closed_ls_reads_the_daemon_registry() {
        let daemon = Daemon::start(true);
        let client = daemon.client();
        let alive = Uuid::new_v4();
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        client
            .spawn(alive, &sleeper(), size, Sweep::Never, None)
            .unwrap();
        // Uma sessão com o PTY vivo e um pane cujo PTY o daemon não tem.
        let mut tab = Tab::from_pty(alive);
        tab.title = Some("build".into());
        let mut session = Session::new("api", None, tab, Default::default());
        session.tabs.push(Tab::from_pty(Uuid::new_v4()));
        let layout = Layout {
            active_session: Some(session.id),
            sessions: vec![session],
        };
        client
            .registry_replace(&layout, RegistryBase::Migrate)
            .unwrap();

        let app_dir = tempfile::tempdir().unwrap();
        let (code, out, err) = cli(&["pane", "ls"], &daemon.socket, app_dir.path());
        assert_eq!(code, EXIT_OK, "{err}");
        let short: String = alive.simple().to_string()[24..].to_string();
        assert!(out.contains(&short), "{out}");
        assert!(out.contains("unknown"), "{out}");
        assert_eq!(out.lines().count(), 2, "{out}");
        assert!(err.contains("listing from the session daemon"), "{err}");

        let (code, out, err) = cli(&["session", "ls", "--json"], &daemon.socket, app_dir.path());
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(err.is_empty(), "{err}");
        let json: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["source"], "daemon");
        assert_eq!(json["sessions"][0]["label"], "api");
        assert_eq!(json["sessions"][0]["active"], true);
        // A aba cujo único PTY o daemon não tem some, como no app.
        assert_eq!(json["sessions"][0]["tabs"], 1);
        assert_eq!(json["sessions"][0]["panes"], 1);

        let (code, out, _) = cli(&["tab", "ls", "-s", "api"], &daemon.socket, app_dir.path());
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("build"), "{out}");

        // Nenhum outro comando cai no daemon.
        let (code, _, err) = cli(&["ls"], &daemon.socket, app_dir.path());
        assert_eq!(code, EXIT_NOT_RUNNING, "{err}");
        // Nem o `-S` (S6): o aparelho pareado só se alcança pelo app; a
        // lista deste daemon nunca sai no lugar da dele.
        let (code, out, err) = cli(
            &["session", "ls", "-S", "tyba-a1b2c3"],
            &daemon.socket,
            app_dir.path(),
        );
        assert_eq!(code, EXIT_NOT_RUNNING, "{err}");
        assert!(out.is_empty(), "{out}");
        // Nem os de pane com `-S` (S6b): sem app, sai 4 e nada daqui.
        for args in [
            &["capture", "1", "-S", "tyba-a1b2c3"][..],
            &["wait", "1", "-S", "tyba-a1b2c3"],
            &["events", "-S", "tyba-a1b2c3"],
        ] {
            let (code, out, err) = cli(args, &daemon.socket, app_dir.path());
            assert_eq!(code, EXIT_NOT_RUNNING, "{args:?}: {err}");
            assert!(out.is_empty(), "{args:?}: {out}");
        }
        let _ = client.kill(alive);
    }

    #[test]
    fn no_daemon_or_no_registry_is_still_not_running() {
        let app_dir = tempfile::tempdir().unwrap();
        let not_running = |daemon: &Path| {
            let (code, out, err) = cli(&["session", "ls"], daemon, app_dir.path());
            assert_eq!(code, EXIT_NOT_RUNNING, "{out}");
            assert!(err.contains("not running"), "{err}");
            assert!(out.is_empty(), "{out}");
        };
        // Sem daemon.
        not_running(&app_dir.path().join("nada.sock"));
        // Daemon sem registro (flag desligada no app que o subiu, ou remoto).
        let bare = Daemon::start(false);
        not_running(&bare.socket);
        // Registro nunca gravado (geração 0).
        let empty = Daemon::start(true);
        not_running(&empty.socket);
        // Gravado, mas vazio.
        empty
            .client()
            .registry_replace(&Layout::default(), RegistryBase::Migrate)
            .unwrap();
        not_running(&empty.socket);
    }
}
