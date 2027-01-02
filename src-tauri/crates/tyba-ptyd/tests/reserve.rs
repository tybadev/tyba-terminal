//! O shell reserva do app visto pelo socket: outro processo do mesmo usuário
//! não o lista nem o toca antes da entrega, e ele morre com o app.
#![cfg(unix)]

use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tyba_ptyd::host::Host;
use tyba_ptyd::protocol::{
    read_frame, write_frame, Frame, Reply, Request, Sweep, PROTOCOL_VERSION, RESERVE_ENV,
};
use tyba_ptyd::server::Server;
use uuid::Uuid;

fn ask(conn: &mut UnixStream, request: Request) -> Reply {
    write_frame(conn, &Frame::new(request)).unwrap();
    read_frame::<Reply>(conn).unwrap().expect("resposta").header
}

fn open(socket: &Path) -> UnixStream {
    let mut conn = UnixStream::connect(socket).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let hello = Request::Hello {
        v: PROTOCOL_VERSION,
    };
    assert!(matches!(ask(&mut conn, hello), Reply::HelloOk { .. }));
    conn
}

/// Este binário, noutro processo, rodando só o teste `name`.
fn other_process(name: &str, socket: &Path, id: Uuid) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", name, "--ignored"])
        .env("FIXTURE_SOCKET", socket)
        .env("FIXTURE_ID", id.to_string())
        .stdout(Stdio::null());
    cmd
}

fn fixture() -> (std::path::PathBuf, Uuid) {
    let var = |name| std::env::var(name).expect("só pelo `other_process`");
    (
        var("FIXTURE_SOCKET").into(),
        Uuid::parse_str(&var("FIXTURE_ID")).unwrap(),
    )
}

#[test]
#[ignore = "roda só pelo `other_process`"]
fn child_stranger() {
    let (socket, id) = fixture();
    let mut conn = open(&socket);
    let Reply::Ptys { ptys, .. } = ask(&mut conn, Request::List { seq: 1 }) else {
        panic!("sem lista");
    };
    assert!(ptys.is_empty());
    let (seq, cols, rows) = (2, 80, 24);
    for request in [
        Request::Attach {
            seq,
            id,
            relay: false,
        },
        Request::Observe { seq, id },
        Request::Write { seq, id },
        Request::Resize {
            seq,
            id,
            cols,
            rows,
        },
        Request::Query { seq, id },
        Request::Detach {
            seq,
            id,
            processed: None,
        },
        Request::Label {
            seq,
            id,
            label: Some("meu".into()),
        },
        Request::Kill { seq, id },
    ] {
        let asked = format!("{request:?}");
        let reply = ask(&mut conn, request);
        assert!(matches!(reply, Reply::Error { .. }), "{asked} -> {reply:?}");
    }
}

/// O app: cria a reserva e fica ligado até o teste o matar.
#[test]
#[ignore = "roda só pelo `other_process`"]
fn child_app() {
    let (socket, id) = fixture();
    let mut conn = open(&socket);
    spawn_reserve(&mut conn, id);
    std::thread::sleep(Duration::from_secs(60));
}

fn spawn_reserve(conn: &mut UnixStream, id: Uuid) {
    let spawned = ask(
        conn,
        Request::Spawn {
            seq: 1,
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()],
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                (RESERVE_ENV.into(), "/x/fifo".into()),
            ],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: Some("shell reserva".into()),
            relay: false,
        },
    );
    assert!(matches!(spawned, Reply::Spawned { .. }), "{spawned:?}");
}

/// Um assert que falha não deixa o outro processo nem a reserva vivos.
struct Cleanup(Option<Child>, Arc<Host>);

impl Cleanup {
    fn crash(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.crash();
        self.1.kill_all();
    }
}

#[test]
fn a_waiting_reserve_is_only_its_apps_and_dies_with_it() {
    // Pasta curta: teto do caminho do socket.
    let dir = tempfile::Builder::new()
        .prefix("trs")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let host = Arc::new(Host::new());
    let mut cleanup = Cleanup(None, Arc::clone(&host));
    let server = Server::new(Arc::clone(&host));
    let serving = Arc::clone(&server);
    std::thread::spawn(move || serving.serve(&listener));

    // Este processo é o app; o estranho é outro.
    let id = Uuid::new_v4();
    let mut app = open(&socket);
    spawn_reserve(&mut app, id);
    let stranger = other_process("child_stranger", &socket, id)
        .status()
        .unwrap();
    assert!(stranger.success(), "o estranho alcançou a reserva");
    // O app abre a saída por outra conexão, como sempre.
    let attach = Request::Attach {
        seq: 2,
        id,
        relay: false,
    };
    assert!(matches!(
        ask(&mut open(&socket), attach),
        Reply::Attached { .. }
    ));
    assert!(matches!(
        ask(&mut app, Request::Kill { seq: 3, id }),
        Reply::Ok { .. }
    ));
    assert!(host.is_empty());

    // Agora o app é outro processo, e cai sem avisar.
    cleanup.0 = Some(other_process("child_app", &socket, id).spawn().unwrap());
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "não aconteceu: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until("a reserva subir", &|| !host.is_empty());
    assert!(!host.reachable(id, std::process::id()));
    cleanup.crash();
    until("a reserva morrer com o app", &|| host.is_empty());
    server.stop(&socket);
}
