//! O daemon anterior do remoto (SSH fase 2, decisão 7): um `tyba-ptyd` de
//! protocolo anterior (v7 ou v8, ver [`PREVIOUS_PROTOCOLS`]) que segue vivo
//! no servidor depois da atualização. As sessões
//! dele não mandam estado de agente ao TYBA, e o app novo não fala com ele.
//!
//! `_remote previous` acha esse daemon pela pasta dos sockets e conta as
//! sessões; `_remote end-previous --socket <s> --ids <a,b,...>` encerra as
//! que o app confirmou, pelo próprio protocolo (o `kill` por PTY, com a
//! varredura que ele anotou quando o PTY nasceu). Nada aqui manda sinal a processo: o daemon antigo sai sozinho
//! quando fica sem sessão. Mesma regra do `daemon/previous.rs` do app:
//! - só sockets da pasta privada conferida (do usuário, 0700, sem symlink),
//!   pelo nome por versão (`daemon-v7-<app>.sock`, `daemon-v7.sock` e o
//!   mesmo com v8) e
//!   com o peer do mesmo usuário;
//! - o PTY ligado a um app (`attached`) é de outra instância: fica (`held`);
//! - toda conversa tem prazo: um daemon travado não segura o servidor;
//! - só morre o que foi confirmado: com as vivas livres diferentes das
//!   confirmadas, nada morre (`changed`).

use std::collections::BTreeSet;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

use crate::protocol::{read_frame, write_frame, Frame, PtyInfo, Reply, Request};

/// Os protocolos anteriores a este que o remoto ainda acha: a v7 (antes da
/// SSH fase 2) e a v8 (antes do registro de sessões, S2). Cada um fala só
/// `hello`/`list`/`kill`, que nunca mudam de forma.
pub const PREVIOUS_PROTOCOLS: [u32; 2] = [7, 8];
/// Teto de cada passo, do `connect` à resposta.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Prazo total da conversa com cada socket no `find`.
const FIND_LIMIT: Duration = Duration::from_secs(5);
/// Prazo total da conversa do `end`.
const END_LIMIT: Duration = Duration::from_secs(10);

/// Um daemon anterior achado e o que ele tem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    pub socket: String,
    /// Vivas sem app ligado: o que o "Encerrar daemon anterior" encerra.
    pub alive: u32,
    /// Vivas ligadas a um app (outra instância): ficam.
    pub held: u32,
    /// Os ids das `alive`: o que o app confirma no "Encerrar".
    pub ids: Vec<Uuid>,
}

/// O que o `end` fez.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ended {
    /// Vivas encerradas.
    pub killed: u32,
    /// Vivas que ficaram (ligadas a um app).
    pub held: u32,
    /// As vivas sem app ligado não são as confirmadas: nada foi encerrado.
    pub changed: bool,
}

/// O protocolo do nome, se é de um daemon anterior: `daemon-v{N}-<app>.sock`
/// (o app só com `[0-9A-Za-z.+-]`) ou `daemon-v{N}.sock`, com N em
/// [`PREVIOUS_PROTOCOLS`].
pub fn previous_protocol(name: &str) -> Option<u32> {
    PREVIOUS_PROTOCOLS.into_iter().find(|v| {
        if name == format!("daemon-v{v}.sock") {
            return true;
        }
        let prefix = format!("daemon-v{v}-");
        name.strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".sock"))
            .is_some_and(|app| {
                !app.is_empty()
                    && app
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
            })
    })
}

pub fn is_previous_name(name: &str) -> bool {
    previous_protocol(name).is_some()
}

/// Os sockets anteriores nas pastas `dirs` que se conferem. Pasta que não é privada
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

/// Os daemons anteriores vivos nas pastas `dirs`, com o que têm. Quem não responde
/// a tempo, não é do usuário ou não tem sessão viva fica de fora.
pub fn find(dirs: &[&Path]) -> Vec<Found> {
    candidates(dirs)
        .into_iter()
        .filter_map(|socket| {
            let socket = socket.to_str()?.to_owned();
            let until = Instant::now() + FIND_LIMIT;
            let ptys = Conn::open(Path::new(&socket), until).ok()?.list().ok()?;
            let (alive, held) = counts(&ptys);
            (alive + held > 0).then_some(Found {
                socket,
                alive,
                held,
                ids: free_ids(&ptys).into_iter().collect(),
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

/// Os ids vivos sem app ligado, sem ordem nem repetição.
fn free_ids(ptys: &[PtyInfo]) -> BTreeSet<Uuid> {
    ptys.iter()
        .filter(|p| p.exited.is_none() && !p.attached)
        .map(|p| p.id)
        .collect()
}

/// Os ids do `--ids`, separados por vírgula, cada um um Uuid na forma
/// hifenizada minúscula (a que o app manda). Vazio é nenhum.
pub fn parse_ids(raw: &str) -> Option<Vec<Uuid>> {
    if raw.is_empty() {
        return Some(Vec::new());
    }
    raw.split(',')
        .map(|s| {
            Uuid::try_parse(s)
                .ok()
                .filter(|id| id.hyphenated().to_string() == s)
        })
        .collect()
}

/// Encerra as sessões do daemon anterior em `socket` pelo protocolo dele. Só vale
/// um socket que [`candidates`] acharia nas mesmas `dirs` (o que o app viu
/// no `previous`); as ligadas a um app ficam. Com as vivas sem app ligado
/// iguais às `confirmed`, mata essas (e tira as que já saíram); senão nada
/// morre e volta `changed`. Um `kill` que falha não para os seguintes.
pub fn end(dirs: &[&Path], socket: &Path, confirmed: &[Uuid]) -> Result<Ended, String> {
    if !candidates(dirs).iter().any(|c| c == socket) {
        return Err(format!(
            "{} não é o socket de um daemon anterior desta conta",
            socket.display()
        ));
    }
    let mut conn = Conn::open(socket, Instant::now() + END_LIMIT)?;
    let ptys = conn.list()?;
    let held = counts(&ptys).1;
    let confirmed: BTreeSet<Uuid> = confirmed.iter().copied().collect();
    if free_ids(&ptys) != confirmed {
        return Ok(Ended {
            killed: 0,
            held,
            changed: true,
        });
    }
    let mut killed = 0;
    let mut failed = 0;
    for info in ptys
        .iter()
        .filter(|p| !p.attached && (p.exited.is_some() || confirmed.contains(&p.id)))
    {
        match conn.kill(info.id) {
            Ok(()) if info.exited.is_none() => killed += 1,
            Ok(()) => {}
            Err(_) => failed += 1,
        }
    }
    if failed > 0 {
        return Err(format!(
            "{failed} sessão(ões) do daemon anterior não foram encerradas ({killed} encerradas)"
        ));
    }
    Ok(Ended {
        killed,
        held,
        changed: false,
    })
}

/// O socket com um prazo para a conversa inteira: antes de cada leitura ou
/// escrita, o timeout do socket vira o que resta do prazo (no máximo
/// [`TIMEOUT`] por passo).
struct Deadlined {
    stream: UnixStream,
    until: Instant,
}

impl Deadlined {
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "o daemon anterior não respondeu no prazo",
            ));
        }
        Ok(left.min(TIMEOUT))
    }
}

impl Read for Deadlined {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        self.stream.read(buf)
    }
}

impl Write for Deadlined {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

struct Conn {
    out: Deadlined,
    input: BufReader<Deadlined>,
    seq: u64,
}

impl Conn {
    /// Conecta (com prazo), confere o peer e faz o `hello` na versão do
    /// nome do socket. Toda a conversa desta conexão termina até `until`.
    fn open(socket: &Path, until: Instant) -> Result<Conn, String> {
        let v = socket
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(previous_protocol)
            .ok_or("o socket não é de um daemon anterior")?;
        let left = until.saturating_duration_since(Instant::now());
        let stream = connect_within(socket, left.min(TIMEOUT))?;
        let own_uid = unsafe { libc::getuid() };
        let trusted = crate::peercred::peer_cred(&stream)
            .is_some_and(|cred| crate::peercred::is_trusted_peer(&cred, own_uid));
        if !trusted {
            return Err("o socket do daemon não é deste usuário".into());
        }
        let input = BufReader::new(Deadlined {
            stream: stream.try_clone().map_err(|e| e.to_string())?,
            until,
        });
        let mut conn = Conn {
            out: Deadlined { stream, until },
            input,
            seq: 0,
        };
        conn.send(Request::Hello { v })?;
        match conn.next()? {
            Reply::HelloOk { v: got, .. } if got == v => Ok(conn),
            _ => Err(format!(
                "hello v{v} recusado: resposta inesperada do daemon"
            )),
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
            _ => Err("list: resposta inesperada do daemon".into()),
        }
    }

    fn kill(&mut self, id: Uuid) -> Result<(), String> {
        self.seq += 1;
        self.send(Request::Kill { seq: self.seq, id })?;
        match self.next()? {
            Reply::Ok { .. } => Ok(()),
            Reply::Error { message, .. } => Err(message),
            _ => Err("kill: resposta inesperada do daemon".into()),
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

    type Shared<T> = Arc<Mutex<Vec<T>>>;

    /// Um daemon v7 sintético: só `hello` (v7), `list` e `kill`; guarda os
    /// ids que mandaram matar. A tabela é uma só entre conexões, e o teste
    /// pode mexer nela (uma sessão que nasce entre o `find` e o `end`).
    fn fake_v7(socket: &Path, ptys: Vec<PtyInfo>) -> (Shared<Uuid>, Shared<PtyInfo>) {
        fake_previous(socket, 7, ptys)
    }

    fn fake_previous(
        socket: &Path,
        version: u32,
        ptys: Vec<PtyInfo>,
    ) -> (Shared<Uuid>, Shared<PtyInfo>) {
        let listener = UnixListener::bind(socket).unwrap();
        let killed = Arc::new(Mutex::new(Vec::new()));
        let table = Arc::new(Mutex::new(ptys));
        let seen = Arc::clone(&killed);
        let ptys = Arc::clone(&table);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                    let reply = match frame.header {
                        Request::Hello { v } if v == version => Reply::HelloOk { v, pid: 1 },
                        Request::Hello { .. } => Reply::Error {
                            seq: 0,
                            message: format!("protocolo do daemon é a versão {version}"),
                        },
                        Request::List { seq } => Reply::Ptys {
                            seq,
                            ptys: ptys.lock().unwrap().clone(),
                        },
                        Request::Kill { seq, id } => {
                            seen.lock().unwrap().push(id);
                            ptys.lock().unwrap().retain(|p| p.id != id);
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
        (killed, table)
    }

    #[test]
    fn the_previous_names_are_the_v7_and_v8_ones() {
        assert!(is_previous_name("daemon-v7-2.0.1.sock"));
        assert!(is_previous_name("daemon-v7-2.1.0-beta.1+b.sock"));
        assert!(is_previous_name("daemon-v7.sock"));
        assert!(is_previous_name("daemon-v8-2.0.0.sock"));
        assert!(is_previous_name("daemon-v8.sock"));
        assert!(!is_previous_name("daemon-v9-2.1.0.sock"));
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
        let (killed, _) = fake_v7(
            &socket,
            vec![
                pty(1, false, None),
                pty(2, true, None),
                pty(3, false, Some(Some(0))),
            ],
        );
        // O daemon desta versão ao lado não entra.
        let _own = UnixListener::bind(dir.path().join("daemon-v9-2.1.0.sock")).unwrap();

        let found = find(&[dir.path()]);
        assert_eq!(
            found,
            vec![Found {
                socket: socket.to_str().unwrap().into(),
                alive: 1,
                held: 1,
                ids: vec![Uuid::from_u128(1)],
            }]
        );

        let ended = end(&[dir.path()], &socket, &found[0].ids).unwrap();
        assert_eq!(
            ended,
            Ended {
                killed: 1,
                held: 1,
                changed: false,
            }
        );
        let mut killed = killed.lock().unwrap().clone();
        killed.sort();
        assert_eq!(killed, vec![Uuid::from_u128(1), Uuid::from_u128(3)]);
    }

    /// O v7 manda `"exited": null` no vivo, sem `exited_without_code` (o
    /// `None` da tabela sintética sai assim no fio): conta como vivo, como
    /// sempre contou.
    #[test]
    fn a_v7_null_exited_reads_as_alive() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v7-2.0.1.sock");
        let _ = fake_v7(&socket, vec![pty(1, false, None)]);
        assert_eq!(
            find(&[dir.path()]),
            vec![Found {
                socket: socket.to_str().unwrap().into(),
                alive: 1,
                held: 0,
                ids: vec![Uuid::from_u128(1)],
            }]
        );
    }

    /// S2 subiu o protocolo para a v9: o daemon v8 (o do 2.0) é anterior, e
    /// o `hello` vai na versão dele.
    #[test]
    fn a_v8_daemon_is_found_and_ended_by_its_own_protocol() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v8-2.0.0.sock");
        let (killed, _) = fake_previous(&socket, 8, vec![pty(1, false, None)]);
        let found = find(&[dir.path()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ids, vec![Uuid::from_u128(1)]);
        end(&[dir.path()], &socket, &found[0].ids).unwrap();
        assert_eq!(*killed.lock().unwrap(), vec![Uuid::from_u128(1)]);
    }

    /// Só vale o socket que o `previous` acharia: outro nome, outra pasta ou
    /// pasta que não é privada são recusados sem conectar.
    #[test]
    fn end_refuses_a_socket_that_is_not_a_previous_candidate() {
        let dir = private_dir();
        let own = dir.path().join("daemon-v9-2.1.0.sock");
        let confirmed = [Uuid::from_u128(1)];
        let (killed, _) = fake_v7(&own, vec![pty(1, false, None)]);
        assert!(end(&[dir.path()], &own, &confirmed).is_err());

        let other = private_dir();
        let elsewhere = other.path().join("daemon-v7-2.0.1.sock");
        let _l = UnixListener::bind(&elsewhere).unwrap();
        assert!(end(&[dir.path()], &elsewhere, &confirmed).is_err());

        let open = tempfile::tempdir().unwrap();
        std::fs::set_permissions(open.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let loose = open.path().join("daemon-v7-2.0.1.sock");
        let _l2 = UnixListener::bind(&loose).unwrap();
        assert!(candidates(&[open.path()]).is_empty());
        assert!(end(&[open.path()], &loose, &confirmed).is_err());
        assert!(killed.lock().unwrap().is_empty());
    }

    /// Uma sessão livre que nasce entre o `find` e o `end`: as vivas não são
    /// as confirmadas, nada morre e volta `changed`.
    #[test]
    fn a_session_born_after_the_find_changes_the_end_and_nothing_dies() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v7-2.0.1.sock");
        let (killed, table) = fake_v7(&socket, vec![pty(1, false, None), pty(2, true, None)]);
        let found = find(&[dir.path()]);
        assert_eq!(found[0].ids, vec![Uuid::from_u128(1)]);

        table.lock().unwrap().push(pty(4, false, None));
        let ended = end(&[dir.path()], &socket, &found[0].ids).unwrap();
        assert_eq!(
            ended,
            Ended {
                killed: 0,
                held: 1,
                changed: true,
            }
        );
        assert!(killed.lock().unwrap().is_empty());
        assert_eq!(table.lock().unwrap().len(), 3);
    }

    /// Com os ids certos, morrem só eles (e a que já saiu, sem app ligado);
    /// a ligada a um app e a que saiu ligada ficam.
    #[test]
    fn end_with_the_confirmed_ids_kills_only_them() {
        let dir = private_dir();
        let socket = dir.path().join("daemon-v7.sock");
        let (killed, table) = fake_v7(
            &socket,
            vec![
                pty(1, false, None),
                pty(2, false, None),
                pty(3, true, None),
                pty(5, false, Some(Some(-1))),
                pty(6, true, Some(Some(1))),
            ],
        );
        let ended = end(
            &[dir.path()],
            &socket,
            &[Uuid::from_u128(2), Uuid::from_u128(1)],
        )
        .unwrap();
        assert_eq!(
            ended,
            Ended {
                killed: 2,
                held: 1,
                changed: false,
            }
        );
        let mut killed = killed.lock().unwrap().clone();
        killed.sort();
        assert_eq!(
            killed,
            vec![Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(5)]
        );
        let left: Vec<Uuid> = table.lock().unwrap().iter().map(|p| p.id).collect();
        assert_eq!(left, vec![Uuid::from_u128(3), Uuid::from_u128(6)]);
    }

    #[test]
    fn the_ids_are_read_strictly() {
        let a = Uuid::from_u128(0xabcd_ef01);
        let b = Uuid::from_u128(2);
        assert_eq!(parse_ids(""), Some(vec![]));
        assert_eq!(parse_ids(&format!("{a},{b}")), Some(vec![a, b]));
        for bad in [
            format!("{a},"),
            format!("{a} "),
            a.simple().to_string(),
            a.braced().to_string(),
            a.hyphenated().to_string().to_uppercase(),
            format!("{a};{b}"),
        ] {
            assert_eq!(parse_ids(&bad), None, "{bad}");
        }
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
