//! O daemon anterior do remoto (SSH fase 2, decisão 7): um `tyba-ptyd` de
//! protocolo v7 que segue vivo no servidor depois da atualização. As sessões
//! dele não mandam estado de agente ao TYBA, e o app novo não fala com ele.
//!
//! `_remote previous` acha esse daemon pela pasta dos sockets e conta as
//! sessões; `_remote end-previous --socket <s>` encerra as dele pelo próprio
//! protocolo (o `kill` por PTY, com a varredura que ele anotou quando o PTY
//! nasceu). Nada aqui manda sinal a processo: o daemon antigo sai sozinho
//! quando fica sem sessão. Mesma regra do `daemon/previous.rs` do app:
//! - só sockets da pasta privada conferida (do usuário, 0700, sem symlink),
//!   pelo nome por versão (`daemon-v7-<app>.sock` ou `daemon-v7.sock`) e
//!   com o peer do mesmo usuário;
//! - o PTY ligado a um app (`attached`) é de outra instância: fica (`held`);
//! - toda conversa tem prazo: um daemon travado não segura o servidor.

use std::io::BufReader;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;

use crate::protocol::{read_frame, write_frame, Frame, PtyInfo, Reply, Request};

/// O protocolo do daemon anterior a este (SSH fase 2 subiu para a v8).
pub const PREVIOUS_PROTOCOL: u32 = 7;
/// Teto de cada passo, do `connect` à resposta.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Um daemon anterior achado e o que ele tem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    pub socket: String,
    /// Vivas sem app ligado: o que o "Encerrar daemon anterior" encerra.
    pub alive: u32,
    /// Vivas ligadas a um app (outra instância): ficam.
    pub held: u32,
}

/// O que o `end` fez.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ended {
    /// Vivas encerradas.
    pub killed: u32,
    /// Vivas que ficaram (ligadas a um app).
    pub held: u32,
}

/// O nome é de um daemon v7: `daemon-v7-<app>.sock` (o app só com
/// `[0-9A-Za-z.+-]`) ou `daemon-v7.sock`.
pub fn is_previous_name(name: &str) -> bool {
    if name == format!("daemon-v{PREVIOUS_PROTOCOL}.sock") {
        return true;
    }
    let prefix = format!("daemon-v{PREVIOUS_PROTOCOL}-");
    name.strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix(".sock"))
        .is_some_and(|app| {
            !app.is_empty()
                && app
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        })
}

/// Os sockets v7 nas pastas `dirs` que se conferem. Pasta que não é privada
/// nem é lida.
pub fn candidates(dirs: &[&Path]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in dirs {
        if crate::private_dir::check_private_dir(dir).is_err() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        found.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
                .filter(|e| e.file_name().to_str().is_some_and(is_previous_name))
                .map(|e| e.path()),
        );
    }
    found.sort();
    found.dedup();
    found
}

/// Os daemons v7 vivos nas pastas `dirs`, com o que têm. Quem não responde
/// a tempo, não é do usuário ou não tem sessão viva fica de fora.
pub fn find(dirs: &[&Path]) -> Vec<Found> {
    candidates(dirs)
        .into_iter()
        .filter_map(|socket| {
            let socket = socket.to_str()?.to_owned();
            let ptys = Conn::open(Path::new(&socket)).ok()?.list().ok()?;
            let (alive, held) = counts(&ptys);
            (alive + held > 0).then_some(Found {
                socket,
                alive,
                held,
            })
        })
        .collect()
}

fn counts(ptys: &[PtyInfo]) -> (u32, u32) {
    let live = |attached: bool| {
        ptys.iter()
            .filter(|p| p.exited.is_none() && p.attached == attached)
            .count() as u32
    };
    (live(false), live(true))
}

/// Encerra as sessões do daemon v7 em `socket` pelo protocolo dele. Só vale
/// um socket que [`candidates`] acharia nas mesmas `dirs` (o que o app viu
/// no `previous`); as ligadas a um app ficam.
pub fn end(dirs: &[&Path], socket: &Path) -> Result<Ended, String> {
    if !candidates(dirs).iter().any(|c| c == socket) {
        return Err(format!(
            "{} não é o socket de um daemon anterior desta conta",
            socket.display()
        ));
    }
    let mut conn = Conn::open(socket)?;
    let ptys = conn.list()?;
    let mut killed = 0;
    for info in ptys.iter().filter(|p| !p.attached) {
        conn.kill(info.id)?;
        if info.exited.is_none() {
            killed += 1;
        }
    }
    Ok(Ended {
        killed,
        held: counts(&ptys).1,
    })
}

struct Conn {
    out: UnixStream,
    input: BufReader<UnixStream>,
    seq: u64,
}

impl Conn {
    /// Conecta (com prazo), confere o peer e faz o `hello` na v7.
    fn open(socket: &Path) -> Result<Conn, String> {
        let stream = connect_within(socket, TIMEOUT)?;
        let own_uid = unsafe { libc::getuid() };
        let trusted = crate::peercred::peer_cred(&stream)
            .is_some_and(|cred| crate::peercred::is_trusted_peer(&cred, own_uid));
        if !trusted {
            return Err("o socket do daemon não é deste usuário".into());
        }
        stream
            .set_read_timeout(Some(TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
            .map_err(|e| e.to_string())?;
        let input = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut conn = Conn {
            out: stream,
            input,
            seq: 0,
        };
        conn.send(Request::Hello {
            v: PREVIOUS_PROTOCOL,
        })?;
        match conn.next()? {
            Reply::HelloOk { v, .. } if v == PREVIOUS_PROTOCOL => Ok(conn),
            other => Err(format!("hello v{PREVIOUS_PROTOCOL} recusado: {other:?}")),
        }
    }

    fn send(&mut self, request: Request) -> Result<(), String> {
        write_frame(&mut self.out, &Frame::new(request)).map_err(|e| e.to_string())
    }

    fn next(&mut self) -> Result<Reply, String> {
        match read_frame::<Reply>(&mut self.input) {
            Ok(Some(frame)) => Ok(frame.header),
            Ok(None) => Err("o daemon fechou a conexão".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn list(&mut self) -> Result<Vec<PtyInfo>, String> {
        self.seq += 1;
        self.send(Request::List { seq: self.seq })?;
        match self.next()? {
            Reply::Ptys { ptys, .. } => Ok(ptys),
            other => Err(format!("list: resposta inesperada {other:?}")),
        }
    }

    fn kill(&mut self, id: Uuid) -> Result<(), String> {
        self.seq += 1;
        self.send(Request::Kill { seq: self.seq, id })?;
        match self.next()? {
            Reply::Ok { .. } => Ok(()),
            Reply::Error { message, .. } => Err(message),
            other => Err(format!("kill: resposta inesperada {other:?}")),
        }
    }
}

/// `connect` com teto: socket com a fila de `accept` cheia bloqueia o
/// `connect` no Linux. A thread fica para trás se ele não voltar.
fn connect_within(socket: &Path, limit: Duration) -> Result<UnixStream, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let target = socket.to_path_buf();
    std::thread::Builder::new()
        .name("tyba-previous-connect".into())
        .spawn(move || {
            let _ = tx.send(UnixStream::connect(&target));
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(limit) {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err("o daemon anterior não aceitou a conexão a tempo".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    fn pty(n: u128, attached: bool, exited: Option<Option<i32>>) -> PtyInfo {
        PtyInfo {
            id: Uuid::from_u128(n),
            pid: None,
            cols: 80,
            rows: 24,
            exited,
            meta: None,
            sweep: Default::default(),
            attached,
            label: None,
        }
    }

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// Um daemon v7 sintético: só `hello` (v7), `list` e `kill`; guarda os
    /// ids que mandaram matar.
    fn fake_v7(socket: &Path, ptys: Vec<PtyInfo>) -> Arc<Mutex<Vec<Uuid>>> {
        let listener = UnixListener::bind(socket).unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&killed);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                let mut ptys = ptys.clone();
                while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                    let reply = match frame.header {
                        Request::Hello { v } if v == PREVIOUS_PROTOCOL => {
                            Reply::HelloOk { v, pid: 1 }
                        }
                        Request::Hello { .. } => Reply::Error {
                            seq: 0,
                            message: format!("protocolo do daemon é a versão {PREVIOUS_PROTOCOL}"),
                        },
                        Request::List { seq } => Reply::Ptys {
                            seq,
                            ptys: ptys.clone(),
                        },
                        Request::Kill { seq, id } => {
                            seen.lock().unwrap().push(id);
                            ptys.retain(|p| p.id != id);
                            Reply::Ok { seq }
                        }
                        _ => Reply::Error {
                            seq: 0,
                            message: "não suportado".into(),
                        },
                    };
                    if write_frame(&mut out, &Frame::new(reply)).is_err() {
                        break;
                    }
                }
            }
        });
        killed
    }

    #[test]
    fn the_previous_name_is_only_the_v7_one() {
        assert!(is_previous_name("daemon-v7-2.0.1.sock"));
        assert!(is_previous_name("daemon-v7-2.1.0-beta.1+b.sock"));
        assert!(is_previous_name("daemon-v7.sock"));
        assert!(!is_previous_name("daemon-v8-2.1.0.sock"));
        assert!(!is_previous_name("daemon-v7-.sock"));
        assert!(!is_previous_name("daemon-v7-2.0/../x.sock"));
        assert!(!is_previous_name("daemon-v70-1.sock"));
        assert!(!is_previous_name("daemon.sock"));
    }

    /// Decisão 7: acha o v7, conta as vivas livres e as ligadas; o
    /// "Encerrar" mata pelo protocolo só as livres (e tira as que saíram).
    #[test]
    fn finds_and_ends_a_synthetic_v7_daemon_by_its_own_protocol() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v7-2.0.1.sock");
        let killed = fake_v7(
            &socket,
            vec![
                pty(1, false, None),
                pty(2, true, None),
                pty(3, false, Some(Some(0))),
            ],
        );
        // O daemon desta versão ao lado não entra.
        let _own = UnixListener::bind(dir.path().join("daemon-v8-2.1.0.sock")).unwrap();

        let found = find(&[dir.path()]);
        assert_eq!(
            found,
            vec![Found {
                socket: socket.to_str().unwrap().into(),
                alive: 1,
                held: 1,
            }]
        );

        let ended = end(&[dir.path()], &socket).unwrap();
        assert_eq!(ended, Ended { killed: 1, held: 1 });
        let mut killed = killed.lock().unwrap().clone();
        killed.sort();
        assert_eq!(killed, vec![Uuid::from_u128(1), Uuid::from_u128(3)]);
    }

    /// Só vale o socket que o `previous` acharia: outro nome, outra pasta ou
    /// pasta que não é privada são recusados sem conectar.
    #[test]
    fn end_refuses_a_socket_that_is_not_a_previous_candidate() {
        let dir = private_dir();
        let own = dir.path().join("daemon-v8-2.1.0.sock");
        let killed = fake_v7(&own, vec![pty(1, false, None)]);
        assert!(end(&[dir.path()], &own).is_err());

        let other = private_dir();
        let elsewhere = other.path().join("daemon-v7-2.0.1.sock");
        let _l = UnixListener::bind(&elsewhere).unwrap();
        assert!(end(&[dir.path()], &elsewhere).is_err());

        let open = tempfile::tempdir().unwrap();
        std::fs::set_permissions(open.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let loose = open.path().join("daemon-v7-2.0.1.sock");
        let _l2 = UnixListener::bind(&loose).unwrap();
        assert!(candidates(&[open.path()]).is_empty());
        assert!(end(&[open.path()], &loose).is_err());
        assert!(killed.lock().unwrap().is_empty());
    }

    /// Um daemon que aceita e não responde não segura o `previous`.
    #[test]
    fn a_silent_daemon_does_not_hold_the_probe() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v7-2.0.1.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let hold = std::thread::spawn(move || {
            let conn = listener.accept();
            std::thread::sleep(TIMEOUT * 3);
            drop(conn);
        });
        let started = std::time::Instant::now();
        assert!(find(&[dir.path()]).is_empty());
        assert!(started.elapsed() < TIMEOUT * 2, "{:?}", started.elapsed());
        drop(hold);
    }
}
