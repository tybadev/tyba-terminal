//! Daemons de outra versão do protocolo (D6). O app de uma versão não usa o
//! daemon de outra: cada versão tem o próprio socket e a própria trava
//! (`daemon-v{N}.sock`; antes do D6, todas em `daemon.sock`), e por isso o
//! app atualizado sobe o daemon dele mesmo com o antigo vivo. As sessões que
//! seguem no antigo continuam do dono: o app novo as mostra como "rodando
//! numa versão anterior" e as encerra quando ele pede.
//!
//! Para isso fala com o daemon antigo NA VERSÃO DELE, e só o mínimo: `hello`,
//! `list` e `kill`. Esses pedidos e as respostas deles (`hello_ok`, `ptys`,
//! `ok`, `error`) não mudam de forma incompatível entre versões — campo novo
//! só com padrão (regra em [`super::protocol`]). Um daemon antigo nunca
//! recebe um pedido que não entende, e mata cada PTY com a varredura que
//! anotou quando ele nasceu.

use std::io::BufReader;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use super::protocol::{read_frame, write_frame, Frame, PtyInfo, Reply, Request, PROTOCOL_VERSION};

/// Onde todo daemon servia antes do endereço por versão (v1 a v6).
pub(crate) const LEGACY_SOCKET: &str = "daemon.sock";
/// A versão mais provável em [`LEGACY_SOCKET`]: a última que servia lá. Se
/// for outra, o daemon diz qual na recusa do `hello`.
const LAST_LEGACY_VERSION: u32 = 6;
/// Cada passo com um daemon antigo. Travado, ele não segura o boot.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Um daemon de outra versão com sessões que nenhum app está usando.
#[derive(Debug, Clone)]
pub struct Previous {
    socket: PathBuf,
    version: u32,
    /// Todas as entradas sem app ligado: as vivas e as que já saíram.
    ids: Vec<Uuid>,
    /// Destas, as que seguem rodando: o que o dono vê.
    pub alive: Vec<Uuid>,
}

/// O nome do socket da versão `v` do protocolo.
pub(crate) fn socket_name(v: u32) -> String {
    format!("daemon-v{v}.sock")
}

/// Os sockets de outras versões ao lado de `current`: o [`LEGACY_SOCKET`]
/// (versão a descobrir) e os `daemon-v{N}.sock` com N diferente da atual.
/// Pasta que não é privada nem é lida.
fn candidates(current: &Path) -> Vec<(PathBuf, Option<u32>)> {
    let Some(dir) = current.parent() else {
        return Vec::new();
    };
    if crate::session::verify_private_dir(dir).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, Option<u32>)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let version = if name == LEGACY_SOCKET {
                None
            } else {
                let v: u32 = name
                    .strip_prefix("daemon-v")?
                    .strip_suffix(".sock")?
                    .parse()
                    .ok()?;
                // `parse` aceita "+6" e "06": só o nome canônico vale.
                if name != socket_name(v) || v == PROTOCOL_VERSION {
                    return None;
                }
                Some(v)
            };
            Some((e.path(), version))
        })
        .filter(|(path, _)| path != current)
        .collect();
    found.sort();
    found
}

/// As sessões de daemons de outras versões, para o dono ver e encerrar.
/// Daemon que não responde (ou não é do usuário) fica de fora.
pub fn find(current: &Path) -> Vec<Previous> {
    candidates(current)
        .into_iter()
        .filter_map(|(socket, hint)| {
            let mut conn = Conn::open(&socket, hint).ok()?;
            let free: Vec<PtyInfo> = conn
                .list()
                .ok()?
                .into_iter()
                .filter(|p| !p.attached)
                .collect();
            if free.is_empty() {
                return None;
            }
            Some(Previous {
                alive: free
                    .iter()
                    .filter(|p| p.exited.is_none())
                    .map(|p| p.id)
                    .collect(),
                ids: free.iter().map(|p| p.id).collect(),
                version: conn.version,
                socket,
            })
        })
        .collect()
}

/// As sessões vivas de todos, para o boot do Orbit não dar por morto (nem
/// mandar ao "Retomar") o agente que segue num daemon antigo.
pub fn alive_ids(found: &[Previous]) -> std::collections::HashSet<String> {
    found
        .iter()
        .flat_map(|p| p.alive.iter().map(Uuid::to_string))
        .collect()
}

/// Encerra o que [`find`] achou — só o que segue sem app ligado — pelo
/// próprio daemon de cada um (`killpg`/varredura de lá). O daemon de antes
/// do D6 não sai sozinho: vazio, ele recebe um SIGTERM. Devolve quantas
/// sessões morreram.
pub fn kill(found: &[Previous]) -> usize {
    let mut killed = 0;
    for previous in found {
        let Ok(mut conn) = Conn::open(&previous.socket, Some(previous.version)) else {
            continue;
        };
        let Ok(now) = conn.list() else {
            continue;
        };
        for info in now
            .iter()
            .filter(|p| !p.attached && previous.ids.contains(&p.id))
        {
            match conn.kill(info.id) {
                Ok(()) if info.exited.is_none() => killed += 1,
                Ok(()) => {}
                Err(e) => eprintln!(
                    "tyba: sessão {} da versão anterior não morreu: {e}",
                    info.id
                ),
            }
        }
        let legacy = previous
            .socket
            .file_name()
            .is_some_and(|n| n == LEGACY_SOCKET);
        if legacy && conn.list().is_ok_and(|left| left.is_empty()) {
            conn.terminate();
        }
    }
    killed
}

/// Título do aviso da volta (D6).
pub const PROMPT_TITLE: &str = "Sessões numa versão anterior";

/// O aviso da volta: `alive` sessões seguem vivas em daemons de outra
/// versão. Nenhuma: sem aviso.
pub fn prompt(alive: usize) -> Option<String> {
    match alive {
        0 => None,
        1 => Some(
            "1 sessão (terminal ou agente) segue rodando numa versão anterior do TYBA e não \
             volta nesta. Encerrar agora?"
                .into(),
        ),
        n => Some(format!(
            "{n} sessões (terminais ou agentes) seguem rodando numa versão anterior do TYBA \
             e não voltam nesta. Encerrar agora?"
        )),
    }
}

/// Uma conexão com um daemon, na versão dele.
struct Conn {
    out: UnixStream,
    input: BufReader<UnixStream>,
    version: u32,
    /// O pid que o daemon disse no `hello`.
    pid: u32,
    /// O pid do outro lado, pelo kernel.
    peer: u32,
    seq: u64,
}

enum Hello {
    Ok(Conn),
    /// Recusou: fala outra versão (a que ele disse, quando disse).
    Other(Option<u32>),
}

/// "protocolo do daemon é a versão N": a recusa do `hello` desde o D1.
fn version_in(message: &str) -> Option<u32> {
    message.rsplit(' ').next()?.parse().ok()
}

impl Conn {
    /// Na versão `hint`; sem ela (o socket de antes do D6), tenta a última
    /// que servia lá e, recusado, a que o daemon disser.
    fn open(socket: &Path, hint: Option<u32>) -> Result<Conn, String> {
        let asked = hint.unwrap_or(LAST_LEGACY_VERSION);
        match Conn::hello(socket, asked)? {
            Hello::Ok(conn) => Ok(conn),
            Hello::Other(Some(v)) if hint.is_none() && v != asked => {
                match Conn::hello(socket, v)? {
                    Hello::Ok(conn) => Ok(conn),
                    Hello::Other(_) => Err(format!("o daemon recusou a versão {v}")),
                }
            }
            Hello::Other(_) => Err(format!("o daemon recusou a versão {asked}")),
        }
    }

    fn hello(socket: &Path, v: u32) -> Result<Hello, String> {
        let stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
        let own_uid = unsafe { libc::getuid() };
        let peer = crate::hook_ipc::peercred::peer_cred(&stream)
            .filter(|cred| crate::hook_ipc::peercred::is_trusted_peer(cred, own_uid))
            .ok_or("o socket do daemon não é deste usuário")?;
        stream
            .set_read_timeout(Some(TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
            .map_err(|e| e.to_string())?;
        let input = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut conn = Conn {
            out: stream,
            input,
            version: v,
            pid: 0,
            peer: peer.pid,
            seq: 0,
        };
        conn.send(Request::Hello { v })?;
        match conn.next()? {
            Reply::HelloOk { v: got, pid } if got == v => {
                conn.pid = pid;
                Ok(Hello::Ok(conn))
            }
            Reply::Error { message, .. } => Ok(Hello::Other(version_in(&message))),
            other => Err(format!("hello sem resposta válida: {other:?}")),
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

    /// SIGTERM ao daemon, só se o pid que ele disse é o do outro lado desta
    /// conexão (aberta: o processo não foi colhido, o pid não foi reusado) e
    /// não é este processo.
    fn terminate(&self) {
        if self.pid == 0 || self.pid != self.peer || self.pid == std::process::id() {
            return;
        }
        let Ok(pid) = libc::pid_t::try_from(self.pid) else {
            return;
        };
        // SAFETY: `kill` só manda o sinal; o pid foi conferido acima.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_counts_the_sessions_and_is_silent_without_them() {
        assert_eq!(prompt(0), None);
        assert_eq!(
            prompt(1).unwrap(),
            "1 sessão (terminal ou agente) segue rodando numa versão anterior do TYBA e não \
             volta nesta. Encerrar agora?"
        );
        assert!(prompt(3)
            .unwrap()
            .starts_with("3 sessões (terminais ou agentes) seguem"));
    }

    #[test]
    fn the_refusal_says_which_version_the_daemon_speaks() {
        assert_eq!(version_in("protocolo do daemon é a versão 3"), Some(3));
        assert_eq!(version_in("hello repetido"), None);
    }

    #[test]
    fn only_other_versions_are_candidates() {
        let dir =
            std::env::temp_dir().join(format!("tdp-{}", &Uuid::new_v4().simple().to_string()[..8]));
        crate::session::create_private_dir(&dir).unwrap();
        let current = dir.join(socket_name(PROTOCOL_VERSION));
        let bind = |name: &str| std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap();
        let _a = bind(&socket_name(PROTOCOL_VERSION));
        let _b = bind(LEGACY_SOCKET);
        let _c = bind(&socket_name(PROTOCOL_VERSION + 1));
        let _d = bind("daemon-v07.sock");
        let _e = bind("outro.sock");
        std::fs::write(dir.join(socket_name(2)), b"arquivo, nao socket").unwrap();

        let mut found = candidates(&current);
        found.sort();
        let mut want = vec![
            (dir.join(LEGACY_SOCKET), None),
            (
                dir.join(socket_name(PROTOCOL_VERSION + 1)),
                Some(PROTOCOL_VERSION + 1),
            ),
        ];
        want.sort();
        assert_eq!(found, want);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
