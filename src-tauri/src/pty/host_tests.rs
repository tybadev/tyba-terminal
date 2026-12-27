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
    /// A ponta de cada conexão do lado do app: fechá-las é a queda do ssh.
    links: Arc<parking_lot::Mutex<Vec<UnixStream>>>,
    /// Congela também os pedidos do app (nada chega ao daemon).
    both: bool,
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
        self.links.lock().push(theirs.try_clone().unwrap());
        pump(
            theirs.try_clone().unwrap(),
            daemon.try_clone().unwrap(),
            self.both.then(|| Arc::clone(&self.frozen)),
        );
        pump(daemon, theirs, Some(Arc::clone(&self.frozen)));
        Ok((ours, Arc::new(())))
    }
}

fn host_client(daemon: &Daemon) -> (Arc<DaemonClient>, Arc<AtomicBool>) {
    let (client, frozen, _) = host_client_with_links(daemon);
    (client, frozen)
}

type Links = Arc<parking_lot::Mutex<Vec<UnixStream>>>;

/// O ssh do host cai: todas as conexões do app com o daemon fecham.
fn drop_ssh(links: &Links) {
    for link in links.lock().drain(..) {
        let _ = link.shutdown(std::net::Shutdown::Both);
    }
}

fn host_client_with_links(daemon: &Daemon) -> (Arc<DaemonClient>, Arc<AtomicBool>, Links) {
    host_client_frozen(daemon, false)
}

fn host_client_frozen(daemon: &Daemon, both: bool) -> (Arc<DaemonClient>, Arc<AtomicBool>, Links) {
    let frozen = Arc::new(AtomicBool::new(false));
    let links: Links = Arc::default();
    let client = DaemonClient::connect_via(
        Connector::Bridge(Arc::new(FreezeDial {
            socket: daemon.socket(),
            frozen: Arc::clone(&frozen),
            links: Arc::clone(&links),
            both,
        })),
        Duration::from_secs(10),
    )
    .expect("conecta pelo conector remoto");
    assert!(client.is_remote());
    (client, frozen, links)
}

fn remote_spawn(script: &str) -> RemoteSpawn {
    RemoteSpawn {
        label: None,
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: None,
        relay: false,
    }
}

fn daemon_size(daemon: &Daemon, id: PtyId) -> Option<(u16, u16)> {
    daemon
        .table()
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| (p.cols, p.rows))
}

fn kind() -> SessionKind {
    SessionKind::Remote {
        host_id: "h1".into(),
    }
}

/// Teto folgado, aqui e no [`wait_until`]: o que se espera vem de um `sh` de
/// teste, e sob carga as 40 linhas do corte no meio da saída chegavam a
/// mais da metade dos 10 s de antes.
fn wait_screen(pool: &PtyPool, id: PtyId, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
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
    let deadline = Instant::now() + Duration::from_secs(60);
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
    // O eco vem do daemon de lá pela fila: a 1ª consulta não espera.
    wait_until("o eco vem do daemon de lá", || {
        pool.line_echo(id) == Some(true)
    });

    pool.resize(id, 101, 33).expect("redimensiona");
    wait_until("o tamanho chega lá", || {
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && (p.cols, p.rows) == (101, 33))
    });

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
    wait_until("a aba fechada larga o link", || {
        Arc::strong_count(&keep) == 1
    });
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

/// Gate do #515 e do 3a: um `ssh` travado segura a aba dele, nunca os
/// panes locais nem quem chama (o command síncrono roda na main thread):
/// escrever, redimensionar, perguntar o eco e encerrar na aba de host só
/// enfileiram. Destravado, o que ficou na fila chega lá em ordem.
#[test]
fn host_travado_nao_trava_o_pane_local() {
    let daemon = Daemon::start();
    let (client, frozen) = host_client(&daemon);
    let pool = PtyPool::new();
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
    let started = Instant::now();
    pool.write(host, b"um-").unwrap();
    pool.resize(host, 90, 30).unwrap();
    let _ = pool.line_echo(host);
    pool.write(host, b"dois\n").unwrap();
    pool.write(local, b"local\n").unwrap();
    pool.resize(local, 100, 40).unwrap();
    assert!(pool.is_alive(local) && pool.is_alive(host));
    pool.terminate(local).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "quem chamou esperou o host: {:?}",
        started.elapsed()
    );

    // A fila estava presa mesmo: nada chegou lá ainda.
    assert_eq!(daemon_size(&daemon, host), Some((80, 24)));
    frozen.store(false, Ordering::SeqCst);
    wait_screen(&pool, host, "um-dois");
    wait_until("o tamanho chega lá", || {
        daemon
            .table()
            .iter()
            .any(|p| p.id == host && (p.cols, p.rows) == (90, 30))
    });
    let started = Instant::now();
    pool.kill(host).unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    wait_until("o kill sai pela fila", || {
        !daemon
            .table()
            .iter()
            .any(|p| p.id == host && p.exited.is_none())
    });
}

#[derive(Debug)]
struct NoKill;

impl portable_pty::ChildKiller for NoKill {
    fn kill(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(NoKill)
    }
}

/// Gate do 3a: o front não repete o resize que recebeu `Ok`, então o
/// tamanho que o daemon de lá recusou fica devido na fila e vai de novo
/// antes do próximo pedido; o aceito não vai duas vezes.
#[test]
fn resize_recusado_la_e_pedido_de_novo() {
    let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let refuse = Arc::new(AtomicBool::new(true));
    let (log, no) = (Arc::clone(&asked), Arc::clone(&refuse));
    let host = super::OnHost::start(
        PtyId::new_v4(),
        super::HostOps {
            resize: Box::new(move |cols, rows| {
                log.lock().push((cols, rows));
                if no.load(Ordering::SeqCst) {
                    Err("o link caiu".into())
                } else {
                    Ok(())
                }
            }),
            line_echo: Box::new(|| None),
            label: Box::new(|_| Ok(())),
            keep: Box::new(()),
        },
        Arc::new(parking_lot::Mutex::new(Box::new(std::io::sink()))),
        Box::new(NoKill),
    )
    .unwrap();

    host.resize(100, 40);
    wait_until("o 1º pedido falhou", || asked.lock().len() == 1);
    refuse.store(false, Ordering::SeqCst);
    // O mesmo tamanho de novo não sai do front; a próxima tecla leva junto.
    host.resize(100, 40);
    host.send(super::HostOp::Write(b"x".to_vec()));
    wait_until("o devido foi de novo", || asked.lock().len() == 2);
    host.send(super::HostOp::Write(b"y".to_vec()));
    host.resize(100, 40);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        *asked.lock(),
        vec![(100, 40), (100, 40)],
        "o aceito não repete"
    );

    // Fechada a aba, o que estava na fila não vai mais.
    refuse.store(true, Ordering::SeqCst);
    host.resize(120, 50);
    wait_until("o 120x50 falhou", || asked.lock().len() == 3);
    host.kill();
    host.send(super::HostOp::Write(b"z".to_vec()));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        asked.lock().len(),
        3,
        "depois do kill, nada de resize devido"
    );
}

/// R2 bloco 5: o ssh cai com a aba aberta. A saída acaba, mas não é a saída
/// do processo: ele segue vivo lá, a aba sai do pool sem matar nada (a
/// entrada trava) e larga o link.
#[test]
fn queda_do_ssh_nao_e_saida_e_o_processo_segue_la() {
    let daemon = Daemon::start();
    let (client, _, links) = host_client_with_links(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let keep = Arc::new(());
    let screen_exits = listen_exits(&app, id);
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
    wait_screen(&pool, id, "pronto");
    assert!(pool.release_dropped(id).is_none(), "de pé, não caiu");

    drop_ssh(&links);
    exit_seen
        .recv_timeout(Duration::from_secs(10))
        .expect("quem cuida da aba vê a queda");
    // A tela não ouve saída: a emissora acabou como no ⌘Q.
    assert_eq!(
        screen_exits.load(Ordering::SeqCst),
        0,
        "a queda não é pty://exit"
    );
    assert!(pool.release_dropped(id).is_some(), "caiu sem Exit");
    assert!(!pool.is_alive(id));
    assert!(matches!(pool.write(id, b"x"), Err(PtyError::NotFound(_))));
    wait_until("a aba larga o link", || Arc::strong_count(&keep) == 1);
    assert!(
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none()),
        "o processo segue vivo lá"
    );
}

/// Derruba o ssh da aba `id` e espera a queda chegar ao pool (o caminho do
/// R2 5b), com o processo vivo lá.
fn spawn_and_drop(
    pool: &PtyPool,
    app: &tauri::App<tauri::test::MockRuntime>,
    daemon: &Daemon,
    script: &str,
) -> PtyId {
    let (client, _, links) = host_client_with_links(daemon);
    let id = PtyId::new_v4();
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn(script),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("nasce no host");
    wait_screen(pool, id, "pronto");
    pool.attach(app.handle(), "main", id).expect("o pane anexa");
    drop_ssh(&links);
    exit_seen
        .recv_timeout(Duration::from_secs(60))
        .expect("a queda chega");
    assert!(pool.release_dropped(id).is_some(), "caiu sem Exit");
    id
}

/// A volta (R2 5c) pelo caminho do `lib.rs`: um cliente novo, o id na lista
/// do mesmo daemon, `attach_on_host` no mesmo id.
fn come_back(
    pool: &PtyPool,
    app: &tauri::App<tauri::test::MockRuntime>,
    daemon: &Daemon,
    id: PtyId,
) -> std::sync::mpsc::Receiver<()> {
    let (client, _) = host_client(daemon);
    let info = client
        .list()
        .unwrap()
        .into_iter()
        .find(|p| p.id == id)
        .expect("o mesmo daemon tem o id");
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.attach_on_host(
        app.handle().clone(),
        &info,
        &client,
        Box::new(()),
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("religa no mesmo id");
    exit_seen
}

/// A volta: a tela se refaz pelo anel e a entrada destrava no mesmo id.
#[test]
fn a_volta_religa_no_mesmo_id_com_a_tela_e_a_entrada() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = spawn_and_drop(&pool, &app, &daemon, "printf pronto; cat");

    let _exit = come_back(&pool, &app, &daemon, id);
    wait_screen(&pool, id, "pronto");
    // O pane segue anexado (gate do 5c): sem isso a saída nova ficaria no
    // core e a tela do pane congelaria no que mostrava antes da queda.
    let sent = Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let sink = Arc::clone(&sent);
    {
        use base64::Engine;
        use tauri::Listener;
        app.listen_any(format!("pty://output/{id}"), move |event| {
            let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload["data"].as_str().unwrap())
                .unwrap();
            sink.lock().extend(bytes);
        });
    }
    pool.write(id, b"de-volta\n").expect("a entrada destrava");
    wait_screen(&pool, id, "de-volta");
    wait_until("a saída nova chega ao pane", || {
        String::from_utf8_lossy(&sent.lock()).contains("de-volta")
    });
}

/// A volta leva ao PTY de lá o tamanho que o pane tem agora, inclusive o
/// de um resize feito durante a queda (gate do 5c).
#[test]
fn a_volta_leva_o_tamanho_do_pane() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = spawn_and_drop(&pool, &app, &daemon, "printf pronto; cat");
    assert_eq!(daemon_size(&daemon, id), Some((80, 24)));

    pool.resize(id, 100, 40)
        .expect("o pane mudou de tamanho na queda");
    assert_eq!(daemon_size(&daemon, id), Some((80, 24)), "sem conexão");

    let _exit = come_back(&pool, &app, &daemon, id);
    assert_eq!(daemon_size(&daemon, id), Some((100, 40)), "a volta leva");
    assert_eq!(
        pool.screen_lines(id, 1).map(|_| ()),
        Some(()),
        "a aba de pé"
    );
}

/// O master cai no meio de uma saída contínua: na volta, cada linha aparece
/// uma vez só e em ordem — nada some no corte nem se repete no replay.
#[test]
fn corte_no_meio_da_saida_volta_sem_buraco_nem_repeticao() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = spawn_and_drop(
        &pool,
        &app,
        &daemon,
        "printf 'pronto\\n'; i=0; while [ $i -lt 40 ]; do i=$((i+1)); echo L$i; \
         sleep 0.01; done; echo fim; cat",
    );

    let _exit = come_back(&pool, &app, &daemon, id);
    wait_screen(&pool, id, "fim");
    let lines: Vec<String> = pool
        .scrollback_rows(id)
        .unwrap()
        .into_iter()
        .map(|r| r.text.trim_end().to_string())
        .filter(|l| l.starts_with('L'))
        .collect();
    let expected: Vec<String> = (1..=40).map(|i| format!("L{i}")).collect();
    assert_eq!(lines, expected);
}

/// O processo saiu enquanto a aba estava caída: a volta mostra o fim pelo
/// anel e a saída chega como saída (não como outra queda).
#[test]
fn saiu_durante_a_queda_a_volta_mostra_o_fim_e_sai() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = spawn_and_drop(&pool, &app, &daemon, "printf pronto; sleep 1; printf fim");
    wait_until("saiu lá", || {
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_some())
    });

    let screen_exits = listen_exits(&app, id);
    let exit = come_back(&pool, &app, &daemon, id);
    exit.recv_timeout(Duration::from_secs(10))
        .expect("a saída chega");
    wait_screen(&pool, id, "fim");
    assert!(pool.release_dropped(id).is_none(), "saída, não queda");
    assert_eq!(screen_exits.load(Ordering::SeqCst), 1, "a tela vê a saída");
}

/// A saída de verdade (o `Exit` do daemon) continua sendo saída.
#[test]
fn saida_do_processo_la_nao_e_queda() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let screen_exits = listen_exits(&app, id);
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf tchau"),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("nasce no host");
    exit_seen
        .recv_timeout(Duration::from_secs(10))
        .expect("a aba vê a saída");
    assert_eq!(screen_exits.load(Ordering::SeqCst), 1, "a saída vai à tela");
    assert!(pool.release_dropped(id).is_none(), "saiu: não é queda");
    assert!(pool.is_alive(id), "a aba que saiu fica até fechar");
}

/// Quantos `pty://exit` a tela de `id` ouviu.
fn listen_exits(
    app: &tauri::App<tauri::test::MockRuntime>,
    id: PtyId,
) -> Arc<std::sync::atomic::AtomicUsize> {
    use tauri::Listener;
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    app.listen(format!("pty://exit/{id}"), move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    count
}

/// R2 bloco 6: no ⌘Q a aba de host já encerrada sai da tabela de lá, e a
/// viva larga o link, ANTES de o `detach_daemon` voltar — antes, o `Kill`
/// só ia para a fila e o link era largado numa thread que disputava com o
/// fim do processo (o `Kill` se perdia e a entrada `exited` segurava o
/// daemon de lá).
#[test]
fn o_cmd_q_espera_o_kill_e_o_link_das_abas_de_host() {
    let daemon = Daemon::start();
    let (client, frozen, _links) = host_client_frozen(&daemon, true);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let (live, ended) = (PtyId::new_v4(), PtyId::new_v4());
    let keep = Arc::new(());
    let (ended_tx, ended_seen) = std::sync::mpsc::channel();
    for (id, script, tx) in [
        (live, "printf pronto; cat", None),
        (ended, "printf tchau", Some(ended_tx)),
    ] {
        pool.spawn_on_host(
            app.handle().clone(),
            id,
            &client,
            remote_spawn(script),
            Box::new(Arc::clone(&keep)),
            80,
            24,
            &kind(),
            Box::new(move || {
                if let Some(tx) = tx {
                    let _ = tx.send(());
                }
            }),
        )
        .expect("nasce no host");
    }
    wait_screen(&pool, live, "pronto");
    ended_seen
        .recv_timeout(Duration::from_secs(10))
        .expect("a aba vê a saída");

    // O ssh fica lento: nada vai nem volta por 400 ms.
    frozen.store(true, Ordering::SeqCst);
    pool.write(live, b"x").expect("uma tecla na fila");
    let thaw = Arc::clone(&frozen);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        thaw.store(false, Ordering::SeqCst);
    });
    pool.detach_daemon(Duration::from_millis(200));

    assert_eq!(Arc::strong_count(&keep), 1, "as duas filas largaram o link");
    assert!(
        !daemon.table().iter().any(|p| p.id == ended),
        "a encerrada saiu da tabela de lá"
    );
    assert!(
        daemon
            .table()
            .iter()
            .any(|p| p.id == live && p.exited.is_none()),
        "a viva segue lá"
    );
}

/// R2 bloco 6: a queda que chega junto com o ⌘Q (o `on_exit` antes do
/// `release_dropped`, o handle já fora do pool pelo `detach_daemon`) não é
/// a saída do processo — senão a aba ia ao banco como encerrada e voltava
/// morta com o processo vivo lá.
#[test]
fn queda_no_meio_do_cmd_q_nao_e_saida() {
    let daemon = Daemon::start();
    let (client, _, links) = host_client_with_links(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("nasce no host");
    wait_screen(&pool, id, "pronto");
    drop_ssh(&links);
    exit_seen
        .recv_timeout(Duration::from_secs(10))
        .expect("a queda chega");
    // O ⌘Q passa antes de quem cuida da aba ler a queda.
    pool.detach_daemon(Duration::from_millis(200));
    assert_eq!(pool.host_exit(id), super::HostExit::Quit);
}

/// Fora do ⌘Q, a mesma queda é queda; e a saída de lá é saída.
#[test]
fn fora_do_cmd_q_a_queda_e_queda_e_a_saida_e_saida() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let (client, _, links) = host_client_with_links(&daemon);
    let id = PtyId::new_v4();
    let (exited, exit_seen) = std::sync::mpsc::channel();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(move || {
            let _ = exited.send(());
        }),
    )
    .expect("nasce no host");
    wait_screen(&pool, id, "pronto");
    drop_ssh(&links);
    exit_seen.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(pool.host_exit(id), super::HostExit::Dropped(_)));
    assert_eq!(pool.host_exit(PtyId::new_v4()), super::HostExit::Exited);
}

/// O fim do app nunca mata a sessão de host (decisão 6): a que entrou no
/// pool depois do `detach_daemon` (a volta no meio do ⌘Q) só larga a
/// conexão no `kill_all`.
#[test]
fn kill_all_nao_mata_a_sessao_de_host() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let keep = Arc::new(());
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(Arc::clone(&keep)),
        80,
        24,
        &kind(),
        Box::new(|| {}),
    )
    .expect("nasce no host");
    wait_screen(&pool, id, "pronto");
    pool.kill_all();
    wait_until("a fila larga o link", || Arc::strong_count(&keep) == 1);
    assert!(
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none()),
        "o processo segue lá"
    );
}

/// R2 bloco 6, ⌘Q e boot pelo pool: o ⌘Q desanexa a aba de host; no boot
/// seguinte (outro pool, outro cliente) a aba espera a volta, o pane que
/// monta antes dela fica anexado, e a volta no mesmo id traz a tela (com o
/// que saiu com o app fechado) e a entrada.
#[test]
fn cmd_q_e_boot_religam_a_aba_de_host_com_o_pane_anexado() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let before = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    before
        .spawn_on_host(
            app.handle().clone(),
            id,
            &client,
            remote_spawn("printf pronto; sleep 0.5; printf depois; cat"),
            Box::new(()),
            80,
            24,
            &kind(),
            Box::new(|| {}),
        )
        .expect("nasce no host");
    wait_screen(&before, id, "pronto");
    before.detach_daemon(Duration::from_millis(500));
    drop(before);
    drop(client);
    std::thread::sleep(Duration::from_millis(700));

    // O boot: a aba volta desligada e o pane anexa antes da volta.
    let pool = PtyPool::new();
    pool.await_host(id);
    pool.attach(app.handle(), "main", id)
        .expect("o pane anexa à aba que espera a volta");
    let sent = Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let sink = Arc::clone(&sent);
    {
        use base64::Engine;
        use tauri::Listener;
        app.listen_any(format!("pty://output/{id}"), move |event| {
            let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload["data"].as_str().unwrap())
                .unwrap();
            sink.lock().extend(bytes);
        });
    }
    let _exit = come_back(&pool, &app, &daemon, id);
    wait_screen(&pool, id, "depois");
    pool.write(id, b"de-volta\n").expect("a entrada destrava");
    wait_until("a saída nova chega ao pane montado antes da volta", || {
        String::from_utf8_lossy(&sent.lock()).contains("de-volta")
    });
}

/// Gate do bloco 6: no boot, sem resize do pane, a volta não muda o tamanho
/// do PTY de lá (antes mandava o 100×30 de reserva); com resize, leva o dele.
#[test]
fn boot_sem_tamanho_do_pane_nao_redimensiona_la() {
    let daemon = Daemon::start();
    let app = tauri::test::mock_app();
    let (client, _) = host_client(&daemon);
    let before = PtyPool::new();
    let (quiet, sized) = (PtyId::new_v4(), PtyId::new_v4());
    for id in [quiet, sized] {
        before
            .spawn_on_host(
                app.handle().clone(),
                id,
                &client,
                remote_spawn("printf pronto; cat"),
                Box::new(()),
                80,
                24,
                &kind(),
                Box::new(|| {}),
            )
            .expect("nasce no host");
        wait_screen(&before, id, "pronto");
    }
    before.detach_daemon(Duration::from_millis(300));
    drop(before);

    let pool = PtyPool::new();
    for id in [quiet, sized] {
        pool.await_host(id);
    }
    pool.resize(sized, 120, 40).expect("o pane deu o tamanho");
    let _a = come_back(&pool, &app, &daemon, quiet);
    let _b = come_back(&pool, &app, &daemon, sized);
    assert_eq!(daemon_size(&daemon, quiet), Some((80, 24)));
    assert_eq!(daemon_size(&daemon, sized), Some((120, 40)));
}

/// "Desanexar" (decisão 5 do R2): a aba larga a sessão sem matar nada lá,
/// sem saída nem queda, e ela segue na lista sem ninguém anexado — outra
/// aba (ou outro TYBA) pode abri-la de novo no mesmo id.
#[test]
fn desanexar_larga_a_aba_e_a_sessao_segue_la() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    let keep = Arc::new(());
    let screen_exits = listen_exits(&app, id);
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
    wait_screen(&pool, id, "pronto");

    assert!(pool.detach_on_host(id), "é sessão de host");
    assert!(!pool.is_alive(id));
    assert!(!pool.detach_on_host(id), "já saiu do pool");
    wait_until("a aba larga o link", || Arc::strong_count(&keep) == 1);
    wait_until("ninguém anexado lá", || {
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none() && !p.attached)
    });
    assert!(
        exit_seen.recv_timeout(Duration::from_millis(300)).is_err(),
        "desanexar não é saída nem queda"
    );
    assert_eq!(screen_exits.load(Ordering::SeqCst), 0);

    // Abre de novo no mesmo id, com a entrada.
    let _reopened = come_back(&pool, &app, &daemon, id);
    pool.write(id, b"de-volta\n").expect("escreve");
    wait_screen(&pool, id, "de-volta");
}

/// Gate C1: "Desanexar" com a sonda da volta em curso. A sonda termina
/// depois, religa no mesmo id e acha a aba fora: tem de soltar, não matar.
#[test]
fn sonda_tardia_depois_de_desanexar_solta_e_nao_mata() {
    let daemon = Daemon::start();
    let (client, _) = host_client(&daemon);
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = PtyId::new_v4();
    pool.spawn_on_host(
        app.handle().clone(),
        id,
        &client,
        remote_spawn("printf pronto; cat"),
        Box::new(()),
        80,
        24,
        &kind(),
        Box::new(|| {}),
    )
    .expect("nasce no host");
    wait_screen(&pool, id, "pronto");
    assert!(pool.detach_on_host(id), "o dono desanexou");
    // A sonda que já estava no ar religa depois do Desanexar.
    let _late = come_back(&pool, &app, &daemon, id);
    pool.settle_late_back(id, true);
    assert!(!pool.is_alive(id), "a aba não volta");
    wait_until("solta lá, sem matar", || {
        daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none() && !p.attached)
    });

    // A aba fechada (não desanexada) encerra lá, como antes.
    let _late = come_back(&pool, &app, &daemon, id);
    pool.settle_late_back(id, false);
    wait_until("fechar encerra lá", || {
        !daemon
            .table()
            .iter()
            .any(|p| p.id == id && p.exited.is_none())
    });
}

/// Gate do R2 (desanexar na queda): a tela herdada da queda sai com o
/// Desanexar — o "Abrir" seguinte não herda tamanho nem janelas velhas.
#[test]
fn desanexar_na_queda_esquece_a_tela_herdada() {
    let daemon = Daemon::start();
    let pool = PtyPool::new();
    let app = tauri::test::mock_app();
    let id = spawn_and_drop(&pool, &app, &daemon, "printf pronto; cat");
    assert!(pool.has_dropped_screen(id), "a queda guarda a tela");
    assert!(!pool.detach_on_host(id), "o PTY já saiu do pool");
    assert!(!pool.has_dropped_screen(id));
}
