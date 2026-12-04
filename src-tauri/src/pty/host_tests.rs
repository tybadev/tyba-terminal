//! R2 bloco 3: a sessão no daemon de um host SSH dentro do pool. O daemon
//! aqui é real e local, mas falado pelo conector remoto (o modo de um host):
//! pid nenhum chega, e a rede pode travar.

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use uuid::Uuid;

use super::{PtyError, PtyId, PtyPool};
use crate::daemon::client::{Connector, DaemonClient, Dial, Keep, RemoteSpawn};
use crate::session::SessionKind;

struct Daemon {
    dir: std::path::PathBuf,
}

impl Daemon {
    fn start() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tho-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let socket = dir.join("d.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        let server = crate::daemon::server::Server::new(Arc::new(crate::daemon::host::Host::new()));
        std::thread::spawn(move || server.serve(&published.listener));
        Self { dir }
    }

    fn socket(&self) -> std::path::PathBuf {
        self.dir.join("d.sock")
    }

    fn table(&self) -> Vec<crate::daemon::protocol::PtyInfo> {
        DaemonClient::connect(&self.socket())
            .expect("conecta")
            .list()
            .expect("lista")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Uma "ponte" até o daemon com um registro: congelada, as respostas do
/// daemon param no meio do caminho (um `ssh` travado).
struct FreezeDial {
    socket: std::path::PathBuf,
    frozen: Arc<AtomicBool>,
}

fn pump(mut from: UnixStream, mut to: UnixStream, frozen: Option<Arc<AtomicBool>>) {
    use std::io::{Read, Write};
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            while frozen.as_ref().is_some_and(|f| f.load(Ordering::SeqCst)) {
                std::thread::sleep(Duration::from_millis(10));
            }
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
}

impl Dial for FreezeDial {
    fn dial(&self) -> Result<(UnixStream, Keep), String> {
        let daemon = UnixStream::connect(&self.socket).map_err(|e| e.to_string())?;
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        pump(
            theirs.try_clone().unwrap(),
            daemon.try_clone().unwrap(),
            None,
        );
        pump(daemon, theirs, Some(Arc::clone(&self.frozen)));
        Ok((ours, Arc::new(())))
    }
}

fn host_client(daemon: &Daemon) -> (Arc<DaemonClient>, Arc<AtomicBool>) {
    let frozen = Arc::new(AtomicBool::new(false));
    let client = DaemonClient::connect_via(
        Connector::Bridge(Arc::new(FreezeDial {
            socket: daemon.socket(),
            frozen: Arc::clone(&frozen),
        })),
        Duration::from_secs(10),
    )
    .expect("conecta pelo conector remoto");
    assert!(client.is_remote());
    (client, frozen)
}

fn remote_spawn(script: &str) -> RemoteSpawn {
    RemoteSpawn {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: None,
    }
}

fn kind() -> SessionKind {
    SessionKind::Remote {
        host_id: "h1".into(),
    }
}

fn wait_screen(pool: &PtyPool, id: PtyId, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = pool.screen_lines(id, 24).unwrap_or_default().join("\n");
        if lines.contains(what) {
            return;
        }
        assert!(Instant::now() < deadline, "sem {what:?} na tela: {lines:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A aba nasce no daemon do host e o resto do pool funciona sem pid: tela,
/// escrita, tamanho, eco e kill pelo daemon de lá. Nada de pid local.
#[test]
fn a_sessao_de_host_nasce_la_e_vive_sem_pid() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let keep = Arc::new(());
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(Arc::clone(&keep)),
        80,
        24,
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("nasce no host");
    assert_eq!(Arc::strong_count(&keep), 2, "o handle segura o link");
    wait_screen(&pool, id, "pronto");

    pool.write(id, b"eco-do-host\n").expect("escreve");
    wait_screen(&pool, id, "eco-do-host");
    assert_eq!(pool.line_echo(id), Some(true), "o eco vem do daemon de lá");

    pool.resize(id, 101, 33).expect("redimensiona");
    let info = daemon.table().into_iter().find(|p| p.id == id).unwrap();
    assert_eq!((info.cols, info.rows), (101, 33));

    // Pid nenhum: prober, cwd, pausa, `tyba run` e quit não têm o que olhar.
    assert_eq!(pool.leader_pid(id), None);
    assert_eq!(pool.foreground_group(id), None);
    assert_eq!(pool.shell_at_prompt(id), None);
    assert_eq!(
        pool.pause_group(id, true).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(pool.in_daemon(id) && pool.survives_quit(id));

    pool.terminate(id).expect("encerra");
    exit_seen
        .recv_timeout(Duration::from_secs(10))
        .expect("a aba vê a saída");
    // A aba da grade que saiu não fica na tabela de lá: basta não estar viva.
    wait_until("o processo saiu lá", || {
        !daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none())
    });
    pool.kill(id).expect("fecha a aba");
    assert_eq!(Arc::strong_count(&keep), 1, "a aba fechada larga o link");
}

/// `Refused` do daemon do host é a falha da aba: o PTY nunca nasce no app.
#[test]
fn recusa_do_host_nunca_vira_shell_local() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    // Até com o daemon local ligado: a aba de host não cai nele.
    let local = Daemon::start();
    pool.set_daemon(DaemonClient::connect(&local.socket()).unwrap());
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();

    // O link foi largado: o cliente recusa tudo (`Failure::Refused`).
    client.close_control();
    let err = pool
        .spawn_on_host(
            app.handle().clone(),
            id,
            &client,
            remote_spawn("echo nunca"),
            Box::new(()),
            80,
            24,
            &kind(),
            Box::new(|| {}),
        )
        .unwrap_err();
    assert!(matches!(err, PtyError::Spawn(_)), "{err:?}");
    assert!(!pool.is_alive(id), "nenhum PTY no pool");
    assert!(local.table().is_empty(), "nada nasceu no daemon local");

    // E um cliente local não sobe sessão de host.
    let local_client = DaemonClient::connect(&local.socket()).unwrap();
    assert!(pool
        .spawn_on_host(
            app.handle().clone(),
            id,
            &local_client,
            remote_spawn("echo nunca"),
            Box::new(()),
            80,
            24,
            &kind(),
            Box::new(|| {}),
        )
        .is_err());
    assert!(!pool.is_alive(id));
    assert!(local.table().is_empty());
}

/// Gate do #515: um `ssh` travado segura a aba dele, nunca os panes locais
/// — escrever, redimensionar e encerrar na aba de host correm fora do lock
/// `ptys`.
#[test]
fn host_travado_nao_trava_o_pane_local() {
    let daemon = Daemon::start();
    let (client, frozen) = host_client(&daemon);
    let pool = Arc::new(PtyPool::new());
    let app = tauri::test::mock_app();
    let host = PtyId::new_v4();
    pool.spawn_on_host(
        app.handle().clone(),
        host,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(|| {}),
    )
    .unwrap();
    wait_screen(&pool, host, "pronto");

    let local = PtyId::new_v4();
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.args(["-c", "cat"]);
    pool.spawn(
        app.handle().clone(),
        local,
        cmd,
        None,
        None,
        80,
        24,
        &SessionKind::Shell,
        Box::new(|| {}),
    )
    .unwrap();

    frozen.store(true, Ordering::SeqCst);
    let stuck: Vec<_> = [0, 1, 2]
        .into_iter()
        .map(|what| {
            let pool = Arc::clone(&pool);
            std::thread::spawn(move || match what {
                0 => pool.write(host, b"x").map(|_| ()),
                1 => pool.resize(host, 90, 30),
                _ => {
                    let _ = pool.line_echo(host);
                    Ok(())
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        stuck.iter().all(|t| !t.is_finished()),
        "o host está travado"
    );

    let started = Instant::now();
    pool.write(local, b"local\n").unwrap();
    pool.resize(local, 100, 40).unwrap();
    assert!(pool.is_alive(local) && pool.is_alive(host));
    pool.terminate(local).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "o pane local esperou o host: {:?}",
        started.elapsed()
    );

    frozen.store(false, Ordering::SeqCst);
    for t in stuck {
        t.join().unwrap().unwrap();
    }
    pool.kill(host).unwrap();
}
