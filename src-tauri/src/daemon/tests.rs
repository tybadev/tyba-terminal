use std::io::BufReader;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::endpoint::{probe, publish, Probe, PublishError, Published};
use super::host::Host;
use super::protocol::{
    read_frame, write_frame, Frame, Reply, Request, Sweep, MAX_HEADER_BYTES, PROTOCOL_VERSION,
};
use super::server::Server;

/// Pasta curta: socket unix tem teto de ~104 bytes no caminho.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tdd-{}", &Uuid::new_v4().simple().to_string()[..8]));
        Dir(dir)
    }
    fn socket(&self) -> PathBuf {
        self.0.join("daemon.sock")
    }
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ============================== endpoint ==============================

#[test]
fn publishing_on_a_fresh_path_serves_and_leaves_only_the_public_name() {
    let dir = Dir::new();
    let _listener = publish(&dir.socket()).unwrap();
    assert_eq!(probe(&dir.socket()), Probe::Serving);
    assert_eq!(
        dir.names(),
        vec!["daemon.lock".to_string(), "daemon.sock".to_string()]
    );
}

#[test]
fn a_second_daemon_declines_while_the_first_serves() {
    let dir = Dir::new();
    let _first = publish(&dir.socket()).unwrap();
    let before = std::fs::metadata(dir.socket()).unwrap().ino();
    assert!(matches!(
        publish(&dir.socket()),
        Err(PublishError::AlreadyServing)
    ));
    assert_eq!(std::fs::metadata(dir.socket()).unwrap().ino(), before);
    assert_eq!(probe(&dir.socket()), Probe::Serving);
    assert_eq!(
        dir.names(),
        vec!["daemon.lock".to_string(), "daemon.sock".to_string()]
    );
}

#[test]
fn a_dead_leftover_is_replaced_in_place() {
    let dir = Dir::new();
    crate::session::create_private_dir(&dir.0).unwrap();
    drop(UnixListener::bind(dir.socket()).unwrap());
    let dead = std::fs::metadata(dir.socket()).unwrap().ino();
    assert_eq!(probe_once_closed(&dir.socket()), Probe::Dead);

    let _listener = publish(&dir.socket()).unwrap();
    assert_ne!(std::fs::metadata(dir.socket()).unwrap().ino(), dead);
    assert_eq!(probe(&dir.socket()), Probe::Serving);
    assert_eq!(
        dir.names(),
        vec!["daemon.lock".to_string(), "daemon.sock".to_string()]
    );
}

#[test]
fn what_is_not_a_socket_is_never_touched() {
    let dir = Dir::new();
    crate::session::create_private_dir(&dir.0).unwrap();
    std::fs::write(dir.socket(), b"de outro").unwrap();
    assert_eq!(probe(&dir.socket()), Probe::Unknown);
    assert!(matches!(
        publish(&dir.socket()),
        Err(PublishError::Undecided(_))
    ));
    assert_eq!(std::fs::read(dir.socket()).unwrap(), b"de outro");
    assert_eq!(
        dir.names(),
        vec!["daemon.lock".to_string(), "daemon.sock".to_string()]
    );
}

#[test]
fn a_live_daemon_keeps_its_name_even_when_its_socket_looks_dead() {
    // O caso do macOS: fila de `accept` cheia responde `ECONNREFUSED`. Aqui
    // o socket some de vez, e mesmo assim a trava do vivo segura o nome.
    let dir = Dir::new();
    let _first = publish(&dir.socket()).unwrap();
    std::fs::remove_file(dir.socket()).unwrap();
    assert!(matches!(
        publish(&dir.socket()),
        Err(PublishError::AlreadyServing)
    ));
    assert!(!dir.socket().exists());
}

/// Publica quando a trava solta. Um filho que outro teste está subindo
/// (entre o `fork` e o `exec`) pode carregar uma cópia do fd da trava por um
/// instante: o `flock` é da descrição do arquivo, e só o `exec` fecha a cópia
/// (`O_CLOEXEC`).
fn publish_when_free(socket: &Path) -> Result<Published, PublishError> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match publish(socket) {
            Err(PublishError::AlreadyServing) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20))
            }
            other => return other,
        }
    }
}

/// O `probe` de um socket cujo dono já fechou. Pela mesma cópia de fd num
/// filho entre `fork` e `exec`, o listener pode seguir aceitando `connect`
/// por um instante depois que o daemon saiu: espera virar `Dead`, com teto.
fn probe_once_closed(socket: &Path) -> Probe {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let seen = probe(socket);
        if seen == Probe::Dead || Instant::now() >= deadline {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_lock_of_a_dead_daemon_is_free_for_the_next() {
    let dir = Dir::new();
    drop(publish(&dir.socket()).unwrap());
    let _next = publish_when_free(&dir.socket()).unwrap();
    assert_eq!(probe(&dir.socket()), Probe::Serving);
}

#[test]
fn a_missing_socket_is_dead() {
    let dir = Dir::new();
    assert_eq!(probe(&dir.socket()), Probe::Dead);
}

#[test]
fn stopping_the_server_leaves_the_public_name_for_the_next_daemon() {
    let dir = Dir::new();
    let (server, _host) = start(&dir);
    server.stop(&dir.socket());
    std::thread::sleep(Duration::from_millis(100));
    assert!(dir.socket().exists());
}

// ============================== protocolo ==============================

#[test]
fn a_frame_carries_header_and_raw_bytes() {
    let id = Uuid::new_v4();
    let frame = Frame::with_body(Request::Write { seq: 7, id }, vec![0, 27, b'[', 255]);
    let mut wire = Vec::new();
    write_frame(&mut wire, &frame).unwrap();
    let back = read_frame::<Request>(&mut wire.as_slice())
        .unwrap()
        .unwrap();
    assert_eq!(back, frame);
    assert!(read_frame::<Request>(&mut &[][..]).unwrap().is_none());
}

#[test]
fn an_oversized_header_is_refused_before_reading_it() {
    let mut wire = Vec::new();
    wire.extend_from_slice(&(MAX_HEADER_BYTES + 1).to_be_bytes());
    wire.extend_from_slice(&0u32.to_be_bytes());
    assert!(read_frame::<Request>(&mut wire.as_slice()).is_err());
}

// ============================== servidor ==============================

fn start(dir: &Dir) -> (Arc<Server>, Arc<Host>) {
    start_at(&dir.socket())
}

fn start_at(socket: &Path) -> (Arc<Server>, Arc<Host>) {
    let published = publish(socket).unwrap();
    let host = Arc::new(Host::new());
    let server = Server::new(Arc::clone(&host));
    let serving = Arc::clone(&server);
    std::thread::spawn(move || serving.serve(&published.listener));
    (server, host)
}

struct Client {
    out: UnixStream,
    input: BufReader<UnixStream>,
    seq: u64,
    /// O último pedido mandado, só o nome: diz em qual passo o daemon não
    /// respondeu quando um teste falha no CI.
    last: String,
    /// O código que veio no `Attached`: o processo saiu antes do `attach`, e
    /// aí o daemon não manda `Exit` (ver `Reply::Attached.exited`).
    exited_at_attach: Option<Option<i32>>,
}

impl Client {
    fn connect(socket: &Path) -> Client {
        let mut client = Client::raw(socket);
        client.send(
            Request::Hello {
                v: PROTOCOL_VERSION,
            },
            vec![],
        );
        assert!(matches!(
            client.next(),
            Reply::HelloOk {
                v: PROTOCOL_VERSION,
                ..
            }
        ));
        client
    }

    fn raw(socket: &Path) -> Client {
        let out = UnixStream::connect(socket).unwrap();
        out.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let input = BufReader::new(out.try_clone().unwrap());
        Client {
            out,
            input,
            seq: 0,
            last: String::new(),
            exited_at_attach: None,
        }
    }

    fn send(&mut self, request: Request, body: Vec<u8>) {
        self.last = format!("{request:?}")
            .split([' ', '{', '('])
            .next()
            .unwrap_or_default()
            .to_owned();
        write_frame(&mut self.out, &Frame::with_body(request, body)).unwrap();
    }

    fn seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn frame(&mut self) -> Option<Frame<Reply>> {
        read_frame::<Reply>(&mut self.input).ok().flatten()
    }

    fn next(&mut self) -> Reply {
        match self.frame() {
            Some(frame) => frame.header,
            None => panic!("o daemon não respondeu (último pedido: {})", self.last),
        }
    }

    fn spawn(&mut self, id: Uuid, argv: &[&str], env: &[(&str, &str)]) -> Option<u32> {
        self.spawn_sweeping(id, argv, env, Sweep::Never)
    }

    fn spawn_sweeping(
        &mut self,
        id: Uuid,
        argv: &[&str],
        env: &[(&str, &str)],
        sweep: Sweep,
    ) -> Option<u32> {
        let seq = self.seq();
        self.send(
            Request::Spawn {
                label: None,
                seq,
                id,
                argv: argv.iter().map(|s| s.to_string()).collect(),
                env: env
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                cwd: None,
                cols: 80,
                rows: 24,
                meta: None,
                sweep,
                relay: false,
            },
            vec![],
        );
        match self.next() {
            Reply::Spawned { pid, .. } => pid,
            other => panic!("spawn: {other:?}"),
        }
    }

    /// O anel devolvido no `attach`.
    fn attach(&mut self, id: Uuid) -> Vec<u8> {
        let seq = self.seq();
        self.send(
            Request::Attach {
                seq,
                id,
                relay: false,
            },
            vec![],
        );
        let frame = self.frame().expect("attach respondido");
        match frame.header {
            Reply::Attached { exited, .. } => self.exited_at_attach = exited,
            other => panic!("{other:?}"),
        }
        frame.body
    }

    /// Junta saída até `needle` aparecer; devolve tudo que viu.
    fn read_until(&mut self, mut seen: Vec<u8>, needle: &str) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !String::from_utf8_lossy(&seen).contains(needle) {
            assert!(
                Instant::now() < deadline,
                "sem {needle:?} em {:?}",
                String::from_utf8_lossy(&seen)
            );
            match self.frame() {
                Some(Frame {
                    header: Reply::Output { .. },
                    body,
                }) => seen.extend(body),
                Some(_) => {}
                None => panic!("conexão fechou antes de {needle:?}"),
            }
        }
        seen
    }

    fn exit_code(&mut self) -> Option<i32> {
        if let Some(code) = self.exited_at_attach.take() {
            return code;
        }
        loop {
            match self.next() {
                Reply::Exit { code, .. } => return code,
                Reply::Output { .. } | Reply::Ok { .. } => {}
                other => panic!("esperava a saída: {other:?}"),
            }
        }
    }
}

const PATH: (&str, &str) = ("PATH", "/usr/bin:/bin");

#[test]
fn a_spawned_shell_takes_input_and_reports_its_output_and_exit() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(
        id,
        &[
            "/bin/sh",
            "-c",
            "printf pronto; read x; printf 'eco:%s' \"$x\"",
        ],
        &[PATH],
    );
    let ring = client.attach(id);
    client.read_until(ring, "pronto");
    let seq = client.seq();
    client.send(Request::Write { seq, id }, b"abc\n".to_vec());
    client.read_until(vec![], "eco:abc");
    assert_eq!(client.exit_code(), Some(0));
}

#[test]
fn the_pty_outlives_its_client_and_the_next_one_gets_the_ring() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    {
        let mut first = Client::connect(&dir.socket());
        first.spawn(
            id,
            &["/bin/sh", "-c", "printf 'antes do app fechar'; sleep 30"],
            &[PATH],
        );
        let ring = first.attach(id);
        first.read_until(ring, "antes do app fechar");
    }
    let mut second = Client::connect(&dir.socket());
    let seq = second.seq();
    second.send(Request::List { seq }, vec![]);
    match second.next() {
        Reply::Ptys { ptys, .. } => {
            assert_eq!(ptys.len(), 1);
            assert_eq!(ptys[0].id, id);
            assert_eq!(ptys[0].exited, None);
        }
        other => panic!("list: {other:?}"),
    }
    let ring = second.attach(id);
    assert!(String::from_utf8_lossy(&ring).contains("antes do app fechar"));
    let seq = second.seq();
    second.send(Request::Kill { seq, id }, vec![]);
    second.exit_code();
}

/// O `attached` do `List` (v6) para a lista de outro app.
fn attached(client: &mut Client, id: Uuid) -> bool {
    let seq = client.seq();
    client.send(Request::List { seq }, vec![]);
    loop {
        match client.next() {
            Reply::Ptys { ptys, .. } => {
                return ptys.iter().find(|p| p.id == id).expect("listado").attached
            }
            Reply::Output { .. } | Reply::Ok { .. } => {}
            other => panic!("list: {other:?}"),
        }
    }
}

/// v6: a segunda instância vê que o PTY tem app ligado — enquanto a
/// primeira o usa, e não depois que ela desliga ou cai.
#[test]
fn the_list_says_whether_another_app_is_attached() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    let mut second = Client::connect(&dir.socket());
    {
        let mut first = Client::connect(&dir.socket());
        first.spawn(id, &["/bin/sh", "-c", "printf vivo; sleep 30"], &[PATH]);
        assert!(!attached(&mut second, id), "ninguém ligado ainda");
        let ring = first.attach(id);
        first.read_until(ring, "vivo");
        assert!(attached(&mut second, id), "a primeira está ligada");
        let seq = first.seq();
        first.send(
            Request::Detach {
                seq,
                id,
                processed: None,
            },
            vec![],
        );
        while !matches!(first.next(), Reply::Ok { seq: s } if s == seq) {}
        assert!(!attached(&mut second, id), "desligou no ⌘Q");
        first.attach(id);
        assert!(attached(&mut second, id));
    }
    // A primeira caiu (a conexão fechou sem detach).
    let deadline = Instant::now() + Duration::from_secs(10);
    while attached(&mut second, id) {
        assert!(Instant::now() < deadline, "a conexão caída seguiu ligada");
        std::thread::sleep(Duration::from_millis(20));
    }
    let seq = second.seq();
    second.send(Request::Kill { seq, id }, vec![]);
}

#[test]
fn kill_takes_the_whole_process_group_down() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    let pid = client
        .spawn(
            id,
            &["/bin/sh", "-c", "sleep 300 & sleep 300 & printf ok; wait"],
            &[PATH],
        )
        .expect("pid do líder") as libc::pid_t;
    let ring = client.attach(id);
    client.read_until(ring, "ok");
    let group = unsafe { libc::getpgid(pid) };
    assert!(group > 0);
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::killpg(group, 0) } == 0 {
        assert!(Instant::now() < deadline, "o grupo {group} continua vivo");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// D5, fatia 2: um shell com controle de job (`set -m`) põe o `sleep` de
/// fundo num grupo próprio, fora do `killpg` do líder. Devolve o pid do job.
fn shell_with_background_job(client: &mut Client, id: Uuid, then: &str, sweep: Sweep) -> i32 {
    let script = format!("set -m; sleep 300 & printf 'job:%s:fim\\n' $!; {then}");
    client.spawn_sweeping(id, &["/bin/sh", "-c", &script], &[PATH], sweep);
    let ring = client.attach(id);
    let seen = client.read_until(ring, ":fim");
    let text = String::from_utf8_lossy(&seen).into_owned();
    let pid: i32 = text
        .split("job:")
        .nth(1)
        .and_then(|rest| rest.split(':').next())
        .and_then(|pid| pid.trim().parse().ok())
        .expect("pid do job");
    pid
}

/// O job, com o início do processo: o pid sozinho pode voltar para outro
/// processo da suíte rodando em paralelo.
struct Job(i32, Option<u64>);

impl Job {
    fn of(pid: i32) -> Self {
        Job(pid, crate::repo::process_start_time(pid as u32))
    }
    fn alive(&self) -> bool {
        let now = crate::repo::process_start_time(self.0 as u32);
        let exists = unsafe { libc::kill(self.0, 0) } == 0;
        exists && now.is_some() && now == self.1
    }
    fn wait_dead(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !self.alive() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.alive() {
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }
}

#[test]
fn kill_sweeps_every_group_of_the_session_when_asked() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    let job = Job::of(shell_with_background_job(
        &mut client,
        id,
        "wait",
        Sweep::OnKill,
    ));
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    assert!(job.wait_dead(), "o job de fundo sobreviveu ao kill");
}

#[test]
fn without_sweep_the_kill_stays_on_the_leader_group() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    let job = Job::of(shell_with_background_job(
        &mut client,
        id,
        "wait",
        Sweep::Never,
    ));
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    // O `Ok` do kill só vem depois do `killpg` e da colheita do líder. Não
    // esperar o `Exit`: no Linux o job que sobrevive segura o slave e o EOF
    // não chega.
    loop {
        match client.next() {
            Reply::Ok { seq: done, .. } if done == seq => break,
            Reply::Output { .. } | Reply::Ok { .. } | Reply::Exit { .. } => {}
            other => panic!("esperava o ok do kill: {other:?}"),
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(job.alive(), "a grade mudou de comportamento");
}

#[test]
fn the_leader_exit_sweeps_the_session_only_when_asked() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());

    let swept = Uuid::new_v4();
    let gone = Job::of(shell_with_background_job(
        &mut client,
        swept,
        "exit 0",
        Sweep::OnKillAndExit,
    ));
    assert!(gone.wait_dead(), "o job sobreviveu ao exit do nó Terminal");
    assert_eq!(client.exit_code(), Some(0));

    // Nó Processo: o `nohup … &` que sobrevive ao script é o esperado.
    let kept = Uuid::new_v4();
    let stays = Job::of(shell_with_background_job(
        &mut client,
        kept,
        "exit 0",
        Sweep::OnKill,
    ));
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        stays.alive(),
        "o exit varreu uma sessão que só varre no kill"
    );
}

/// O nó Processo cujo script sai e deixa um job de fundo (gate da D5 fatia 2):
/// o `exit` não varre, mas o ■/Fechar depois tem de varrer — como no app, o
/// líder segue zumbi até o kill e o SID continua dele.
#[test]
fn a_kill_after_the_natural_exit_still_sweeps_the_session() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    let script =
        "set -m; nohup sleep 300 >/dev/null 2>&1 </dev/null & printf 'job:%s:fim\\n' $!; exit 0";
    client.spawn_sweeping(id, &["/bin/sh", "-c", script], &[PATH], Sweep::OnKill);
    let ring = client.attach(id);
    let seen = client.read_until(ring, ":fim");
    let text = String::from_utf8_lossy(&seen).into_owned();
    let job = Job::of(
        text.split("job:")
            .nth(1)
            .and_then(|rest| rest.split(':').next())
            .and_then(|pid| pid.trim().parse().ok())
            .expect("pid do job"),
    );
    assert_eq!(client.exit_code(), Some(0), "o código da saída chega");
    assert!(job.alive(), "o exit do nó Processo não varre");
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    assert!(matches!(client.next(), Reply::Ok { .. }));
    assert!(job.wait_dead(), "o job sobreviveu ao kill depois da saída");
}

#[test]
fn killing_a_pty_whose_process_already_exited_signals_nobody() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(id, &["/bin/sh", "-c", "exit 3"], &[PATH]);
    // Saiu antes do `attach`: o código vem no `Attached` e não há `Exit`.
    let seq = client.seq();
    client.send(
        Request::Attach {
            seq,
            id,
            relay: false,
        },
        vec![],
    );
    let code = match client.next() {
        Reply::Attached {
            exited: Some(code), ..
        } => code,
        Reply::Attached { exited: None, .. } => client.exit_code(),
        other => panic!("attach: {other:?}"),
    };
    assert_eq!(code, Some(3));
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    assert!(matches!(client.next(), Reply::Ok { .. }));
}

#[test]
fn the_process_gets_exactly_the_env_the_app_sent() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(id, &["/usr/bin/env"], &[("TYBA_TESTE", "sim")]);
    let ring = client.attach(id);
    let seen = client.read_until(ring, "TYBA_TESTE=sim");
    let text = String::from_utf8_lossy(&seen);
    assert!(!text.contains("HOME="), "env do daemon vazou: {text}");
    assert!(!text.contains("PATH="), "env do daemon vazou: {text}");
}

#[test]
fn a_client_of_another_protocol_version_is_refused() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::raw(&dir.socket());
    client.send(
        Request::Hello {
            v: PROTOCOL_VERSION + 1,
        },
        vec![],
    );
    assert!(matches!(client.next(), Reply::Error { .. }));
    assert!(client.frame().is_none());
}

#[test]
fn nothing_is_served_before_the_hello() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::raw(&dir.socket());
    client.send(Request::List { seq: 1 }, vec![]);
    assert!(matches!(client.next(), Reply::Error { .. }));
    assert!(client.frame().is_none());
}

#[test]
fn the_same_id_cannot_be_spawned_twice() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(id, &["/bin/sh", "-c", "sleep 30"], &[PATH]);
    let seq = client.seq();
    client.send(
        Request::Spawn {
            label: None,
            seq,
            id,
            argv: vec!["/bin/sh".into()],
            env: vec![],
            cwd: None,
            cols: 80,
            rows: 24,
            meta: None,
            sweep: Sweep::Never,
            relay: false,
        },
        vec![],
    );
    assert!(matches!(client.next(), Reply::SpawnAborted { .. }));
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
}

// ============================== cliente (D2) ==============================

use super::client::DaemonClient;
use portable_pty::{CommandBuilder, PtySize};

const SIZE: PtySize = PtySize {
    rows: 24,
    cols: 80,
    pixel_width: 0,
    pixel_height: 0,
};

fn sh(script: &str) -> CommandBuilder {
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.arg("-c");
    cmd.arg(script);
    cmd.env_clear();
    cmd.env(PATH.0, PATH.1);
    cmd
}

/// Lê do `Read` do master até `needle` aparecer (numa thread, com teto).
fn read_until(reader: Box<dyn std::io::Read + Send>, needle: &'static str) -> String {
    read_until_and(reader, needle, false)
}

/// O [`read_until`] para quem confere o código de saída depois: a thread
/// segue lendo até o fim da saída em vez de largar o leitor. Largado, o
/// próximo `Output` não tem a quem ir, o cliente fecha a conexão do PTY sem
/// esperar o `Exit` e o `wait` devolve 1 no lugar do código. No Linux o
/// master às vezes entrega a linha em duas leituras (o texto e depois o
/// `\r\n`), e a segunda é esse `Output`.
fn read_until_and_drain(reader: Box<dyn std::io::Read + Send>, needle: &'static str) -> String {
    read_until_and(reader, needle, true)
}

fn read_until_and(
    reader: Box<dyn std::io::Read + Send>,
    needle: &'static str,
    drain: bool,
) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
            if String::from_utf8_lossy(&seen).contains(needle) {
                break;
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&seen).into_owned());
        while drain && matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("sem {needle:?} a tempo"))
}

#[test]
fn the_client_runs_a_shell_command_end_to_end_through_the_daemon() {
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    let id = Uuid::new_v4();
    let (master, mut child) = client
        .spawn(
            id,
            &sh("printf 'pronto\\n'; read x; printf 'eco:%s\\n' \"$x\"; exit 5"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    assert!(child.process_id().is_some());
    let reader = master.try_clone_reader().unwrap();
    assert!(
        master.try_clone_reader().is_err(),
        "a saída tem um leitor só"
    );
    let mut writer = master.take_writer().unwrap();
    assert!(master.take_writer().is_err(), "a entrada é tomada uma vez");

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut all = String::new();
        let _ = reader.read_to_string(&mut all);
        let _ = tx.send(all);
    });
    std::thread::sleep(Duration::from_millis(200));
    writer.write_all(b"abc\n").unwrap();
    let all = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("EOF depois do exit");
    assert!(all.contains("pronto"), "{all:?}");
    assert!(all.contains("eco:abc"), "{all:?}");
    assert_eq!(child.wait().unwrap().exit_code(), 5);
    assert_eq!(child.try_wait().unwrap().unwrap().exit_code(), 5);
}

#[test]
fn the_client_asks_the_daemon_for_the_foreground_group_and_the_echo() {
    use super::client::DaemonMaster;
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    let id = Uuid::new_v4();
    let (master, mut child) = client
        .spawn(
            id,
            &sh("printf 'ok\\n'; read x; stty -echo; printf 'mudo\\n'; sleep 30"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let leader = child.process_id().unwrap() as libc::pid_t;
    let reader = master.try_clone_reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut buf = [0u8; 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let wait_for = |needle: &str| {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !String::from_utf8_lossy(&seen).contains(needle) {
            let left = deadline.saturating_duration_since(Instant::now());
            seen.extend(rx.recv_timeout(left).expect("saída a tempo"));
        }
    };
    wait_for("ok");
    let remote = (&*master as &dyn portable_pty::MasterPty)
        .downcast_ref::<DaemonMaster>()
        .unwrap();
    assert_eq!(master.process_group_leader(), Some(leader));
    assert_eq!(remote.line_echo(), Some(true));
    assert!(master.as_raw_fd().is_none(), "o fd mora no daemon");

    master
        .resize(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    assert_eq!(master.get_size().unwrap().cols, 100);

    let mut writer = master.take_writer().unwrap();
    writer.write_all(b"x\n").unwrap();
    wait_for("mudo");
    assert_eq!(remote.line_echo(), Some(false));

    let group = unsafe { libc::getpgid(leader) };
    child.kill().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::killpg(group, 0) } == 0 {
        assert!(Instant::now() < deadline, "o grupo {group} continua vivo");
        std::thread::sleep(Duration::from_millis(50));
    }
    child.wait().unwrap();
}

#[test]
fn output_written_before_the_attach_comes_back_from_the_ring() {
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    // Sai na hora: o `attach` do cliente chega depois do fim, e o anel é
    // tudo que há.
    let (master, mut child) = client
        .spawn(
            Uuid::new_v4(),
            &sh("printf 'cedo\\n'"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let seen = read_until_and_drain(master.try_clone_reader().unwrap(), "cedo");
    assert!(seen.contains("cedo"));
    assert_eq!(child.wait().unwrap().exit_code(), 0);
}

#[test]
fn the_client_refuses_a_daemon_of_another_version() {
    let dir = Dir::new();
    let published = publish(&dir.socket()).unwrap();
    // Um "daemon" que responde ao hello com recusa, como o de outra versão.
    std::thread::spawn(move || {
        let (stream, _) = published.listener.accept().unwrap();
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let _ = read_frame::<Request>(&mut input);
        let mut out = stream;
        write_frame(
            &mut out,
            &Frame::new(Reply::Error {
                seq: 0,
                message: "protocolo do daemon é a versão 99".into(),
            }),
        )
        .unwrap();
    });
    let err = DaemonClient::connect(&dir.socket()).unwrap_err();
    assert!(err.contains("versão 99"), "{err}");
}

#[test]
fn a_write_to_a_pty_that_does_not_read_never_blocks_the_others() {
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    // `stty -icanon` e ninguém lendo: o buffer de entrada do tty enche e a
    // escrita no master trava — na thread de entrada daquele PTY só.
    let (stuck, mut stuck_child) = client
        .spawn(
            Uuid::new_v4(),
            &sh("stty -icanon -echo; printf 'parado\\n'; sleep 30"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let stuck_reader = stuck.try_clone_reader().unwrap();
    read_until(stuck_reader, "parado");
    let mut writer = stuck.take_writer().unwrap();
    let chunk = vec![b'a'; 64 * 1024];
    for _ in 0..8 {
        if writer.write_all(&chunk).is_err() {
            break;
        }
    }

    let (other, mut other_child) = client
        .spawn(
            Uuid::new_v4(),
            &sh("read x; printf 'livre:%s\\n' \"$x\""),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let reader = other.try_clone_reader().unwrap();
    other.take_writer().unwrap().write_all(b"sim\n").unwrap();
    assert!(read_until(reader, "livre:sim").contains("livre:sim"));
    other_child.wait().unwrap();
    stuck_child.kill().unwrap();
}

#[test]
fn a_flooding_tab_neither_stops_nor_loses_the_other_tabs_output() {
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    // Bem mais que todas as filas do caminho juntas (daemon, socket, app).
    const FLOOD: usize = 24 * 1024 * 1024;
    let (flood, mut flood_child) = client
        .spawn(
            Uuid::new_v4(),
            &sh(&format!("head -c {FLOOD} /dev/zero | tr '\\0' a")),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let (calm, mut calm_child) = client
        .spawn(
            Uuid::new_v4(),
            &sh("printf 'um\\n'; sleep 0.3; printf 'dois\\n'"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();

    // Ninguém lê a enchente, e a outra aba segue inteira até o `Exit`.
    let calm_out = read_until_and_drain(calm.try_clone_reader().unwrap(), "dois");
    assert!(calm_out.contains("um"), "{calm_out:?}");
    assert_eq!(calm_child.wait().unwrap().exit_code(), 0);

    // A enchente esperou em vez de encher a memória: o processo ainda não
    // conseguiu terminar de escrever.
    assert!(flood_child.try_wait().unwrap().is_none());

    // Lida agora, chega inteira, e o `Exit` vem.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut reader = flood.try_clone_reader().unwrap();
    std::thread::spawn(move || {
        let mut count = 0usize;
        let mut buf = [0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => count += buf[..n].iter().filter(|b| **b == b'a').count(),
            }
        }
        let _ = tx.send(count);
    });
    let count = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("a enchente chega ao fim");
    assert_eq!(count, FLOOD);
    assert_eq!(flood_child.wait().unwrap().exit_code(), 0);
}

#[test]
fn a_second_spawn_on_a_live_id_is_uncertain_not_refused() {
    use super::client::Failure;
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    let id = Uuid::new_v4();
    let (_master, mut child) = client
        .spawn(id, &sh("sleep 30"), SIZE, Sweep::Never, None)
        .unwrap();
    // O daemon segura um processo neste id: o app não pode subir no lugar.
    assert!(matches!(
        client.spawn(id, &sh("true"), SIZE, Sweep::Never, None),
        Err(Failure::Uncertain(_))
    ));
    child.kill().unwrap();
}

/// D6 fatia 2: a conexão de controle cai com o daemon vivo. O próximo
/// pedido reabre a conexão no mesmo daemon: a aba ainda escreve e ainda
/// morre pelo daemon, em vez de o PTY ficar órfão lá.
#[test]
fn a_dropped_control_connection_is_reopened_on_the_same_daemon() {
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    let id = Uuid::new_v4();
    let (master, mut child) = client
        .spawn(
            id,
            &sh("read x; printf 'ainda:%s\\n' \"$x\"; sleep 30"),
            SIZE,
            Sweep::Never,
            None,
        )
        .unwrap();
    let reader = master.try_clone_reader().unwrap();
    let mut writer = master.take_writer().unwrap();

    client.break_control();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !client.is_closed() {
        assert!(Instant::now() < deadline, "a conexão não caiu");
        std::thread::sleep(Duration::from_millis(10));
    }

    writer
        .write_all(b"aqui\n")
        .expect("escreve depois da queda");
    assert!(read_until(reader, "ainda:aqui").contains("ainda:aqui"));
    child.kill().expect("mata pelo daemon depois da queda");
    let mut table = Client::connect(&dir.socket());
    let seq = table.seq();
    table.send(Request::List { seq }, vec![]);
    match table.next() {
        Reply::Ptys { ptys, .. } => assert!(ptys.is_empty(), "sobrou órfão: {ptys:?}"),
        other => panic!("list: {other:?}"),
    }
}

#[test]
fn a_command_that_does_not_exist_is_a_clean_refusal() {
    use super::client::Failure;
    let dir = Dir::new();
    let _server = start(&dir);
    let client = DaemonClient::connect(&dir.socket()).unwrap();
    let mut cmd = CommandBuilder::new("/nao/existe/tyba");
    cmd.env_clear();
    assert!(matches!(
        client.spawn(Uuid::new_v4(), &cmd, SIZE, Sweep::Never, None),
        Err(Failure::Refused(_))
    ));
}

#[test]
fn the_open_files_limit_goes_up_and_never_down() {
    let mut before = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut before) },
        0
    );
    let now = super::raise_open_files_limit().expect("sobe o limite");
    assert!(now >= before.rlim_cur);
    assert!(now <= before.rlim_max);
    assert!(now >= before.rlim_max.min(super::MAX_OPEN_FILES));
}

// ============================== D4: ⌘Q desliga ==============================

/// `attach` cru devolvendo também o `seen`.
fn attach_seen(client: &mut Client, id: Uuid) -> (u64, Vec<u8>) {
    let seq = client.seq();
    client.send(
        Request::Attach {
            seq,
            id,
            relay: false,
        },
        vec![],
    );
    match client.frame().expect("attach respondido") {
        Frame {
            header: Reply::Attached { seen, .. },
            body,
        } => (seen, body),
        other => panic!("attach: {:?}", other.header),
    }
}

/// O PTY já saiu (a leitura fechou), pelo `List`.
fn exited(client: &mut Client, id: Uuid) -> bool {
    let seq = client.seq();
    client.send(Request::List { seq }, vec![]);
    match client.next() {
        Reply::Ptys { ptys, .. } => ptys
            .iter()
            .find(|p| p.id == id)
            .expect("listado")
            .exited
            .is_some(),
        other => panic!("list: {other:?}"),
    }
}

#[test]
fn what_went_to_a_detached_app_comes_back_marked_as_seen() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    {
        let mut first = Client::connect(&dir.socket());
        first.spawn(
            id,
            &["/bin/sh", "-c", "printf um; read x; printf dois"],
            &[PATH],
        );
        let (seen, ring) = attach_seen(&mut first, id);
        assert_eq!(seen, 0, "ninguém viu nada ainda");
        first.read_until(ring, "um");
        let seq = first.seq();
        first.send(
            Request::Detach {
                seq,
                id,
                processed: None,
            },
            vec![],
        );
        loop {
            match first.next() {
                Reply::Ok { seq: s } if s == seq => break,
                Reply::Output { .. } => {}
                other => panic!("detach: {other:?}"),
            }
        }
        // Com o app "fechado", o processo segue e escreve.
        let seq = first.seq();
        first.send(Request::Write { seq, id }, b"\n".to_vec());
        assert!(matches!(first.next(), Reply::Ok { .. }));
    }
    // Espera o processo acabar pelo `list`, sem se ligar: um `attach` de
    // sondagem seguido de `Detach` marcaria como visto o "dois" que chegasse
    // no meio (era a instabilidade deste teste). Saído, a leitura já fechou
    // e o anel tem tudo.
    let mut second = Client::connect(&dir.socket());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !exited(&mut second, id) {
        assert!(Instant::now() < deadline, "o processo não saiu");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (seen, ring) = attach_seen(&mut second, id);
    let (old, new) = ring.split_at(seen as usize);
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    assert!(old.ends_with("um"), "visto: {old:?}");
    assert!(new.contains("dois") && !new.contains("um"), "novo: {new:?}");
    let seq = second.seq();
    second.send(Request::Kill { seq, id }, vec![]);
}

/// Liga, recebe `um` e `dois`, e devolve a posição absoluta logo depois de
/// `um` no que recebeu (pelo `start` do `Attached`).
fn received_um_dois(first: &mut Client, id: Uuid) -> u64 {
    first.spawn(
        id,
        &["/bin/sh", "-c", "printf um; read x; printf dois; sleep 30"],
        &[PATH],
    );
    let seq = first.seq();
    first.send(
        Request::Attach {
            seq,
            id,
            relay: false,
        },
        vec![],
    );
    let (start, ring) = match first.frame().expect("attach respondido") {
        Frame {
            header: Reply::Attached { start, .. },
            body,
        } => (start.expect("o daemon diz o começo do anel"), body),
        other => panic!("attach: {:?}", other.header),
    };
    let got = first.read_until(ring, "um");
    let seq = first.seq();
    first.send(Request::Write { seq, id }, b"\n".to_vec());
    let got = first.read_until(got, "dois");
    let um = String::from_utf8_lossy(&got).find("um").expect("um") + 2;
    start + um as u64
}

/// Decisão do dono (2026-12-02): o `Detach` do ⌘Q diz até onde o app
/// processou; o que foi para a fila dele depois disso volta como não visto.
#[test]
fn a_detach_with_processed_leaves_the_rest_unseen() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    let mut first = Client::connect(&dir.socket());
    let processed = received_um_dois(&mut first, id);
    let seq = first.seq();
    first.send(
        Request::Detach {
            seq,
            id,
            processed: Some(processed),
        },
        vec![],
    );
    while !matches!(first.next(), Reply::Ok { seq: s } if s == seq) {}
    drop(first);

    let mut second = Client::connect(&dir.socket());
    let (seen, ring) = attach_seen(&mut second, id);
    let (old, new) = ring.split_at(seen as usize);
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    assert!(old.ends_with("um"), "visto: {old:?}");
    assert!(new.contains("dois") && !new.contains("um"), "novo: {new:?}");
    let seq = second.seq();
    second.send(Request::Kill { seq, id }, vec![]);
}

/// Na queda do app (sem `Detach`), tudo o que entrou na fila segue contando
/// como visto: o religar nunca repete bloco nem aviso.
#[test]
fn a_dropped_connection_still_counts_the_queue_as_seen() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    let mut first = Client::connect(&dir.socket());
    received_um_dois(&mut first, id);
    drop(first);

    let mut second = Client::connect(&dir.socket());
    let deadline = Instant::now() + Duration::from_secs(30);
    while attached(&mut second, id) {
        assert!(Instant::now() < deadline, "a queda não chegou ao daemon");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A lista diz "desligado" assim que o assinante sai, e o visto entra
    // logo depois, fora do lock (`unsubscribe` no host do daemon): no CI
    // carregado o `attach` caía entre os dois e via 0. Então espera o
    // visto, religando com `Detach` de `processed` 0, que nunca o avança.
    let seen = loop {
        let (seen, ring) = attach_seen(&mut second, id);
        let seen = String::from_utf8_lossy(&ring[..seen as usize]).into_owned();
        if seen.ends_with("dois") || Instant::now() >= deadline {
            break seen;
        }
        let seq = second.seq();
        second.send(
            Request::Detach {
                seq,
                id,
                processed: Some(0),
            },
            vec![],
        );
        while !matches!(second.next(), Reply::Ok { seq: s } if s == seq) {}
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(seen.ends_with("dois"), "visto: {seen:?}");
    let seq = second.seq();
    second.send(Request::Kill { seq, id }, vec![]);
}

#[test]
fn the_client_detaches_without_killing_and_another_app_reattaches_the_same_id() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    let pid = {
        let app = DaemonClient::connect(&dir.socket()).unwrap();
        let (master, mut child) = app
            .spawn(
                id,
                &sh("printf 'antes\\n'; read x; printf 'depois:%s\\n' \"$x\"; sleep 30"),
                SIZE,
                Sweep::Never,
                None,
            )
            .unwrap();
        let reader = master.try_clone_reader().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = reader;
            let mut all = String::new();
            let _ = reader.read_to_string(&mut all);
            let _ = tx.send(all);
        });
        std::thread::sleep(Duration::from_millis(300));
        let remote: &dyn portable_pty::MasterPty = &*master;
        remote
            .downcast_ref::<super::client::DaemonMaster>()
            .expect("master do daemon")
            .detach(None, std::time::Instant::now() + Duration::from_secs(5))
            .unwrap();
        let all = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("o detach fecha a saída");
        assert!(all.contains("antes"), "{all:?}");
        assert!(
            child.try_wait().unwrap().is_none(),
            "detach não é saída do processo"
        );
        child.process_id().unwrap()
    };
    assert_eq!(
        unsafe { libc::kill(pid as libc::pid_t, 0) },
        0,
        "o processo segue vivo"
    );

    let next = DaemonClient::connect(&dir.socket()).unwrap();
    let info = next
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == id)
        .expect("o daemon ainda segura o PTY");
    assert_eq!(info.exited, None);
    let back = next.reattach(&info).unwrap();
    let (master, mut child) = back.pair;
    assert_eq!(child.process_id(), Some(pid), "o mesmo processo");
    assert!(back.ring > 0 && back.seen <= back.ring);
    let reader = master.try_clone_reader().unwrap();
    master.take_writer().unwrap().write_all(b"sim\n").unwrap();
    let all = read_until(reader, "depois:sim");
    assert!(all.starts_with("antes"), "a tela volta pelo anel: {all:?}");
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().exit_code(), 1);
}

// ============================== D5 ==============================

#[test]
fn the_pane_token_stays_in_the_daemon_and_comes_back_to_the_next_app() {
    let dir = Dir::new();
    let _server = start(&dir);
    let id = Uuid::new_v4();
    let quiet = Uuid::new_v4();
    // Token sintético: o formato do de verdade (2 × UUID simples), sem valor.
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    {
        let app = DaemonClient::connect(&dir.socket()).unwrap();
        let mut cmd = sh("sleep 30");
        cmd.env("TYBA_PANE_TOKEN", &token);
        let _pair = app.spawn(id, &cmd, SIZE, Sweep::Never, None).unwrap();
        let _other = app
            .spawn(quiet, &sh("sleep 30"), SIZE, Sweep::Never, None)
            .unwrap();
    }

    let next = DaemonClient::connect(&dir.socket()).unwrap();
    let ptys = next.list().unwrap();
    let meta = |id: Uuid| ptys.iter().find(|p| p.id == id).unwrap().meta.clone();
    assert_eq!(meta(id), Some(super::protocol::Opaque(token.clone())));
    assert_eq!(meta(quiet), None, "pane sem token não ganha um");
    assert!(
        !format!("{ptys:?}").contains(&token),
        "o token nunca sai num Debug (log)"
    );
    let mut raw = Client::connect(&dir.socket());
    for id in [id, quiet] {
        let seq = raw.seq();
        raw.send(Request::Kill { seq, id }, vec![]);
        assert!(matches!(raw.next(), Reply::Ok { .. }));
    }
}

/// O `meta` é opcional no fio: um `Spawn` sem ele (o cabeçalho de um app que
/// não guarda nada) vira `None`. Não é compatibilidade com a v3 — o `hello`
/// recusa versão diferente.
#[test]
fn a_spawn_without_meta_reads_as_none() {
    let header = br#"{"op":"spawn","seq":1,"id":"00000000-0000-0000-0000-000000000001","argv":["/bin/sh"],"env":[],"cwd":null,"cols":80,"rows":24}"#;
    let request: Request = serde_json::from_slice(header).unwrap();
    assert!(matches!(request, Request::Spawn { meta: None, .. }));
}

// ============================== R2, decisão 13 ==============================

/// O nome da aba fica no daemon e volta na lista de outro app; fora do
/// formato (controle, longo demais, vazio), o daemon descarta e a sessão
/// nasce do mesmo jeito.
#[test]
fn the_tab_label_comes_back_in_the_list_and_a_bad_one_is_dropped() {
    let dir = Dir::new();
    let _server = start(&dir);
    let cases = [
        (Some("build · api"), Some("build · api")),
        (None, None),
        (Some("tab\x1b]0;x\x07"), None),
        (Some("   "), None),
    ];
    let long = "x".repeat(super::protocol::MAX_LABEL_BYTES + 1);
    let mut ids = Vec::new();
    {
        let app = DaemonClient::connect(&dir.socket()).unwrap();
        for (label, _) in cases {
            let id = Uuid::new_v4();
            let _pair = app
                .spawn(
                    id,
                    &sh("sleep 30"),
                    SIZE,
                    Sweep::Never,
                    label.map(str::to_string),
                )
                .unwrap();
            ids.push(id);
        }
        // Direto no fio, sem o filtro do cliente: o daemon confere também.
        let mut raw = Client::connect(&dir.socket());
        let id = Uuid::new_v4();
        let seq = raw.seq();
        raw.send(
            Request::Spawn {
                seq,
                id,
                argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                env: vec![],
                cwd: None,
                cols: 80,
                rows: 24,
                meta: None,
                sweep: Sweep::Never,
                label: Some(long),
                relay: false,
            },
            vec![],
        );
        assert!(matches!(raw.next(), Reply::Spawned { .. }));
        ids.push(id);
    }

    let next = DaemonClient::connect(&dir.socket()).unwrap();
    let ptys = next.list().unwrap();
    let label = |id: Uuid| ptys.iter().find(|p| p.id == id).unwrap().label.clone();
    for ((_, want), id) in cases.iter().zip(&ids) {
        assert_eq!(label(*id).as_deref(), *want);
    }
    assert_eq!(label(ids[4]), None, "longo demais");
    let mut raw = Client::connect(&dir.socket());
    for id in ids {
        let seq = raw.seq();
        raw.send(Request::Kill { seq, id }, vec![]);
        assert!(matches!(raw.next(), Reply::Ok { .. }));
    }
}

/// v7: o `Label` troca o nome guardado e apaga com `None`; o daemon confere
/// o que recebe direto no fio (bidi, largura zero) como no spawn.
#[test]
fn the_label_request_renames_and_the_daemon_checks_it() {
    let dir = Dir::new();
    let _server = start(&dir);
    let app = DaemonClient::connect(&dir.socket()).unwrap();
    let id = Uuid::new_v4();
    let _pair = app
        .spawn(id, &sh("sleep 30"), SIZE, Sweep::Never, Some("zsh".into()))
        .unwrap();
    let label = || {
        app.list()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap()
            .label
    };
    app.set_label(id, Some("tyba-terminal".into())).unwrap();
    assert_eq!(label().as_deref(), Some("tyba-terminal"));
    let mut raw = Client::connect(&dir.socket());
    for bad in ["api\u{202E}tibrO od", "\u{200B}", "a\u{2028}b"] {
        let seq = raw.seq();
        raw.send(
            Request::Label {
                seq,
                id,
                label: Some(bad.into()),
            },
            vec![],
        );
        assert!(matches!(raw.next(), Reply::Ok { .. }));
        assert_eq!(label(), None, "{bad:?}");
    }
    app.set_label(id, Some("x".into())).unwrap();
    app.set_label(id, None).unwrap();
    assert_eq!(label(), None);
    assert!(app.set_label(Uuid::new_v4(), Some("y".into())).is_err());
    app.kill(id).unwrap();
}

/// Sem `label`, o fio não muda (campo omitido) e o cabeçalho sem ele lê
/// `None`. Só a forma do serde: entre v6 e v7 quem recusa é o `hello`.
#[test]
fn a_missing_label_keeps_the_wire_as_it_was() {
    let header = br#"{"op":"spawn","seq":1,"id":"00000000-0000-0000-0000-000000000001","argv":["/bin/sh"],"env":[],"cwd":null,"cols":80,"rows":24}"#;
    let request: Request = serde_json::from_slice(header).unwrap();
    assert!(matches!(request, Request::Spawn { label: None, .. }));
    assert!(!serde_json::to_string(&request).unwrap().contains("label"));
    let info: super::protocol::PtyInfo = serde_json::from_str(
        r#"{"id":"00000000-0000-0000-0000-000000000001","pid":1,"cols":80,"rows":24,"exited":null}"#,
    )
    .unwrap();
    assert_eq!(info.label, None);
}

// ============================== ciclo de vida (D6) ==============================

/// O daemon de verdade (`serve_until_idle`) numa thread; o `JoinHandle`
/// termina quando ele sai.
fn start_idle_exiting(dir: &Dir, grace: Duration) -> std::thread::JoinHandle<i32> {
    let socket = dir.socket();
    let handle = std::thread::spawn(move || super::serve_until_idle(&socket, grace));
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe(&dir.socket()) != Probe::Serving {
        assert!(Instant::now() < deadline, "o daemon não publicou");
        std::thread::sleep(Duration::from_millis(10));
    }
    handle
}

fn exits_within(handle: &std::thread::JoinHandle<i32>, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Só o `hello` respondido prova que é o daemon novo que serve.
fn hello_ok(socket: &Path) -> bool {
    let Ok(mut out) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = out.set_read_timeout(Some(Duration::from_millis(200)));
    let Ok(read) = out.try_clone() else {
        return false;
    };
    let hello = Frame::new(Request::Hello {
        v: PROTOCOL_VERSION,
    });
    if write_frame(&mut out, &hello).is_err() {
        return false;
    }
    matches!(
        read_frame::<Reply>(&mut BufReader::new(read)),
        Ok(Some(Frame {
            header: Reply::HelloOk { .. },
            ..
        }))
    )
}

#[test]
fn without_ptys_and_clients_the_daemon_exits_and_frees_the_lock() {
    let dir = Dir::new();
    let handle = start_idle_exiting(&dir, Duration::from_millis(200));
    assert!(exits_within(&handle, Duration::from_secs(5)), "não saiu");
    assert_eq!(handle.join().unwrap(), 0);
    // A trava e o socket ficaram livres: o próximo daemon publica no ato.
    assert_eq!(probe_once_closed(&dir.socket()), Probe::Dead);
    let _next = publish_when_free(&dir.socket()).expect("o próximo daemon publica");
}

#[test]
fn a_connected_client_keeps_the_daemon_alive() {
    let dir = Dir::new();
    let handle = start_idle_exiting(&dir, Duration::from_millis(200));
    let client = Client::connect(&dir.socket());
    assert!(
        !exits_within(&handle, Duration::from_millis(800)),
        "saiu com um app ligado"
    );
    drop(client);
    assert!(exits_within(&handle, Duration::from_secs(5)), "não saiu");
}

#[test]
fn a_live_pty_keeps_the_daemon_alive_after_the_app_leaves() {
    let dir = Dir::new();
    let handle = start_idle_exiting(&dir, Duration::from_millis(200));
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(id, &["/bin/sh", "-c", "sleep 30"], &[PATH]);
    drop(client);
    assert!(
        !exits_within(&handle, Duration::from_millis(800)),
        "saiu com um PTY vivo"
    );
    let mut client = Client::connect(&dir.socket());
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    assert!(matches!(client.next(), Reply::Ok { .. }));
    drop(client);
    assert!(exits_within(&handle, Duration::from_secs(5)), "não saiu");
}

#[test]
fn a_new_daemon_waits_for_the_one_leaving_instead_of_giving_up() {
    let dir = Dir::new();
    // Um "daemon" que segura a trava e larga logo depois, como o que sai por
    // ociosidade: o que sobe nesse meio tempo espera e publica.
    let leaving = publish(&dir.socket()).unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(leaving);
    });
    let handle = std::thread::spawn({
        let socket = dir.socket();
        move || super::serve_until_idle(&socket, Duration::from_millis(500))
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut served = false;
    while !handle.is_finished() && Instant::now() < deadline {
        if hello_ok(&dir.socket()) {
            served = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(served, "o daemon novo desistiu em vez de esperar a trava");
    assert!(exits_within(&handle, Duration::from_secs(5)));
}

/// D6 fatia 2: a saída por ociosidade não depende de alguém conectar pelo
/// nome do socket. Com o nome apagado de fora, o daemon sai do mesmo jeito
/// e solta a trava (antes ficava preso no `accept` segurando-a).
#[test]
fn the_daemon_leaves_even_when_its_socket_name_was_removed() {
    let dir = Dir::new();
    let handle = start_idle_exiting(&dir, Duration::from_millis(200));
    std::fs::remove_file(dir.socket()).unwrap();
    assert!(
        exits_within(&handle, Duration::from_secs(5)),
        "preso no accept"
    );
    assert_eq!(handle.join().unwrap(), 0);
    let _next = publish_when_free(&dir.socket()).expect("a trava ficou livre");
}

// ============================== versão anterior (D6) ==============================

/// O daemon de antes do D6 servia em `daemon.sock` (o `Dir::socket` destes
/// testes); o app de agora usa o nome da versão do protocolo e da dele, ao
/// lado.
fn current_socket(dir: &Dir) -> PathBuf {
    let own = super::previous::own_ident().1.unwrap();
    app_socket(dir, &own)
}

/// O socket da versão `app` do TYBA no protocolo atual (D7 (c)).
fn app_socket(dir: &Dir, app: &semver::Version) -> PathBuf {
    dir.0
        .join(super::previous::socket_name(PROTOCOL_VERSION, app))
}

fn alive_pid(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn sessions_left_in_an_older_daemon_are_listed_and_killed_by_it() {
    let dir = Dir::new();
    let _server = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let free = Uuid::new_v4();
    let free_pid = client
        .spawn(free, &["/bin/sh", "-c", "sleep 30"], &[PATH])
        .unwrap() as i32;
    let busy = Uuid::new_v4();
    let busy_pid = client
        .spawn(busy, &["/bin/sh", "-c", "sleep 30"], &[PATH])
        .unwrap() as i32;
    // `busy` segue ligado a um app daquela versão: não é do app novo.
    let mut other_app = Client::connect(&dir.socket());
    other_app.attach(busy);
    drop(client);

    let found = super::previous::find(&current_socket(&dir));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].alive, vec![free]);
    assert_eq!(
        super::previous::alive_ids(&found),
        [free.to_string()].into()
    );

    assert_eq!(super::previous::kill(&found), vec![free]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive_pid(free_pid) {
        assert!(
            Instant::now() < deadline,
            "a sessão da versão anterior não morreu"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(alive_pid(busy_pid), "matou a sessão de outro app");
    let seq = other_app.seq();
    other_app.send(Request::Kill { seq, id: busy }, vec![]);
}

/// Um daemon antigo de mentira, que só entende a versão `v` — como os de
/// verdade, recusa o `hello` de outra dizendo qual fala.
fn fake_old_daemon(
    dir: &Dir,
    v: u32,
    ptys: Vec<super::protocol::PtyInfo>,
) -> Arc<parking_lot::Mutex<Vec<Uuid>>> {
    fake_daemon_at(&dir.socket(), v, 0, ptys)
}

/// [`fake_old_daemon`] em `socket`, dizendo `pid` no `hello`.
fn fake_daemon_at(
    socket: &Path,
    v: u32,
    pid: u32,
    ptys: Vec<super::protocol::PtyInfo>,
) -> Arc<parking_lot::Mutex<Vec<Uuid>>> {
    let published = publish(socket).unwrap();
    let killed: Arc<parking_lot::Mutex<Vec<Uuid>>> = Arc::default();
    let record = Arc::clone(&killed);
    std::thread::spawn(move || {
        let _lock = &published;
        for stream in published.listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            match read_frame::<Request>(&mut input) {
                Ok(Some(Frame {
                    header: Request::Hello { v: asked },
                    ..
                })) if asked == v => {
                    let _ = write_frame(&mut out, &Frame::new(Reply::HelloOk { v, pid }));
                }
                _ => {
                    let message = format!("protocolo do daemon é a versão {v}");
                    let _ = write_frame(&mut out, &Frame::new(Reply::Error { seq: 0, message }));
                    continue;
                }
            }
            while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                let reply = match frame.header {
                    Request::List { seq } => Reply::Ptys {
                        seq,
                        ptys: ptys
                            .iter()
                            .filter(|p| !record.lock().contains(&p.id))
                            .cloned()
                            .collect(),
                    },
                    Request::Kill { seq, id } => {
                        record.lock().push(id);
                        Reply::Ok { seq }
                    }
                    _ => Reply::Error {
                        seq: 0,
                        message: "não entendo".into(),
                    },
                };
                let _ = write_frame(&mut out, &Frame::new(reply));
            }
        }
    });
    killed
}

fn info(id: Uuid, exited: Option<Option<i32>>) -> super::protocol::PtyInfo {
    super::protocol::PtyInfo {
        label: None,
        id,
        pid: None,
        cols: 80,
        rows: 24,
        exited,
        meta: None,
        sweep: Sweep::Never,
        attached: false,
    }
}

#[test]
fn an_older_daemon_is_spoken_to_in_its_own_version() {
    let dir = Dir::new();
    let (live, gone) = (Uuid::new_v4(), Uuid::new_v4());
    let killed = fake_old_daemon(&dir, 3, vec![info(live, None), info(gone, Some(Some(0)))]);

    // Sem outra instância do TYBA: a v3 não diz quem está ligado, e só
    // sem outro app rodando "ligado" deixa de ser "não sei".
    let found = super::previous::find_with(&current_socket(&dir), &|| false, &|_| {}, 0);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].alive, vec![live], "a que já saiu não conta");
    // As duas saem da tabela; só a viva conta como encerrada.
    assert_eq!(super::previous::kill(&found), vec![live]);
    let mut killed = killed.lock().clone();
    killed.sort();
    let mut want = vec![live, gone];
    want.sort();
    assert_eq!(killed, want);
}

/// PTY que saiu e segue na tabela conta como PTY: o daemon não sai com ele
/// lá (a sessão do Orbit que saiu com o app fechado é religada no boot). Sai
/// depois que o app o esquece com `Kill`.
#[test]
fn an_exited_pty_still_in_the_table_keeps_the_daemon_alive() {
    let dir = Dir::new();
    let handle = start_idle_exiting(&dir, Duration::from_millis(200));
    let mut client = Client::connect(&dir.socket());
    let id = Uuid::new_v4();
    client.spawn(id, &["/bin/sh", "-c", "exit 3"], &[PATH]);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seq = client.seq();
        client.send(Request::List { seq }, vec![]);
        let Reply::Ptys { ptys, .. } = client.next() else {
            panic!("list");
        };
        if ptys.iter().any(|p| p.id == id && p.exited.is_some()) {
            break;
        }
        assert!(Instant::now() < deadline, "o processo não saiu");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(client);
    assert!(
        !exits_within(&handle, Duration::from_millis(800)),
        "saiu com uma entrada que saiu na tabela"
    );
    let mut client = Client::connect(&dir.socket());
    let seq = client.seq();
    client.send(Request::Kill { seq, id }, vec![]);
    assert!(matches!(client.next(), Reply::Ok { .. }));
    drop(client);
    assert!(exits_within(&handle, Duration::from_secs(5)), "não saiu");
}

/// Gate do #489: daemon v<6 não diz se um app está ligado. Com outra
/// instância do TYBA rodando, nada dele é oferecido (nem morre): as vivas
/// ficam de fora, como as de outra instância.
#[test]
fn an_older_daemon_without_attached_is_not_offered_while_another_tyba_runs() {
    let dir = Dir::new();
    let live = Uuid::new_v4();
    let killed = fake_old_daemon(&dir, 3, vec![info(live, None)]);
    let found = super::previous::find_with(&current_socket(&dir), &|| true, &|_| {}, 0);
    assert_eq!(found.len(), 1);
    assert!(found[0].alive.is_empty());
    assert_eq!(found[0].held, vec![live]);
    assert!(super::previous::kill(&found).is_empty());
    assert!(killed.lock().is_empty(), "matou o que não sabe de quem é");
}

/// Gate do #489: daemon de versão mais nova não é "anterior": nada é
/// oferecido, e as sessões vivas dele ficam de fora (o Orbit não as dá por
/// mortas).
#[test]
fn a_newer_daemon_is_never_offered() {
    let dir = Dir::new();
    let live = Uuid::new_v4();
    let newer = PROTOCOL_VERSION + 1;
    let own = super::previous::own_ident().1.unwrap();
    let socket = dir.0.join(super::previous::socket_name(newer, &own));
    let killed = fake_daemon_at(&socket, newer, 0, vec![info(live, None)]);
    let found = super::previous::find_with(&current_socket(&dir), &|| false, &|_| {}, 0);
    assert_eq!(found.len(), 1);
    assert!(found[0].alive.is_empty());
    assert_eq!(found[0].held, vec![live]);
    assert!(super::previous::kill(&found).is_empty());
    assert!(killed.lock().is_empty());
}

/// Gate do #489: o daemon de antes do D6 (não sai sozinho) sem nenhuma
/// sessão viva nem ligada sai já na procura: as entradas que saíram deixam
/// a tabela e ele recebe o SIGTERM — o pid que ele disse é o do peer.
#[test]
fn an_empty_legacy_daemon_is_terminated() {
    let dir = Dir::new();
    let gone = Uuid::new_v4();
    let killed = fake_daemon_at(
        &dir.socket(),
        6,
        std::process::id(),
        vec![info(gone, Some(Some(0)))],
    );
    let signaled = std::sync::Mutex::new(Vec::new());
    // `own` 0: neste teste o daemon de mentira mora no próprio processo.
    let found = super::previous::find_with(
        &current_socket(&dir),
        &|| false,
        &|pid| signaled.lock().unwrap().push(pid),
        0,
    );
    assert!(found.is_empty(), "nada a mostrar");
    assert_eq!(*killed.lock(), vec![gone]);
    assert_eq!(*signaled.lock().unwrap(), vec![std::process::id()]);
}

/// Gate do #489: o "Encerrar" da aba só dá a aba por morta quando a sessão
/// morreu de fato — agora ou antes. Ligada a um app daquela versão, ou com o
/// daemon sem responder, é erro: a sessão pode seguir viva.
#[test]
fn ending_one_tab_tells_dead_from_could_not_kill() {
    let dir = Dir::new();
    let (server, _host) = start(&dir);
    let mut client = Client::connect(&dir.socket());
    let spawn = |client: &mut Client| {
        let id = Uuid::new_v4();
        let pid = client
            .spawn(id, &["/bin/sh", "-c", "sleep 30"], &[PATH])
            .unwrap() as i32;
        (id, pid)
    };
    let (live, live_pid) = spawn(&mut client);
    let (gone, _) = spawn(&mut client);
    let (busy, busy_pid) = spawn(&mut client);
    let (stuck, stuck_pid) = spawn(&mut client);
    let found = super::previous::find(&current_socket(&dir));

    // Viva e livre: morre, Ok.
    super::previous::kill_one(&found, live).expect("matou");
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive_pid(live_pid) {
        assert!(Instant::now() < deadline, "não morreu");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Já tinha saído da tabela: Ok (morreu antes).
    let seq = client.seq();
    client.send(Request::Kill { seq, id: gone }, vec![]);
    assert!(matches!(client.next(), Reply::Ok { .. }));
    super::previous::kill_one(&found, gone).expect("já morta conta como morta");

    // Um app daquela versão ligou nela depois da procura: erro, segue viva.
    let mut other_app = Client::connect(&dir.socket());
    other_app.attach(busy);
    assert!(super::previous::kill_one(&found, busy).is_err());
    assert!(alive_pid(busy_pid));

    // O daemon parou de responder: erro, segue viva.
    server.stop(&dir.socket());
    std::thread::sleep(Duration::from_millis(100));
    assert!(super::previous::kill_one(&found, stuck).is_err());
    assert!(alive_pid(stuck_pid));

    for pid in [busy_pid, stuck_pid] {
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

// ============================== daemon por versão do app (D7 (c)) ==============================

fn sleeper(client: &mut Client) -> (Uuid, i32) {
    let id = Uuid::new_v4();
    let pid = client
        .spawn(id, &["/bin/sh", "-c", "sleep 30"], &[PATH])
        .unwrap() as i32;
    (id, pid)
}

fn kill_group(pid: i32) {
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
}

/// O app abre o daemon do jeito de verdade ([`super::client::connect_or_start`]):
/// conecta no que serve no nome dele ou sobe um ali. `started` conta as
/// subidas — o `tyba _daemon` aqui é uma thread servindo naquele nome.
fn app_boots(socket: &Path, started: &std::sync::atomic::AtomicUsize) -> Arc<DaemonClient> {
    super::client::connect_or_start_with(socket, || {
        started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let socket = socket.to_path_buf();
        std::thread::spawn(move || super::serve_until_idle(&socket, Duration::from_millis(300)));
        Ok(())
    })
    .expect("o app chegou a um daemon")
}

fn ids(client: &DaemonClient) -> Vec<Uuid> {
    client.list().unwrap().into_iter().map(|p| p.id).collect()
}

/// D7 (c): duas versões do app não dividem daemon. Com o daemon da versão
/// anterior servindo (e um PTY nele), o app novo não o usa: sobe o dele, não
/// vê o PTY de lá, e acha o de antes como "versão anterior".
#[test]
fn two_app_versions_do_not_share_a_daemon() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = Dir::new();
    crate::session::create_private_dir(&dir.0).unwrap();
    let (older, _) = super::previous::other_app_versions();
    let (old_socket, new_socket) = (app_socket(&dir, &older), current_socket(&dir));
    let started = AtomicUsize::new(0);

    let old_app = app_boots(&old_socket, &started);
    assert_eq!(started.load(Ordering::SeqCst), 1);
    let mut raw = Client::connect(&old_socket);
    let (id, pid) = sleeper(&mut raw);
    drop(raw);

    let new_app = app_boots(&new_socket, &started);
    assert_eq!(
        started.load(Ordering::SeqCst),
        2,
        "o app novo usou o daemon da versão anterior em vez de subir o dele"
    );
    assert!(ids(&new_app).is_empty(), "o app novo viu o PTY de lá");
    assert_eq!(
        ids(&old_app),
        vec![id],
        "o daemon de antes segue com o dele"
    );

    let found = super::previous::find_with(&new_socket, &|| false, &|_| {}, 0);
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].alive,
        vec![id],
        "não caiu no aviso da versão anterior"
    );
    kill_group(pid);
}

/// D7 (c): a mesma versão volta ao mesmo daemon (o ⌘Q e a volta, ou dois
/// builds Dev da mesma versão), sem subir outro. O nome de verdade é o da
/// versão do protocolo e da versão deste app.
#[test]
fn the_same_app_version_comes_back_to_its_own_daemon() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let own = super::previous::own_ident().1.unwrap();
    assert_eq!(
        super::resolve_daemon_socket_path()
            .file_name()
            .and_then(|n| n.to_str()),
        Some(super::previous::socket_name(PROTOCOL_VERSION, &own).as_str())
    );
    let dir = Dir::new();
    crate::session::create_private_dir(&dir.0).unwrap();
    let socket = current_socket(&dir);
    let started = AtomicUsize::new(0);

    let before = app_boots(&socket, &started);
    let mut raw = Client::connect(&socket);
    let (id, pid) = sleeper(&mut raw);
    drop(raw);
    drop(before);

    let after = app_boots(&socket, &started);
    assert_eq!(started.load(Ordering::SeqCst), 1, "subiu um segundo daemon");
    assert_eq!(ids(&after), vec![id]);
    kill_group(pid);
}

/// D7 (c): o daemon v6 de hoje (`daemon-v6.sock`, sem a versão do app no
/// nome) é anterior a qualquer versão: o app novo o acha e oferece encerrar
/// as sessões dele.
#[test]
fn todays_v6_daemon_without_an_app_version_is_a_previous_one() {
    let dir = Dir::new();
    let legacy = dir
        .0
        .join(super::previous::unversioned_socket_name(PROTOCOL_VERSION));
    let _old = start_at(&legacy);
    let mut client = Client::connect(&legacy);
    let (free, free_pid) = sleeper(&mut client);
    drop(client);

    let found = super::previous::find_with(&current_socket(&dir), &|| true, &|_| {}, 0);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].alive, vec![free]);
    assert!(found[0].held.is_empty());
    assert_eq!(super::previous::kill(&found), vec![free]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive_pid(free_pid) {
        assert!(Instant::now() < deadline, "a sessão do v6 não morreu");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// D7 (c), segurança do gate do #489: sessão de outra versão com um app
/// ligado nunca é oferecida nem morre — mesmo de uma versão anterior —, e a
/// de uma versão mais nova também não, ligada ou não. As vivas ficam de
/// fora (`held`): o boot não as dá por mortas.
#[test]
fn another_versions_session_with_an_app_attached_is_neither_offered_nor_killed() {
    let dir = Dir::new();
    let (older, newer) = super::previous::other_app_versions();
    let (older, newer) = (app_socket(&dir, &older), app_socket(&dir, &newer));
    let _older = start_at(&older);
    let _newer = start_at(&newer);

    let mut old_app = Client::connect(&older);
    let (busy, busy_pid) = sleeper(&mut old_app);
    old_app.attach(busy);
    let mut new_app = Client::connect(&newer);
    let (fresh, fresh_pid) = sleeper(&mut new_app);
    drop(new_app);

    let found = super::previous::find_with(&current_socket(&dir), &|| false, &|_| {}, 0);
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|p| p.alive.is_empty()), "ofereceu");
    assert_eq!(
        super::previous::held_ids(&found),
        [busy.to_string(), fresh.to_string()].into()
    );
    assert!(super::previous::kill(&found).is_empty());
    assert!(super::previous::kill_one(&found, busy).is_err());
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive_pid(busy_pid), "matou a sessão ligada de outra versão");
    assert!(alive_pid(fresh_pid), "matou a sessão da versão mais nova");
    kill_group(busy_pid);
    kill_group(fresh_pid);
}
