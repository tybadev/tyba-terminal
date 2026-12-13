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
    read_frame, write_frame, Frame, RegistryVersion, Reply, Request, PROTOCOL_VERSION,
};
use tyba_ptyd::registry_host::{RegistrySetup, SharedRedact};
use tyba_ptyd::server::Server;
use tyba_registry::{Change, Layout, Outcome, SplitKind};
use uuid::Uuid;

/// Redator sintético: a palavra que começa com `sk-` vira marca.
fn fake_redact() -> SharedRedact {
    Arc::new(|s: &str| {
        s.split(' ')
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
        let seq = self.seq();
        self.send(Request::RegistryChange { seq, change }, Vec::new());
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
        let seq = self.seq();
        self.send(Request::RegistryReplace { seq, expect }, body);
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

/// O registro sobrevive à troca de daemon (atualização): enquanto o
/// primeiro vive, ele segura a trava e o segundo recebe erro claro em vez de
/// regravar por cima; quando o primeiro sai, o segundo reabre o mesmo
/// layout, com outra `instance`.
#[test]
fn another_daemon_reopens_the_same_registry_once_the_first_is_gone() {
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
    let first = Daemon::start_in(socket_dir(), registry.clone(), true);
    let p0 = Uuid::new_v4();
    let before = {
        let mut app = Conn::open(&first.socket);
        app.change(create_session("dev", p0)).unwrap();
        app.get().unwrap().0
    };
    let second = Daemon::start_in(socket_dir(), registry, true);
    let mut app = Conn::open(&second.socket);
    assert_eq!(app.get().unwrap_err(), "registro aberto por outro processo");

    // O registro (e a trava) do primeiro cai quando o servidor dele sai.
    drop(first);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (after, layout) = loop {
        match app.get() {
            Ok(got) => break got,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(e) => panic!("{e}"),
        }
    };
    assert_ne!(after.instance, before.instance);
    assert_eq!(after.generation, 0);
    assert!(layout.locate_pty(p0).is_some());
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
    assert_eq!(v.generation, 0);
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
        .replace(serde_json::to_vec(&deep).unwrap(), None)
        .unwrap_err();
    assert!(err.contains("níveis"), "{err}");

    let err = app
        .replace(br#"{"sessions":"sk-FAKE-segredo"}"#.to_vec(), None)
        .unwrap_err();
    assert!(err.starts_with("layout ilegível"), "{err}");
    assert!(!err.contains("sk-FAKE"), "{err}");
    assert_eq!(app.get().unwrap().0, v1);

    // Sem `expect`, a troca entra.
    let v2 = app.replace(body, None).unwrap();
    assert_eq!(v2.generation, 2);
    assert_eq!(app.get().unwrap().1.sessions[0].label, "novo");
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
