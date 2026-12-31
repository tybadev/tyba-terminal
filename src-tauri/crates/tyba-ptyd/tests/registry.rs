//! S2: o registro de sessões no daemon (protocolo v9), contra o servidor
//! real num socket temporário e com a pasta do registro num diretório
//! temporário próprio — nunca o socket nem a pasta de dados do dono.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tyba_ptyd::host::Host;
use tyba_ptyd::protocol::{
    read_frame, write_frame, Frame, RegistryVersion, Reply, Request, Sweep, MAX_BODY_BYTES,
    PROTOCOL_VERSION,
};
use tyba_ptyd::registry_host::{RegistrySetup, SharedRedact, MAX_REGISTRY_BYTES};
use tyba_ptyd::server::Server;
use tyba_registry::{Change, Layout, Outcome, SplitKind};
use uuid::Uuid;

/// Redator sintético: a palavra que começa com `sk-` vira marca, e a senha
/// de URL `:x@` também (a marca é mais longa: a redação alonga o texto, como
/// a do app em `a://:x@`).
fn fake_redact() -> SharedRedact {
    Arc::new(|s: &str| {
        s.replace(":x@", ":[REDACTED]@")
            .split(' ')
            .map(|w| {
                if w.starts_with("sk-") {
                    "[REDACTED]"
                } else {
                    w
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

struct Daemon {
    server: Arc<Server>,
    socket: PathBuf,
    registry: PathBuf,
    _dir: tempfile::TempDir,
}

impl Daemon {
    /// `registry`: a pasta do registro (dentro do temporário), ou nenhuma.
    fn start(with_registry: bool) -> Self {
        // Pasta curta: o caminho do socket tem teto de ~104 bytes.
        let dir = tempfile::Builder::new()
            .prefix("treg")
            .tempdir_in("/tmp")
            .unwrap();
        let registry = dir.path().join("data").join("registry");
        Self::start_in(dir, registry, with_registry)
    }

    fn start_in(dir: tempfile::TempDir, registry: PathBuf, with_registry: bool) -> Self {
        let socket = dir
            .path()
            .join(format!("d{}.sock", Uuid::new_v4().simple()));
        let listener = UnixListener::bind(&socket).unwrap();
        let setup = with_registry.then(|| RegistrySetup {
            dir: registry.clone(),
            redact: fake_redact(),
        });
        let server = Server::with_registry(Arc::new(Host::new()), setup);
        let serving = Arc::clone(&server);
        std::thread::spawn(move || serving.serve(&listener));
        Daemon {
            server,
            socket,
            registry,
            _dir: dir,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.stop(&self.socket);
    }
}

struct Conn {
    out: UnixStream,
    input: BufReader<UnixStream>,
    seq: u64,
}

impl Conn {
    fn open(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let input = BufReader::new(stream.try_clone().unwrap());
        let mut conn = Conn {
            out: stream,
            input,
            seq: 0,
        };
        conn.send(
            Request::Hello {
                v: PROTOCOL_VERSION,
            },
            Vec::new(),
        );
        assert!(matches!(conn.next().header, Reply::HelloOk { .. }));
        conn
    }

    fn send(&mut self, request: Request, body: Vec<u8>) {
        write_frame(&mut self.out, &Frame::with_body(request, body)).unwrap();
    }

    fn next(&mut self) -> Frame<Reply> {
        read_frame::<Reply>(&mut self.input)
            .unwrap()
            .expect("quadro do daemon")
    }

    fn seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn get(&mut self) -> Result<(RegistryVersion, Layout), String> {
        let seq = self.seq();
        self.send(Request::RegistryGet { seq }, Vec::new());
        let frame = self.next();
        match frame.header {
            Reply::Registry { seq: got, version } => {
                assert_eq!(got, seq);
                Ok((version, serde_json::from_slice(&frame.body).unwrap()))
            }
            Reply::Error { seq: got, message } => {
                assert_eq!(got, seq);
                Err(message)
            }
            other => panic!("{other:?}"),
        }
    }

    fn change(&mut self, change: Change) -> Result<(RegistryVersion, Outcome), String> {
        self.change_at(change, None)
    }

    fn change_at(
        &mut self,
        change: Change,
        expect: Option<RegistryVersion>,
    ) -> Result<(RegistryVersion, Outcome), String> {
        let seq = self.seq();
        self.send(
            Request::RegistryChange {
                seq,
                change,
                expect,
            },
            Vec::new(),
        );
        match self.next().header {
            Reply::RegistryChanged {
                seq: got,
                version,
                outcome,
            } => {
                assert_eq!(got, seq);
                Ok((version, outcome))
            }
            Reply::Error { seq: got, message } => {
                assert_eq!(got, seq);
                Err(message)
            }
            other => panic!("{other:?}"),
        }
    }

    fn replace(
        &mut self,
        body: Vec<u8>,
        expect: Option<RegistryVersion>,
    ) -> Result<RegistryVersion, String> {
        self.replace_with(body, expect, false)
    }

    fn replace_with(
        &mut self,
        body: Vec<u8>,
        expect: Option<RegistryVersion>,
        migrate: bool,
    ) -> Result<RegistryVersion, String> {
        let seq = self.seq();
        self.send(
            Request::RegistryReplace {
                seq,
                expect,
                migrate,
            },
            body,
        );
        match self.next().header {
            Reply::RegistryChanged {
                version, outcome, ..
            } => {
                assert_eq!(outcome, Outcome::Done);
                Ok(version)
            }
            Reply::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }
}

fn create_session(label: &str, pty: Uuid) -> Change {
    Change::CreateSession {
        label: label.into(),
        repo_root: Some("/tmp/tyba-service".into()),
        pty,
        lock_label: true,
        color: None,
        group: None,
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

/// O caminho inteiro: criar, dividir, ler; o arquivo é 0600 numa pasta 0700
/// e só tem metadado; a geração sobe a cada mudança.
#[test]
fn the_daemon_keeps_the_registry_in_a_private_file() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    // Abre tarde: nada no disco antes do primeiro pedido de registro.
    assert!(!daemon.registry.exists());

    let (v0, empty) = app.get().unwrap();
    assert_eq!(v0.generation, 0);
    assert!(empty.sessions.is_empty());

    let p0 = Uuid::new_v4();
    let (v1, outcome) = app.change(create_session("dev", p0)).unwrap();
    assert_eq!(v1.instance, v0.instance);
    assert_eq!(v1.generation, 1);
    let Outcome::Session { id: session } = outcome else {
        panic!("{outcome:?}");
    };
    let (_, layout) = app.get().unwrap();
    let pane = layout.locate_pty(p0).unwrap().2;
    let p1 = Uuid::new_v4();
    let (v2, outcome) = app
        .change(Change::SplitPane {
            pane,
            split: SplitKind::V,
            pty: p1,
        })
        .unwrap();
    assert_eq!(v2.generation, 2);
    assert!(matches!(outcome, Outcome::Pane { .. }));

    let (v, layout) = app.get().unwrap();
    assert_eq!(v, v2);
    assert_eq!(layout.sessions.len(), 1);
    assert_eq!(layout.sessions[0].id, session);
    assert_eq!(layout.sessions[0].tabs[0].ptys(), vec![p0, p1]);

    assert_eq!(mode(&daemon.registry), 0o700);
    let file = daemon.registry.join("registry.json");
    assert_eq!(mode(&file), 0o600);
    let on_disk = std::fs::read_to_string(&file).unwrap();
    assert!(on_disk.contains(&session.to_string()));

    // Erro do registro volta como erro, com o `seq` certo, e nada muda.
    let err = app
        .change(Change::CloseTab {
            tab: Uuid::new_v4(),
        })
        .unwrap_err();
    assert!(err.starts_with("aba não encontrada"), "{err}");
    assert_eq!(app.get().unwrap().0, v2);
}

/// S2b-2b: a mutação com `expect` só entra em cima daquela versão — a de
/// um snapshot que outro cliente já mudou volta `Stale` e nada muda; sem
/// `expect`, entra em cima da atual (como antes).
#[test]
fn a_change_with_an_old_expect_is_stale_and_changes_nothing() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    let (v1, outcome) = app.change(create_session("dev", Uuid::new_v4())).unwrap();
    let Outcome::Session { id: session } = outcome else {
        panic!("{outcome:?}");
    };
    let rename = |label: &str| Change::RenameSession {
        session,
        label: label.into(),
    };
    let (v2, _) = app.change_at(rename("api"), Some(v1)).unwrap();
    assert_eq!(v2.generation, v1.generation + 1);
    let err = app.change_at(rename("velho"), Some(v1)).unwrap_err();
    assert!(tyba_registry::RegistryError::is_conflict(&err), "{err}");
    let (v, layout) = app.get().unwrap();
    assert_eq!(v, v2);
    assert_eq!(layout.sessions[0].label, "api");
    let (v3, _) = app.change(rename("web")).unwrap();
    assert_eq!(v3.generation, v2.generation + 1);
}

/// O registro sobrevive à troca de daemon (atualização com PTYs vivos): o
/// daemon antigo segue de pé com um PTY e o registro já aberto; o novo, de
/// outra versão (outro socket), no mesmo perfil, lê e muda o registro; o
/// antigo, atendido depois, vê o estado do novo, e a troca dele em cima do
/// snapshot velho é recusada.
#[test]
fn a_new_daemon_serves_the_registry_while_the_old_one_lives() {
    // A pasta de dados fora dos temporários dos daemons: sobrevive a eles.
    let data = tempfile::Builder::new()
        .prefix("treg")
        .tempdir_in("/tmp")
        .unwrap();
    let registry = data.path().join("registry");
    let socket_dir = || {
        tempfile::Builder::new()
            .prefix("treg")
            .tempdir_in("/tmp")
            .unwrap()
    };
    let old = Daemon::start_in(socket_dir(), registry.clone(), true);
    let mut old_app = Conn::open(&old.socket);
    let pty = Uuid::new_v4();
    let seq = old_app.seq();
    old_app.send(
        Request::Spawn {
            seq,
            id: pty,
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay: false,
        },
        Vec::new(),
    );
    assert!(matches!(old_app.next().header, Reply::Spawned { .. }));
    old_app.change(create_session("dev", pty)).unwrap();
    let (before, _) = old_app.get().unwrap();

    let new = Daemon::start_in(socket_dir(), registry, true);
    let mut new_app = Conn::open(&new.socket);
    let (seen, layout) = new_app.get().unwrap();
    assert_eq!(seen, before);
    assert!(layout.locate_pty(pty).is_some());
    let other = Uuid::new_v4();
    let (after, _) = new_app.change(create_session("novo", other)).unwrap();
    assert_eq!(after.instance, before.instance);
    assert_eq!(after.generation, before.generation + 1);

    // O antigo, atendido depois, vê o que o novo gravou...
    let (seen, layout) = old_app.get().unwrap();
    assert_eq!(seen, after);
    assert!(layout.locate_pty(other).is_some());
    // ...e a troca em cima do snapshot de antes não entra.
    let err = old_app
        .replace(
            serde_json::to_vec(&Layout::default()).unwrap(),
            Some(before),
        )
        .unwrap_err();
    assert!(err.starts_with("o registro mudou"), "{err}");
    assert_eq!(new_app.get().unwrap().0, after);

    let seq = old_app.seq();
    old_app.send(Request::Kill { seq, id: pty }, Vec::new());
}

/// Reabrir de fato: o arquivo escrito por um daemon que já saiu volta igual.
#[test]
fn a_saved_registry_comes_back_after_the_daemon_is_gone() {
    let dir = tempfile::Builder::new()
        .prefix("treg")
        .tempdir_in("/tmp")
        .unwrap();
    let registry = dir.path().join("data").join("registry");
    let p0 = Uuid::new_v4();
    {
        let storage = tyba_registry::FileStorage::open({
            std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
            &registry
        })
        .unwrap();
        let reg =
            tyba_registry::Registry::open(Box::new(storage), Box::new(|s| s.to_string())).unwrap();
        reg.change(create_session("dev", p0)).unwrap();
    }
    let daemon = Daemon::start_in(dir, registry, true);
    let mut app = Conn::open(&daemon.socket);
    let (v, layout) = app.get().unwrap();
    assert_eq!(v.generation, 1);
    assert!(layout.locate_pty(p0).is_some());
}

/// Redação na saída: o snapshot que sai do daemon tem rótulo e título
/// redigidos (como no disco); o resultado das mutações só tem ids.
#[test]
fn the_snapshot_that_leaves_the_daemon_is_redacted() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    app.change(create_session("key sk-FAKE0000", Uuid::new_v4()))
        .unwrap();
    let (version, mut layout) = app.get().unwrap();
    assert_eq!(layout.sessions[0].label, "key [REDACTED]");
    // Título com segredo entra pela troca do layout inteiro...
    layout.sessions[0].tabs[0].title = Some("export sk-FAKE1111".into());
    app.replace(serde_json::to_vec(&layout).unwrap(), Some(version))
        .unwrap();
    // ...e não sai, nem no fio nem no disco.
    let (_, layout) = app.get().unwrap();
    assert_eq!(
        layout.sessions[0].tabs[0].title.as_deref(),
        Some("export [REDACTED]")
    );
    let on_disk = std::fs::read_to_string(daemon.registry.join("registry.json")).unwrap();
    assert!(!on_disk.contains("sk-FAKE"), "{on_disk}");
}

/// A troca inteira só entra a partir do estado atual: snapshot velho ou de
/// outra abertura do registro é recusado e nada muda. Árvore funda demais e
/// layout ilegível também; o erro não traz o trecho recebido.
#[test]
fn replace_refuses_stale_deep_and_garbage_layouts() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    let (v0, _) = app.get().unwrap();
    app.change(create_session("dev", Uuid::new_v4())).unwrap();
    let (v1, current) = app.get().unwrap();

    let mut next = Layout::default();
    next.create_session("novo", None, Uuid::new_v4(), Default::default())
        .unwrap();
    let body = serde_json::to_vec(&next).unwrap();
    let stale = app.replace(body.clone(), Some(v0)).unwrap_err();
    assert!(stale.starts_with("o registro mudou"), "{stale}");
    let other = RegistryVersion {
        instance: Uuid::new_v4(),
        ..v1
    };
    assert!(app.replace(body.clone(), Some(other)).is_err());
    assert_eq!(app.get().unwrap(), (v1, current));

    // Árvore com um nível acima do teto.
    let mut deep = Layout::default();
    let p0 = Uuid::new_v4();
    deep.create_session("fundo", None, p0, Default::default())
        .unwrap();
    let mut pane = deep.locate_pty(p0).unwrap().2;
    for _ in 1..tyba_registry::tree::MAX_PANE_DEPTH {
        pane = deep.split_pane(pane, SplitKind::V, Uuid::new_v4()).unwrap();
    }
    deep.sessions[0].tabs[0]
        .root
        .as_mut()
        .unwrap()
        .split_leaf(pane, SplitKind::H, Uuid::new_v4())
        .unwrap();
    let err = app
        .replace(serde_json::to_vec(&deep).unwrap(), Some(v1))
        .unwrap_err();
    assert!(err.contains("níveis"), "{err}");

    let err = app
        .replace(br#"{"sessions":"sk-FAKE-segredo"}"#.to_vec(), Some(v1))
        .unwrap_err();
    assert!(err.starts_with("layout ilegível"), "{err}");
    assert!(!err.contains("sk-FAKE"), "{err}");
    assert_eq!(app.get().unwrap().0, v1);

    // Sem `expect` não entra (nem como migração: o registro já foi
    // gravado); com o snapshot atual, entra.
    let err = app.replace(body.clone(), None).unwrap_err();
    assert!(err.starts_with("troca sem `expect`"), "{err}");
    let err = app.replace_with(body.clone(), None, true).unwrap_err();
    assert!(err.starts_with("a migração só vale"), "{err}");
    assert!(app.replace_with(body.clone(), Some(v1), true).is_err());
    assert_eq!(app.get().unwrap().0, v1);
    let v2 = app.replace(body, Some(v1)).unwrap();
    assert_eq!(v2.generation, 2);
    assert_eq!(app.get().unwrap().1.sessions[0].label, "novo");
}

/// A migração (troca sem `expect`) só vale no registro nunca gravado.
#[test]
fn migration_only_fills_an_empty_registry() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    let mut old = Layout::default();
    old.create_session("do sqlite", None, Uuid::new_v4(), Default::default())
        .unwrap();
    let body = serde_json::to_vec(&old).unwrap();
    let v = app.replace_with(body.clone(), None, true).unwrap();
    assert_eq!(v.generation, 1);
    assert_eq!(app.get().unwrap().1.sessions[0].label, "do sqlite");
    let err = app.replace_with(body, None, true).unwrap_err();
    assert!(err.starts_with("a migração só vale"), "{err}");
}

/// Troca com id repetido (sessão, aba, pane, PTY) é recusada.
#[test]
fn replace_refuses_duplicate_ids() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    let p0 = Uuid::new_v4();
    app.change(create_session("dev", p0)).unwrap();
    let (v, layout) = app.get().unwrap();
    let pane = layout.locate_pty(p0).unwrap().2;

    let mut two_sessions = layout.clone();
    let mut copy = two_sessions.sessions[0].clone();
    copy.tabs.clear();
    two_sessions.sessions.push(copy);
    let mut two_tabs = layout.clone();
    let mut tab = two_tabs.sessions[0].tabs[0].clone();
    tab.root = None;
    two_tabs.sessions[0].tabs.push(tab);
    let mut two_ptys = layout.clone();
    two_ptys.split_pane(pane, SplitKind::V, p0).unwrap_err();
    two_ptys.sessions[0].tabs[0]
        .root
        .as_mut()
        .unwrap()
        .split_leaf(pane, SplitKind::V, p0)
        .unwrap();
    let mut two_panes = layout.clone();
    let mut tab = two_panes.sessions[0].tabs[0].clone();
    tab.id = Uuid::new_v4();
    if let Some(tyba_registry::PaneNode::Leaf { pty, .. }) = tab.root.as_mut() {
        *pty = Uuid::new_v4();
    }
    two_panes.sessions[0].tabs.push(tab);
    for bad in [two_sessions, two_tabs, two_ptys, two_panes] {
        let err = app
            .replace(serde_json::to_vec(&bad).unwrap(), Some(v))
            .unwrap_err();
        assert!(err.starts_with("id repetido"), "{err}");
    }
    assert_eq!(app.get().unwrap().0, v);
}

/// Ataque 1: rótulos que a redação alonga (`a://:x@` → `a://:[REDACTED]@`,
/// 2,3x) até passar do teto. O rótulo longo demais nem entra; os que cabem
/// entram até o snapshot redigido chegar ao teto, e depois disso cada
/// mudança é recusada — o `Get` continua cabendo no quadro. (O registro é
/// enchido antes por uma troca sem texto que a redação mexa, para o teste
/// não regravar megabytes mil vezes.)
#[test]
fn labels_that_redaction_grows_cannot_push_the_registry_past_the_frame() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    let err = app
        .change(create_session(&"a://:x@".repeat(74), Uuid::new_v4()))
        .unwrap_err();
    assert!(err.starts_with("o campo label passa de 512 bytes"), "{err}");

    let (v, _) = app.get().unwrap();
    let mut filled = Layout::default();
    let one = |l: &mut Layout| {
        let p = Uuid::new_v4();
        l.create_session("dev", Some("/".repeat(4000)), p, Default::default())
            .unwrap();
    };
    one(&mut filled);
    let each = serde_json::to_vec(&filled).unwrap().len();
    while (filled.sessions.len() + 1) * each < MAX_REGISTRY_BYTES - 32 * 1024 {
        one(&mut filled);
    }
    app.replace(serde_json::to_vec(&filled).unwrap(), Some(v))
        .unwrap();

    let label = "a://:x@".repeat(73);
    let mut accepted = 0;
    let err = loop {
        match app.change(create_session(&label, Uuid::new_v4())) {
            Ok(_) => accepted += 1,
            Err(e) => break e,
        }
        assert!(accepted < 1000, "o teto nunca chegou");
    };
    assert!(accepted > 0);
    assert!(err.starts_with("o registro passaria de"), "{err}");
    let seq = app.seq();
    app.send(Request::RegistryGet { seq }, Vec::new());
    let frame = app.next();
    assert!(matches!(frame.header, Reply::Registry { .. }));
    assert!(
        frame.body.len() <= MAX_REGISTRY_BYTES,
        "{}",
        frame.body.len()
    );
    assert!(frame.body.len() > MAX_REGISTRY_BYTES - 4096);
    let layout: Layout = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(layout.sessions.len(), filled.sessions.len() + accepted);
    assert!(layout.sessions.last().unwrap().label.contains("[REDACTED]"));
}

/// Ataque 2: uma troca compacta cujo snapshot redigido é ~1,95x o corpo. O
/// corpo cabe no teto, o snapshot não: recusada antes de entrar, e o `Get`
/// segue respondendo o estado de antes.
#[test]
fn a_compact_replace_that_redaction_doubles_is_refused() {
    let daemon = Daemon::start(true);
    let mut app = Conn::open(&daemon.socket);
    app.change(create_session("dev", Uuid::new_v4())).unwrap();
    let (v, mut layout) = app.get().unwrap();
    let title = "a://:x@".repeat(73);
    let mut template = layout.sessions[0].tabs[0].clone();
    template.root = None;
    template.active_pane = None;
    template.title = Some(title);
    let each = serde_json::to_vec(&template).unwrap().len() + 1;
    let base = serde_json::to_vec(&layout).unwrap().len();
    let count = (MAX_REGISTRY_BYTES - 4096 - base) / each;
    for _ in 0..count {
        let mut tab = template.clone();
        tab.id = Uuid::new_v4();
        layout.sessions[0].tabs.push(tab);
    }
    let body = serde_json::to_vec(&layout).unwrap();
    assert!(body.len() <= MAX_REGISTRY_BYTES);
    let mut redacted = layout.clone();
    for tab in redacted.sessions[0].tabs.iter_mut() {
        if let Some(t) = tab.title.as_mut() {
            *t = t.replace(":x@", ":[REDACTED]@");
        }
    }
    let grown = serde_json::to_vec(&redacted).unwrap().len();
    let ratio = grown as f64 / body.len() as f64;
    assert!(ratio > 1.9, "{ratio}");
    assert!(grown > MAX_BODY_BYTES as usize / 2);
    let err = app.replace(body, Some(v)).unwrap_err();
    assert!(err.starts_with("o registro passaria de"), "{err}");
    let (now, layout) = app.get().unwrap();
    assert_eq!(now, v);
    assert_eq!(layout.sessions[0].tabs.len(), 1);
}

/// Arquivo ilegível no disco: erro a cada pedido, sem caminho da home nem
/// trecho do arquivo, e o arquivo fica intacto (nada é regravado por cima).
#[test]
fn an_unreadable_registry_is_an_error_and_is_left_alone() {
    let dir = tempfile::Builder::new()
        .prefix("treg")
        .tempdir_in("/tmp")
        .unwrap();
    let registry = dir.path().join("data").join("registry");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o700)).unwrap();
    let garbage = br#"{"version":1,"sessions":"sk-FAKE-no-arquivo"}"#;
    let file = registry.join("registry.json");
    std::fs::write(&file, garbage).unwrap();
    let daemon = Daemon::start_in(dir, registry.clone(), true);
    let mut app = Conn::open(&daemon.socket);
    for _ in 0..2 {
        let err = app.get().unwrap_err();
        assert!(err.starts_with("registro ilegível"), "{err}");
        assert!(!err.contains("sk-FAKE"), "{err}");
        assert!(!err.contains(registry.to_str().unwrap()), "{err}");
        let err = app
            .change(create_session("dev", Uuid::new_v4()))
            .unwrap_err();
        assert!(err.starts_with("registro ilegível"), "{err}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), garbage);
}

/// A pasta do registro tem de ser privada: symlink no lugar é recusado com
/// erro sem o caminho.
#[test]
fn a_symlinked_registry_dir_is_refused() {
    let dir = tempfile::Builder::new()
        .prefix("treg")
        .tempdir_in("/tmp")
        .unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let registry = dir.path().join("registry");
    std::os::unix::fs::symlink(&real, &registry).unwrap();
    let daemon = Daemon::start_in(dir, registry.clone(), true);
    let mut app = Conn::open(&daemon.socket);
    let err = app.get().unwrap_err();
    assert!(err.starts_with("registro inseguro"), "{err}");
    assert!(!err.contains(registry.to_str().unwrap()), "{err}");
    assert!(std::fs::read_dir(&real).unwrap().next().is_none());
}

/// Sem registro configurado (o `tyba-ptyd` remoto, por ora): recusa clara,
/// e a conexão segue servindo o resto.
#[test]
fn a_daemon_without_registry_refuses_registry_requests() {
    let daemon = Daemon::start(false);
    let mut app = Conn::open(&daemon.socket);
    let err = app.get().unwrap_err();
    assert_eq!(err, "este daemon não guarda o registro de sessões");
    let seq = app.seq();
    app.send(Request::List { seq }, Vec::new());
    assert!(matches!(app.next().header, Reply::Ptys { .. }));
}

/// Cliente v8 (o app 2.0) recebe o erro de versão e a conexão fecha.
#[test]
fn a_v8_client_gets_a_clear_version_error() {
    let daemon = Daemon::start(true);
    let stream = UnixStream::connect(&daemon.socket).unwrap();
    let mut out = stream.try_clone().unwrap();
    write_frame(&mut out, &Frame::new(Request::Hello { v: 8 })).unwrap();
    let mut input = BufReader::new(stream);
    match read_frame::<Reply>(&mut input).unwrap().unwrap().header {
        Reply::Error { message, .. } => {
            assert_eq!(
                message,
                format!("protocolo do daemon é a versão {PROTOCOL_VERSION}")
            )
        }
        other => panic!("{other:?}"),
    }
    assert!(read_frame::<Reply>(&mut input).unwrap().is_none());
}

impl Conn {
    fn watch(&mut self) -> Result<(), String> {
        let seq = self.seq();
        self.send(Request::RegistryWatch { seq }, Vec::new());
        match self.next().header {
            Reply::Ok { seq: got } => {
                assert_eq!(got, seq);
                Ok(())
            }
            Reply::Error { seq: got, message } => {
                assert_eq!(got, seq);
                Err(message)
            }
            other => panic!("{other:?}"),
        }
    }

    fn updated(&mut self) -> RegistryVersion {
        match self.next().header {
            Reply::RegistryUpdated { version } => version,
            other => panic!("{other:?}"),
        }
    }

    /// Nada chega em `wait`.
    fn quiet(&mut self, wait: std::time::Duration) -> bool {
        self.out.set_read_timeout(Some(wait)).unwrap();
        let quiet = matches!(
            read_frame::<Reply>(&mut self.input),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
        );
        self.out
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        quiet
    }
}

/// S2b-2: quem se inscreveu recebe a versão de cada mudança aceita — de
/// outra conexão (`Change` e `Replace`) — só com a versão, sem layout. Quem
/// não se inscreveu não recebe nada.
#[test]
fn a_watcher_is_told_the_version_of_every_accepted_change() {
    let daemon = Daemon::start(true);
    let mut watcher = Conn::open(&daemon.socket);
    let mut writer = Conn::open(&daemon.socket);
    let mut bystander = Conn::open(&daemon.socket);
    watcher.watch().unwrap();

    let (v1, _) = writer
        .change(create_session("dev", Uuid::new_v4()))
        .unwrap();
    let frame = watcher.next();
    assert!(frame.body.is_empty());
    assert_eq!(frame.header, Reply::RegistryUpdated { version: v1 });

    let (_, mut layout) = writer.get().unwrap();
    layout.sessions[0].label = "api".into();
    let v2 = writer
        .replace(serde_json::to_vec(&layout).unwrap(), Some(v1))
        .unwrap();
    assert_eq!(watcher.updated(), v2);

    // Recusada não avisa.
    assert!(writer
        .replace(serde_json::to_vec(&layout).unwrap(), Some(v1))
        .is_err());
    assert!(watcher.quiet(std::time::Duration::from_millis(200)));
    assert!(bystander.quiet(std::time::Duration::from_millis(200)));

    // A conexão do inscrito some: a próxima mudança segue sem ela.
    drop(watcher);
    writer
        .change(create_session("outra", Uuid::new_v4()))
        .unwrap();
    assert_eq!(writer.get().unwrap().1.sessions.len(), 2);
}

/// Sem registro (o `tyba-ptyd` remoto): a inscrição é recusada, e nada de
/// aviso.
#[test]
fn a_daemon_without_registry_refuses_the_watch() {
    let daemon = Daemon::start(false);
    let mut app = Conn::open(&daemon.socket);
    assert_eq!(
        app.watch().unwrap_err(),
        "este daemon não guarda o registro de sessões"
    );
    let seq = app.seq();
    app.send(Request::List { seq }, Vec::new());
    assert!(matches!(app.next().header, Reply::Ptys { .. }));
}
