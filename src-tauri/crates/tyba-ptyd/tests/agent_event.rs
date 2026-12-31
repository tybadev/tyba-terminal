//! SSH fase 2, bloco 3: o `AgentEvent` (v8) contra o servidor real num
//! socket temporário. A sessão do evento sai da árvore de processos de quem
//! conectou (só Linux); fora do Linux, o pedido é recusado.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io::{BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tyba_ptyd::host::Host;
use tyba_ptyd::protocol::{
    read_frame, write_frame, AgentEvent, Frame, Reply, Request, Sweep, PROTOCOL_VERSION,
};
use tyba_ptyd::server::Server;
use uuid::Uuid;

struct Daemon {
    server: Arc<Server>,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        // Pasta curta: o caminho do socket tem teto de ~104 bytes.
        let dir = tempfile::Builder::new()
            .prefix("tae")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("d.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = Server::new(Arc::new(Host::new()));
        let serving = Arc::clone(&server);
        std::thread::spawn(move || serving.serve(&listener));
        Daemon {
            server,
            socket,
            _dir: dir,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.stop(&self.socket);
    }
}

/// Uma conexão de app: o `hello` já feito, e os quadros que chegam numa
/// fila (lidos por uma thread, para esperar com prazo sem cortar um quadro).
struct Conn {
    out: UnixStream,
    frames: Receiver<Frame<Reply>>,
    seq: u64,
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

    fn spawn(&mut self, id: Uuid, script: &str, env: &[(&str, String)]) {
        let seq = self.seq();
        let mut env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        env.push(("PATH".into(), "/usr/bin:/bin".into()));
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
            relay: false,
        });
        assert!(matches!(self.next(), Reply::Spawned { .. }));
    }

    /// Liga a saída de `id`; devolve o que veio logo depois do `Attached`
    /// sem esperar (o estado do agente, se houver).
    fn attach(&mut self, id: Uuid) -> Vec<Reply> {
        let seq = self.seq();
        self.send(Request::Attach {
            seq,
            id,
            relay: false,
        });
        assert!(matches!(self.next(), Reply::Attached { .. }));
        self.fence(id)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn write(&mut self, id: Uuid, bytes: &[u8]) {
        let seq = self.seq();
        self.send_with(Request::Write { seq, id }, bytes.to_vec());
    }

    fn kill(&mut self, id: Uuid) {
        let seq = self.seq();
        self.send(Request::Kill { seq, id });
    }

    /// Tudo que chegou antes da resposta a um `Query` (a fila da conexão é
    /// uma só, na ordem): um `Agent` que entrou antes aparece aqui.
    fn fence(&mut self, id: Uuid) -> Vec<Reply> {
        let seq = self.seq();
        self.send(Request::Query { seq, id });
        let mut seen = Vec::new();
        loop {
            match self.next() {
                Reply::State { seq: got, .. } if got == seq => return seen,
                other => seen.push(other),
            }
        }
    }

    /// Lê até `pred` dizer que basta, ou até o prazo.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn collect_until(
        &mut self,
        wait: Duration,
        mut pred: impl FnMut(&Frame<Reply>) -> bool,
    ) -> Vec<Frame<Reply>> {
        let deadline = Instant::now() + wait;
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(frame) = self.frames.recv_timeout(left) else {
                break;
            };
            let done = pred(&frame);
            seen.push(frame);
            if done {
                break;
            }
        }
        seen
    }
}

fn agents(frames: &[Reply]) -> Vec<(Uuid, AgentEvent)> {
    frames
        .iter()
        .filter_map(|r| match r {
            Reply::Agent { id, event, .. } => Some((*id, event.clone())),
            _ => None,
        })
        .collect()
}

fn event(summary: &str) -> AgentEvent {
    AgentEvent {
        hook_event_name: "Notification".into(),
        notification_type: Some("permission_prompt".into()),
        tool_name: Some("Bash".into()),
        subagent: false,
        summary: Some(summary.into()),
        has_background_tasks: false,
        has_session_crons: false,
        stop_hook_active: false,
    }
}

/// O hook: uma conexão própria, só o `AgentEvent` (sem `hello`), e a
/// resposta. `None` quando o daemon fechou sem responder.
fn send_event(socket: &Path, request: &Request) -> Option<Reply> {
    let header = serde_json::to_vec(request).unwrap();
    send_raw(socket, &header)
}

fn send_raw(socket: &Path, header: &[u8]) -> Option<Reply> {
    let stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut out = stream.try_clone().unwrap();
    let mut raw = (header.len() as u32).to_be_bytes().to_vec();
    raw.extend_from_slice(&0u32.to_be_bytes());
    raw.extend_from_slice(header);
    // O daemon pode fechar antes de ler tudo (grande demais): a escrita
    // falhar também é recusa.
    let _ = out.write_all(&raw);
    let mut input = BufReader::new(stream);
    read_frame::<Reply>(&mut input)
        .ok()
        .flatten()
        .map(|f| f.header)
}

fn agent_event(v: u32, event: AgentEvent) -> Request {
    Request::AgentEvent { v, event }
}

// ============================ em todo SO ============================

#[test]
fn a_body_bigger_than_the_cap_is_refused_without_an_answer() {
    let daemon = Daemon::start();
    let big = agent_event(PROTOCOL_VERSION, event(&"x".repeat(9 * 1024)));
    assert_eq!(send_event(&daemon.socket, &big), None);
    // O daemon segue de pé.
    Conn::open(&daemon.socket);
}

#[test]
fn a_field_outside_the_closed_list_is_refused() {
    let daemon = Daemon::start();
    for field in ["transcript_path", "cwd", "tool_input", "session_id"] {
        let header = format!(
            r#"{{"op":"agent_event","v":{PROTOCOL_VERSION},"event":{{"hook_event_name":"Stop","{field}":"/home/u/x"}}}}"#
        );
        assert_eq!(send_raw(&daemon.socket, header.as_bytes()), None, "{field}");
    }
}

#[test]
fn an_agent_event_of_another_version_or_after_the_hello_is_refused() {
    let daemon = Daemon::start();
    match send_event(&daemon.socket, &agent_event(7, event("v7"))) {
        Some(Reply::Error { message, .. }) => {
            assert!(message.contains(&PROTOCOL_VERSION.to_string()), "{message}")
        }
        other => panic!("{other:?}"),
    }
    let mut conn = Conn::open(&daemon.socket);
    conn.send(agent_event(PROTOCOL_VERSION, event("depois do hello")));
    match conn.next() {
        Reply::Error { message, .. } => assert!(message.contains("primeiro quadro"), "{message}"),
        other => panic!("{other:?}"),
    }
}

/// O primeiro quadro tem prazo TOTAL: gotejando um byte a cada 0,5 s (cada
/// leitura dentro de qualquer prazo por leitura), a conexão cai em cerca de
/// 2 s, sem resposta.
#[test]
fn a_dripped_first_frame_is_dropped_at_the_total_deadline() {
    let daemon = Daemon::start();
    for request in [
        Request::Hello {
            v: PROTOCOL_VERSION,
        },
        agent_event(PROTOCOL_VERSION, event("gota")),
    ] {
        let header = serde_json::to_vec(&request).unwrap();
        let mut raw = (header.len() as u32).to_be_bytes().to_vec();
        raw.extend_from_slice(&0u32.to_be_bytes());
        raw.extend_from_slice(&header);
        let mut stream = UnixStream::connect(&daemon.socket).unwrap();
        let reader = stream.try_clone().unwrap();
        let at = Instant::now();
        let closed = std::thread::spawn(move || {
            let mut input = BufReader::new(reader);
            let reply = read_frame::<Reply>(&mut input).ok().flatten();
            (reply.map(|f| f.header), at.elapsed())
        });
        for byte in raw {
            if stream.write_all(&[byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            if closed.is_finished() {
                break;
            }
        }
        let (reply, took) = closed.join().unwrap();
        assert_eq!(reply, None, "gotejado não é atendido");
        assert!(
            took < Duration::from_millis(5000),
            "segurou a vaga {took:?}"
        );
        assert!(
            took >= Duration::from_millis(1500),
            "caiu cedo demais {took:?}"
        );
    }
}

/// O prazo do primeiro quadro não sobra para depois do `Hello`: uma
/// conexão parada por mais que ele segue viva e atendida (o `Deadline`
/// mexe no mesmo `SO_RCVTIMEO`, que o servidor zera depois do `Hello`).
#[test]
fn a_connection_idle_after_the_hello_stays_open() {
    let daemon = Daemon::start();
    let mut conn = Conn::open(&daemon.socket);
    std::thread::sleep(Duration::from_millis(2600));
    let seq = conn.seq();
    conn.send(Request::List { seq });
    match conn.next() {
        Reply::Ptys { seq: got, .. } => assert_eq!(got, seq),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_older_hello_is_another_version() {
    assert_eq!(PROTOCOL_VERSION, 9);
    let daemon = Daemon::start();
    for v in [7, 8] {
        match send_event(&daemon.socket, &Request::Hello { v }) {
            Some(Reply::Error { message, .. }) => {
                assert_eq!(message, "protocolo do daemon é a versão 9")
            }
            other => panic!("{other:?}"),
        }
    }
}

/// Fora do Linux não há `/proc` para achar a sessão: recusa clara, e o
/// app ligado não recebe nada.
#[cfg(not(target_os = "linux"))]
#[test]
fn outside_linux_an_agent_event_is_refused() {
    let daemon = Daemon::start();
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    app.spawn(id, "sleep 30", &[]);
    app.attach(id);
    match send_event(&daemon.socket, &agent_event(PROTOCOL_VERSION, event("mac"))) {
        Some(Reply::Error { message, .. }) => assert!(message.contains("Linux"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(agents(&app.fence(id)).is_empty());
    app.kill(id);
}

// ============================== Linux ==============================

/// O cliente de teste que roda DENTRO de um PTY: este mesmo binário de
/// teste, chamado pelo `sh` do PTY. Sem o env, não faz nada (é ignorado na
/// rodada normal).
#[test]
#[ignore]
fn agent_hook_helper() {
    let Ok(socket) = std::env::var("TYBA_TEST_SOCKET") else {
        return;
    };
    let tag = std::env::var("TYBA_TEST_TAG").unwrap_or_default();
    let count: u32 = std::env::var("TYBA_TEST_COUNT")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(1);
    let mut ok = 0;
    for n in 0..count {
        let request = agent_event(PROTOCOL_VERSION, event(&format!("{tag}-{n}")));
        if matches!(
            send_event(Path::new(&socket), &request),
            Some(Reply::Ok { .. })
        ) {
            ok += 1;
        }
    }
    println!("helper-done ok={ok}");
}

/// O contrato do `AgentEvent` (doc em `protocol.rs`): quem manda espera a
/// resposta antes de sair, vivo enquanto o daemon sobe pela árvore no
/// `/proc` — e é aceito. O helper espera o `Ok` e conta quantos vieram.
#[cfg(target_os = "linux")]
#[test]
fn a_sender_that_waits_for_the_answer_is_accepted() {
    let daemon = Daemon::start();
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    app.spawn(id, &helper_script(true, ""), &helper_env(&daemon, "w", 3));
    app.attach(id);
    app.write(id, b"\n");
    let mut text = String::new();
    app.collect_until(Duration::from_secs(20), |frame| {
        if let Reply::Output { .. } = frame.header {
            text.push_str(&String::from_utf8_lossy(&frame.body));
        }
        text.contains("helper-done")
    });
    assert!(text.contains("helper-done ok=3"), "{text:?}");
    app.kill(id);
}

/// O `sh` do PTY chama o helper como FILHO (o `; echo` impede o `exec`).
#[cfg(target_os = "linux")]
fn helper_script(wait_input: bool, then: &str) -> String {
    let wait = if wait_input { "read go; " } else { "" };
    format!(
        "{wait}\"$TYBA_TEST_EXE\" --exact agent_hook_helper --ignored --nocapture --test-threads=1 -q; echo fim; {then}sleep 30"
    )
}

#[cfg(target_os = "linux")]
fn helper_env(daemon: &Daemon, tag: &str, count: u32) -> Vec<(&'static str, String)> {
    vec![
        (
            "TYBA_TEST_EXE",
            std::env::current_exe().unwrap().display().to_string(),
        ),
        ("TYBA_TEST_SOCKET", daemon.socket.display().to_string()),
        ("TYBA_TEST_TAG", tag.to_string()),
        ("TYBA_TEST_COUNT", count.to_string()),
    ]
}

/// Lê até o helper dizer que acabou; devolve os `Agent` que vieram junto.
#[cfg(target_os = "linux")]
fn until_helper_done(conn: &mut Conn) -> Vec<(Uuid, AgentEvent)> {
    let mut text = String::new();
    let frames = conn.collect_until(Duration::from_secs(20), |frame| {
        if let Reply::Output { .. } = frame.header {
            text.push_str(&String::from_utf8_lossy(&frame.body));
        }
        text.contains("helper-done")
    });
    assert!(
        text.contains("helper-done"),
        "o helper não acabou: {text:?}"
    );
    let replies: Vec<Reply> = frames.into_iter().map(|f| f.header).collect();
    agents(&replies)
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_inside_a_hosted_pty_delivers_to_who_is_attached() {
    let daemon = Daemon::start();
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    app.spawn(id, &helper_script(true, ""), &helper_env(&daemon, "a", 1));
    assert!(agents(&app.attach(id)).is_empty());
    app.write(id, b"\n");
    let mut got = until_helper_done(&mut app);
    got.extend(agents(&app.fence(id)));
    assert_eq!(got, vec![(id, event("a-0"))]);
    app.kill(id);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_outside_every_pty_is_refused() {
    let daemon = Daemon::start();
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    app.spawn(id, "sleep 30", &[]);
    app.attach(id);
    // O próprio teste: filho do cargo, não de um PTY do daemon.
    match send_event(
        &daemon.socket,
        &agent_event(PROTOCOL_VERSION, event("fora")),
    ) {
        Some(Reply::Error { message, .. }) => {
            assert!(message.contains("nenhum PTY"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    // Dentro do teto do quadro, mas com o resumo acima de 256 bytes.
    let long = agent_event(PROTOCOL_VERSION, event(&"r".repeat(300)));
    match send_event(&daemon.socket, &long) {
        Some(Reply::Error { message, .. }) => assert!(message.contains("summary"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(agents(&app.fence(id)).is_empty());
    let mut late = Conn::open(&daemon.socket);
    assert!(
        agents(&late.attach(id)).is_empty(),
        "nem como último estado"
    );
    app.kill(id);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_of_another_pty_delivers_only_to_its_own() {
    let daemon = Daemon::start();
    let mut app_a = Conn::open(&daemon.socket);
    let mut app_b = Conn::open(&daemon.socket);
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    app_a.spawn(a, "sleep 30", &[]);
    app_b.spawn(b, &helper_script(true, ""), &helper_env(&daemon, "b", 1));
    app_a.attach(a);
    app_b.attach(b);
    app_b.write(b, b"\n");
    let mut got = until_helper_done(&mut app_b);
    got.extend(agents(&app_b.fence(b)));
    assert_eq!(got, vec![(b, event("b-0"))]);
    assert!(agents(&app_a.fence(a)).is_empty(), "o A não recebe o do B");
    let mut late = Conn::open(&daemon.socket);
    assert!(agents(&late.attach(a)).is_empty());
    app_a.kill(a);
    app_b.kill(b);
}

#[cfg(target_os = "linux")]
#[test]
fn a_burst_is_capped_and_ends_on_the_last_state() {
    let daemon = Daemon::start();
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    app.spawn(id, &helper_script(true, ""), &helper_env(&daemon, "r", 20));
    app.attach(id);
    app.write(id, b"\n");
    let mut got = until_helper_done(&mut app);
    // O coalescido sai no fim da janela de 1 s.
    let frames = app.collect_until(Duration::from_millis(1500), |_| false);
    let replies: Vec<Reply> = frames.into_iter().map(|f| f.header).collect();
    got.extend(agents(&replies));
    let summaries: Vec<String> = got
        .iter()
        .map(|(got, e)| {
            assert_eq!(*got, id);
            e.summary.clone().unwrap()
        })
        .collect();
    let first: Vec<String> = (0..8).map(|n| format!("r-{n}")).collect();
    assert_eq!(&summaries[..8], &first[..], "{summaries:?}");
    assert!(
        summaries.len() < 20,
        "a rajada passou inteira: {summaries:?}"
    );
    assert_eq!(summaries.last().map(String::as_str), Some("r-19"));
    app.kill(id);
}

#[cfg(target_os = "linux")]
#[test]
fn an_attach_after_the_event_gets_the_last_state() {
    let daemon = Daemon::start();
    let done = daemon._dir.path().join("pronto");
    let mut env = helper_env(&daemon, "c", 2);
    env.push(("TYBA_TEST_DONE", done.display().to_string()));
    let mut app = Conn::open(&daemon.socket);
    let id = Uuid::new_v4();
    // Ninguém ligado enquanto o helper manda.
    app.spawn(id, &helper_script(false, ": > \"$TYBA_TEST_DONE\"; "), &env);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done.exists() {
        assert!(Instant::now() < deadline, "o helper não acabou");
        std::thread::sleep(Duration::from_millis(20));
    }
    let replies = app.attach(id);
    assert_eq!(agents(&replies), vec![(id, event("c-1"))]);
    assert!(
        replies
            .iter()
            .all(|r| !matches!(r, Reply::Agent { replay: false, .. })),
        "o guardado vem como replay: {replies:?}"
    );
    app.kill(id);
}
