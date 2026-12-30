//! CLI remota (v9 + relay): o `tyba-ptyd _cli` de verdade, rodando dentro
//! de um PTY do servidor real num socket temporário, pergunta ao app que se
//! ligou com `Attach { relay: true }` e devolve a resposta dele.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::{BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tyba_ptyd::host::{Host, RELAY_BUSY, RELAY_GONE, RELAY_NO_VIEWER, RELAY_OLD_VIEWER};
use tyba_ptyd::protocol::{
    read_frame, write_frame, Frame, RelayToken, Reply, Request, Sweep, PROTOCOL_VERSION,
};
use tyba_ptyd::server::Server;
use uuid::Uuid;

struct Daemon {
    server: Arc<Server>,
    socket: PathBuf,
    dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        // Pasta curta (teto do caminho do socket) e 0700 (o `_cli` confere).
        let dir = tempfile::Builder::new()
            .prefix("trl")
            .tempdir_in("/tmp")
            .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let socket = dir.path().join("d.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = Server::new(Arc::new(Host::new()));
        let serving = Arc::clone(&server);
        std::thread::spawn(move || serving.serve(&listener));
        Daemon {
            server,
            socket,
            dir,
        }
    }

    /// Arquivo de saída do script, na pasta do teste.
    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.stop(&self.socket);
    }
}

struct Conn {
    out: UnixStream,
    frames: Receiver<Frame<Reply>>,
    seq: u64,
    /// A saída que veio no anel do `Attached` (o que o PTY escreveu antes
    /// do `attach`): o [`Conn::output_until`] começa por ela.
    backlog: String,
}

impl Conn {
    fn open(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let (tx, frames) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(frame)) = read_frame::<Reply>(&mut input) {
                if tx.send(frame).is_err() {
                    return;
                }
            }
        });
        let mut conn = Conn {
            out: stream,
            frames,
            seq: 0,
            backlog: String::new(),
        };
        conn.send(Request::Hello {
            v: PROTOCOL_VERSION,
        });
        assert!(matches!(conn.next(), Reply::HelloOk { .. }));
        conn
    }

    fn seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn send(&mut self, request: Request) {
        self.send_with(request, Vec::new());
    }

    fn send_with(&mut self, request: Request, body: Vec<u8>) {
        write_frame(&mut self.out, &Frame::with_body(request, body)).unwrap();
    }

    fn frame(&mut self) -> Frame<Reply> {
        self.frames
            .recv_timeout(Duration::from_secs(10))
            .expect("quadro do daemon")
    }

    fn next(&mut self) -> Reply {
        self.frame().header
    }

    fn spawn(&mut self, d: &Daemon, id: Uuid, script: &str, relay: bool, extra: &[(&str, &str)]) {
        let seq = self.seq();
        let mut env = vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("TYBA_BIN".into(), env!("CARGO_BIN_EXE_tyba-ptyd").into()),
            ("TYBA_PTYD_SOCKET".into(), d.socket.display().to_string()),
            ("OUT".into(), d.dir.path().display().to_string()),
        ];
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self.send(Request::Spawn {
            seq,
            id,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env,
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            label: None,
            relay,
        });
        assert!(matches!(self.next(), Reply::Spawned { .. }));
    }

    fn attach(&mut self, id: Uuid, relay: bool) {
        let seq = self.seq();
        self.send(Request::Attach { seq, id, relay });
        let frame = self.frame();
        assert!(matches!(frame.header, Reply::Attached { .. }));
        // O que o filho escreveu antes do `attach` vem aqui, não num
        // `Output`: descartar o anel perdia o `echo` rápido (flake no CI).
        self.backlog.push_str(&String::from_utf8_lossy(&frame.body));
    }

    /// O próximo `RelayAsk` (ignora a saída do PTY).
    fn ask(&mut self, wait: Duration) -> Option<(Uuid, String, Vec<String>)> {
        let deadline = Instant::now() + wait;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(frame) = self.frames.recv_timeout(left) else {
                return None;
            };
            if let Reply::RelayAsk { id, rid, argv } = frame.header {
                return Some((id, rid, argv));
            }
        }
        None
    }

    /// A saída do PTY até conter `needle`.
    fn output_until(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut text = std::mem::take(&mut self.backlog);
        while !text.contains(needle) {
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("sem {needle:?} na saída: {text:?}"));
            if let Ok(frame) = self.frames.recv_timeout(left) {
                if let Reply::Output { .. } = frame.header {
                    text.push_str(&String::from_utf8_lossy(&frame.body));
                }
            }
        }
        text
    }
}

/// Espera o script escrever `name` (o código de saída do `_cli`).
fn wait_file(d: &Daemon, name: &str, within: Duration) -> String {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(d.file(name)) {
            if text.ends_with('\n') {
                return text.trim().to_string();
            }
        }
        assert!(Instant::now() < deadline, "{name} não apareceu");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// O `tyba` dentro da sessão chega ao app ligado com relay, com o id do PTY
/// e os argumentos; a resposta sai no stdout/stderr dele, com o código.
#[test]
fn the_cli_inside_the_pty_asks_the_relay_subscriber_and_prints_its_answer() {
    let d = Daemon::start();
    let mut app = Conn::open(&d.socket);
    let id = Uuid::new_v4();
    app.spawn(
        &d,
        id,
        r#"while [ ! -e "$OUT/go" ]; do sleep 0.05; done; "$TYBA_BIN" _cli pane ls --json; echo "rc=$?"; sleep 30"#,
        true,
        &[],
    );
    app.attach(id, true);
    std::fs::write(d.file("go"), "").unwrap();
    let (got, rid, argv) = app.ask(Duration::from_secs(10)).expect("RelayAsk");
    assert_eq!(got, id);
    assert_eq!(argv, ["pane", "ls", "--json"]);
    assert_eq!(rid.len(), 32);
    let first = app.seq();
    app.send_with(
        Request::RelayReply {
            seq: first,
            rid: rid.clone(),
            code: 3,
            stderr: "aviso-sintetico\n".into(),
        },
        b"saida-sintetica\n".to_vec(),
    );
    let text = app.output_until("rc=3");
    assert!(text.contains("saida-sintetica"), "{text:?}");
    assert!(text.contains("aviso-sintetico"), "{text:?}");
    // O `rid` é de uso único.
    let seq = app.seq();
    app.send(Request::RelayReply {
        seq,
        rid,
        code: 0,
        stderr: String::new(),
    });
    // O `Ok` da primeira resposta não tem ordem com a saída do PTY: o daemon
    // entrega a resposta ao `_cli` antes de pôr o `Ok` na fila, e o `rc=3`
    // pode chegar antes dele.
    let reply = loop {
        match app.next() {
            Reply::Output { .. } => continue,
            Reply::Ok { seq } if seq == first => continue,
            other => break other,
        }
    };
    assert!(
        matches!(reply, Reply::Error { seq: s, .. } if s == seq),
        "{reply:?}"
    );
    app.send(Request::Kill { seq: 99, id });
}

/// Token errado: recusa, sem dizer de qual sessão. Fora do primeiro
/// quadro, o `Relay` é recusado.
#[test]
fn a_wrong_token_is_refused() {
    let d = Daemon::start();
    let mut stream = UnixStream::connect(&d.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let relay = Request::Relay {
        v: PROTOCOL_VERSION,
        token: RelayToken("ab".repeat(32)),
        argv: vec!["pane".into(), "ls".into()],
    };
    write_frame(&mut stream, &Frame::new(relay.clone())).unwrap();
    let reply = read_frame::<Reply>(&mut stream).unwrap().unwrap().header;
    assert!(
        matches!(&reply, Reply::Error { message, .. } if message.contains("reopen it")),
        "{reply:?}"
    );
    let mut app = Conn::open(&d.socket);
    app.send(relay);
    assert!(matches!(app.next(), Reply::Error { .. }));
}

/// Sem ninguém ligado: sai 4 e diz por quê. Ligado só sem relay (o app de
/// antes): o mesmo código, com a mensagem do app antigo.
#[test]
fn without_a_relay_subscriber_the_cli_exits_4() {
    let d = Daemon::start();
    let mut app = Conn::open(&d.socket);
    let script = r#"
        "$TYBA_BIN" _cli pane ls 2>"$OUT/err1"; echo $? >"$OUT/rc1"
        while [ ! -e "$OUT/go" ]; do sleep 0.05; done
        "$TYBA_BIN" _cli pane ls 2>"$OUT/err2"; echo $? >"$OUT/rc2"
        sleep 30
    "#;
    let id = Uuid::new_v4();
    app.spawn(&d, id, script, true, &[]);
    assert_eq!(wait_file(&d, "rc1", Duration::from_secs(10)), "4");
    let err = std::fs::read_to_string(d.file("err1")).unwrap();
    assert!(err.contains(RELAY_NO_VIEWER), "{err}");
    app.attach(id, false);
    std::fs::write(d.file("go"), "").unwrap();
    assert_eq!(wait_file(&d, "rc2", Duration::from_secs(10)), "4");
    let err = std::fs::read_to_string(d.file("err2")).unwrap();
    assert!(err.contains(RELAY_OLD_VIEWER), "{err}");
    app.send(Request::Kill { seq: 99, id });
}

/// Rajada: no máximo 4 em voo chegam ao app, o resto é recusado na hora
/// (ocupado); o app que cai falha os em voo na hora, sem esperar os 30 s.
#[test]
fn a_flood_is_busy_and_a_dropped_subscriber_fails_its_asks_fast() {
    let d = Daemon::start();
    let mut owner = Conn::open(&d.socket);
    let id = Uuid::new_v4();
    let script = r#"
        while [ ! -e "$OUT/go" ]; do sleep 0.05; done
        for i in 1 2 3 4 5 6 7 8 9 10; do
            ( "$TYBA_BIN" _cli pane ls 2>"$OUT/err$i"; echo $? >"$OUT/rc$i" ) &
        done
        wait
        sleep 30
    "#;
    owner.spawn(&d, id, script, true, &[]);
    let mut viewer = Conn::open(&d.socket);
    viewer.attach(id, true);
    std::fs::write(d.file("go"), "").unwrap();
    let mut asks = 0;
    while viewer.ask(Duration::from_millis(1500)).is_some() {
        asks += 1;
    }
    assert!((1..=4).contains(&asks), "{asks} em voo");
    let busy = (1..=10)
        .filter(|i| {
            std::fs::read_to_string(d.file(&format!("err{i}")))
                .is_ok_and(|e| e.contains(RELAY_BUSY))
        })
        .count();
    assert_eq!(busy, 10 - asks, "o resto foi recusado na hora");
    let dropped = Instant::now();
    // A thread de leitura segura uma cópia do socket: fecha de verdade.
    viewer.out.shutdown(std::net::Shutdown::Both).unwrap();
    drop(viewer);
    for i in 1..=10 {
        assert_eq!(
            wait_file(&d, &format!("rc{i}"), Duration::from_secs(5)),
            "4"
        );
    }
    assert!(dropped.elapsed() < Duration::from_secs(10));
    let gone = (1..=10)
        .filter(|i| {
            std::fs::read_to_string(d.file(&format!("err{i}")))
                .is_ok_and(|e| e.contains(RELAY_GONE))
        })
        .count();
    assert_eq!(gone, asks);
    owner.send(Request::Kill { seq: 99, id });
}

/// O token está no env do filho (64 hex), e só lá: nem no `List`, nem no
/// `meta`. Sem `relay`, um `TYBA_RELAY_TOKEN` herdado não passa.
#[test]
fn the_token_lives_only_in_the_child_env() {
    let d = Daemon::start();
    let mut app = Conn::open(&d.socket);
    let (with, without) = (Uuid::new_v4(), Uuid::new_v4());
    // Portão: o `echo` sai depois do `attach`, senão a saída escapa do teste.
    let script = r#"while [ ! -e "$OUT/go-$TYBA_GATE" ]; do sleep 0.05; done; echo "tok=[$TYBA_RELAY_TOKEN]"; sleep 30"#;
    app.spawn(&d, with, script, true, &[("TYBA_GATE", "1")]);
    app.attach(with, false);
    std::fs::write(d.file("go-1"), "").unwrap();
    let text = app.output_until("]");
    let token = text
        .split("tok=[")
        .nth(1)
        .and_then(|t| t.split(']').next())
        .unwrap()
        .to_string();
    assert_eq!(token.len(), 64, "{text:?}");
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    let seq = app.seq();
    app.send(Request::List { seq });
    let ptys = loop {
        match app.next() {
            Reply::Ptys { ptys, .. } => break ptys,
            _ => continue,
        }
    };
    let listed = serde_json::to_string(&ptys).unwrap();
    assert!(!listed.contains(&token));
    assert!(ptys.iter().all(|p| p.meta.is_none()));

    app.spawn(
        &d,
        without,
        script,
        false,
        &[
            ("TYBA_RELAY_TOKEN", "herdado-sintetico"),
            ("TYBA_GATE", "2"),
        ],
    );
    app.attach(without, false);
    std::fs::write(d.file("go-2"), "").unwrap();
    let text = app.output_until("]");
    assert!(text.contains("tok=[]"), "{text:?}");
    app.send(Request::Kill { seq: 98, id: with });
    app.send(Request::Kill {
        seq: 99,
        id: without,
    });
    let _ = std::io::stdout().flush();
}

/// O primeiro quadro é lido com o teto do `Relay` (16 KiB), mas o
/// `AgentEvent` segue com o dele (8 KiB): acima, fecha sem resposta. Um
/// `Relay` acima de 16 KiB também.
#[test]
fn first_frame_caps_hold_per_request() {
    use tyba_ptyd::protocol::{AgentEvent, MAX_AGENT_EVENT_BYTES, MAX_RELAY_HEADER_BYTES};
    let d = Daemon::start();
    let closes = |request: serde_json::Value| {
        let mut stream = UnixStream::connect(&d.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // Escrita crua: o `write_frame` não confere tetos tão baixos.
        let header = serde_json::to_vec(&request).unwrap();
        let mut wire = (header.len() as u32).to_be_bytes().to_vec();
        wire.extend_from_slice(&0u32.to_be_bytes());
        wire.extend_from_slice(&header);
        let _ = stream.write_all(&wire);
        matches!(read_frame::<Reply>(&mut stream), Ok(None) | Err(_))
    };
    // Campo desconhecido fora do `event` é aceito pelo serde: só o teto
    // recusa este `AgentEvent` gordo.
    let mut fat = serde_json::to_value(Request::AgentEvent {
        v: PROTOCOL_VERSION,
        event: AgentEvent {
            hook_event_name: "Stop".into(),
            notification_type: None,
            tool_name: None,
            subagent: false,
            summary: None,
            has_background_tasks: false,
            has_session_crons: false,
            stop_hook_active: false,
        },
    })
    .unwrap();
    fat["pad"] = "x".repeat(MAX_AGENT_EVENT_BYTES as usize).into();
    assert!(closes(fat), "AgentEvent acima de 8 KiB");
    let big = Request::Relay {
        v: PROTOCOL_VERSION,
        token: RelayToken("ab".repeat(32)),
        argv: vec!["a".repeat(MAX_RELAY_HEADER_BYTES as usize)],
    };
    assert!(
        closes(serde_json::to_value(big).unwrap()),
        "Relay acima de 16 KiB"
    );
    // E um `Relay` dentro do teto responde (aqui, recusa: token errado).
    let ok = Request::Relay {
        v: PROTOCOL_VERSION,
        token: RelayToken("ab".repeat(32)),
        argv: vec!["a".repeat(10 * 1024)],
    };
    assert!(
        !closes(serde_json::to_value(ok).unwrap()),
        "Relay de 10 KiB"
    );
}

/// L2: `_cli` mortos (Ctrl-C, `timeout`) não seguram as 4 vagas em voo do
/// PTY por 30 s: o daemon vê o socket deles fechar e solta; o próximo
/// `tyba` chega ao app.
#[test]
fn dead_clis_free_their_in_flight_slots() {
    let d = Daemon::start();
    let mut owner = Conn::open(&d.socket);
    let id = Uuid::new_v4();
    // `start`: os 4 só saem depois do `attach` com relay; antes, cairiam em
    // "sem app" e nunca chegariam ao viewer.
    let script = r#"
        while [ ! -e "$OUT/start" ]; do sleep 0.05; done
        "$TYBA_BIN" _cli a 2>/dev/null & p1=$!
        "$TYBA_BIN" _cli b 2>/dev/null & p2=$!
        "$TYBA_BIN" _cli c 2>/dev/null & p3=$!
        "$TYBA_BIN" _cli d 2>/dev/null & p4=$!
        while [ ! -e "$OUT/go" ]; do sleep 0.05; done
        kill $p1 $p2 $p3 $p4
        wait
        sleep 0.5
        "$TYBA_BIN" _cli e 2>"$OUT/err5"; echo $? >"$OUT/rc5"
        sleep 30
    "#;
    let mut viewer = Conn::open(&d.socket);
    owner.spawn(&d, id, script, true, &[]);
    viewer.attach(id, true);
    std::fs::write(d.file("start"), "").unwrap();
    for _ in 0..4 {
        viewer.ask(Duration::from_secs(10)).expect("um dos 4");
    }
    std::fs::write(d.file("go"), "").unwrap();
    let (_, rid, argv) = viewer
        .ask(Duration::from_secs(10))
        .expect("o 5º chega: as vagas foram soltas");
    assert_eq!(argv, ["e"]);
    let seq = viewer.seq();
    viewer.send(Request::RelayReply {
        seq,
        rid,
        code: 0,
        stderr: String::new(),
    });
    assert_eq!(wait_file(&d, "rc5", Duration::from_secs(10)), "0");
    owner.send(Request::Kill { seq: 99, id });
}
