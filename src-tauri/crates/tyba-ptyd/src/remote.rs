//! `tyba-ptyd _remote ensure` (bloco R1 do remoto): acha o daemon desta
//! versão que já serve, ou sobe um fora da sessão do `ssh` (`setsid`), e diz
//! onde ele está numa linha JSON. O app não adivinha o socket de fora.

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::protocol::{read_frame, write_frame, Frame, Reply, Request, PROTOCOL_VERSION};

/// Teto de cada `hello`: um daemon travado não segura o `ensure`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Quanto esperar o daemon recém-subido publicar o socket. Mais que os 3 s
/// do app local: servidor lento, disco de rede.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// A linha que o `ensure` imprime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ensured {
    pub socket: String,
    pub v: u32,
    pub app: String,
    pub pid: u32,
}

/// Por que o `hello` não deu certo.
#[derive(Debug)]
pub enum HelloError {
    /// Ninguém atendeu: dá para subir um daemon.
    Unreachable(String),
    /// Atendeu, mas não é um daemon deste usuário nesta versão: subir outro
    /// não adianta (ele não pegaria a trava), e o erro vai para quem chamou.
    Refused(String),
}

impl std::fmt::Display for HelloError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelloError::Unreachable(e) | HelloError::Refused(e) => write!(f, "{e}"),
        }
    }
}

/// Conecta e faz o `hello`; devolve o pid do daemon. Só fala com um daemon
/// do MESMO usuário (peer cred do kernel).
pub fn hello(socket: &Path) -> Result<u32, HelloError> {
    let stream = UnixStream::connect(socket).map_err(|e| HelloError::Unreachable(e.to_string()))?;
    let refused = |e: std::io::Error| HelloError::Refused(e.to_string());
    let own_uid = unsafe { libc::getuid() };
    let trusted = crate::peercred::peer_cred(&stream)
        .is_some_and(|cred| crate::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err(HelloError::Refused(
            "o socket do daemon não é deste usuário".into(),
        ));
    }
    stream
        .set_write_timeout(Some(HELLO_TIMEOUT))
        .map_err(refused)?;
    stream
        .set_read_timeout(Some(HELLO_TIMEOUT))
        .map_err(refused)?;
    let mut input = BufReader::new(stream.try_clone().map_err(refused)?);
    let mut out = stream;
    write_frame(
        &mut out,
        &Frame::new(Request::Hello {
            v: PROTOCOL_VERSION,
        }),
    )
    .map_err(refused)?;
    match read_frame::<Reply>(&mut input).map_err(refused)? {
        Some(Frame {
            header: Reply::HelloOk { v, pid },
            ..
        }) if v == PROTOCOL_VERSION => Ok(pid),
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => Err(HelloError::Refused(format!(
            "o daemon é de outra versão: {message}"
        ))),
        other => Err(HelloError::Refused(format!(
            "hello sem resposta válida: {other:?}"
        ))),
    }
}

/// Acha o daemon em `socket` ou sobe `exe _daemon --socket <socket>` e
/// espera ele responder. Duas chamadas seguidas dão o mesmo daemon.
pub fn ensure(socket: &Path, exe: &Path) -> Result<Ensured, String> {
    let text = socket
        .to_str()
        .ok_or("o caminho do socket não é UTF-8")?
        .to_owned();
    let ensured = |pid| Ensured {
        socket: text.clone(),
        v: PROTOCOL_VERSION,
        app: crate::VERSION.to_owned(),
        pid,
    };
    match hello(socket) {
        Ok(pid) => return Ok(ensured(pid)),
        Err(HelloError::Refused(e)) => return Err(e),
        Err(HelloError::Unreachable(_)) => {}
    }
    start_daemon(exe, socket)?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match hello(socket) {
            Ok(pid) => return Ok(ensured(pid)),
            Err(HelloError::Refused(e)) => return Err(e),
            Err(HelloError::Unreachable(e)) if Instant::now() >= deadline => {
                return Err(format!("o daemon não subiu: {e}"))
            }
            Err(HelloError::Unreachable(_)) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// `exe _daemon --socket <socket>` em sessão própria: não recebe o SIGHUP
/// quando o `ssh` cai, e sem o stdio do `ssh` a conexão fecha sem esperar
/// por ele. Quem chamou sai logo; o `init` colhe o daemon.
fn start_daemon(exe: &Path, socket: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("_daemon")
        .arg("--socket")
        .arg(socket)
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `setsid` é async-signal-safe, e é a única coisa feita entre o
    // `fork` e o `exec`.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().map(drop).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A linha do `ensure` é o contrato com o app: só estes quatro campos.
    #[test]
    fn ensured_json_has_socket_v_app_and_pid() {
        let line = serde_json::to_string(&Ensured {
            socket: "/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock".into(),
            v: 6,
            app: "2.0.0".into(),
            pid: 4242,
        })
        .unwrap();
        assert_eq!(
            line,
            r#"{"socket":"/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock","v":6,"app":"2.0.0","pid":4242}"#
        );
    }

    #[test]
    fn nobody_listening_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            hello(&dir.path().join("d.sock")),
            Err(HelloError::Unreachable(_))
        ));
    }
}
