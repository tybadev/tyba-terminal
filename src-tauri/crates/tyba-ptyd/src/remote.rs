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
    /// Quando o `socket` é o do TYBA de mesa: o daemon do remoto desta
    /// versão que TAMBÉM está vivo no lugar de sempre (conferido como o
    /// outro). O "Remover do servidor" encerra os dois (gate do #512).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub also: Option<String>,
    /// A conta pelo uid (`getpwuid_r`), nunca pelo env do `ssh`: o app monta
    /// o env da sessão no daemon com ela (R2, decisão 9). Ausente quando a
    /// conta não se lê (LDAP num binário estático): o app recusa a sessão.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// O `$HOME` do login do `ssh` (o mesmo que o `locate` dos hooks usa
    /// para conferir `~/.tyba/remote-server/hooks-<id>`): o `core.hooksPath`
    /// da sessão sai dele, nunca do `home` do passwd (gate do 3b-1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_home: Option<String>,
}

/// O `passwd` da conta que roda o `ensure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Account {
    pub user: String,
    pub home: String,
    /// `pw_shell` vazio é o `/bin/sh` (POSIX).
    pub shell: String,
}

/// A conta do uid atual, ou `None` se o `passwd` não se lê ou não é UTF-8.
pub fn account() -> Option<Account> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `pwd`, `buf` e `found` vivem até o fim da função; o
    // `getpwuid_r` só escreve dentro de `buf` (tamanho passado).
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() || pwd.pw_name.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: ponteiros não nulos para strings C dentro de `buf`.
    let text = |p: *const libc::c_char| {
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_str()
            .ok()
            .map(str::to_owned)
    };
    let shell = if pwd.pw_shell.is_null() {
        String::new()
    } else {
        text(pwd.pw_shell)?
    };
    let (user, home) = (text(pwd.pw_name)?, text(pwd.pw_dir)?);
    // Conta que o app recusaria (home vazio ou relativo) não vai: sem ela o
    // `ensure` segue valendo para listar e remover.
    if user.is_empty() || !home.starts_with('/') || !shell.is_empty() && !shell.starts_with('/') {
        return None;
    }
    Some(Account {
        user,
        home,
        shell: if shell.is_empty() {
            "/bin/sh".into()
        } else {
            shell
        },
    })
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

/// O que há em `socket` antes de falar com ele.
#[derive(Debug, PartialEq, Eq)]
enum Endpoint {
    /// A pasta ou o socket não existe.
    Absent,
    /// Um socket (não um symlink) numa pasta privada conferida.
    Socket,
}

/// A regra do daemon (`security.md`): só se fala com daemon na pasta
/// privada CONFERIDA (do usuário, 0700, sem symlink; só olha, nunca faz
/// `chmod`) e só com um SOCKET (`lstat`: symlink ou arquivo comum é
/// recusado). Numa pasta que só o usuário escreve, ninguém troca a entrada
/// depois. O `hello` só traz `v` e `pid`; a versão do app não está no
/// protocolo, então é o nome por versão do socket ([`crate::paths::socket_name`]),
/// dentro desta pasta conferida, que diz de qual TYBA é o daemon.
fn inspect(socket: &Path) -> Result<Endpoint, String> {
    use std::os::unix::fs::FileTypeExt;

    let dir = socket.parent().ok_or("o socket do daemon não tem pasta")?;
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Endpoint::Absent),
        Err(e) => return Err(format!("a pasta {}: {e}", dir.display())),
        Ok(_) => {}
    }
    crate::private_dir::check_private_dir(dir).map_err(|e| e.to_string())?;
    match std::fs::symlink_metadata(socket) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Endpoint::Absent),
        Err(e) => Err(format!("{}: {e}", socket.display())),
        Ok(meta) if meta.file_type().is_socket() => Ok(Endpoint::Socket),
        Ok(_) => Err(format!("{} não é um socket", socket.display())),
    }
}

/// O pid do daemon vivo e conferido em `socket`, ou `None` se ninguém
/// atende. A conferência vale antes do `hello` e de novo antes de dizer o
/// caminho a quem chamou.
fn live(socket: &Path) -> Result<Option<u32>, String> {
    if inspect(socket)? == Endpoint::Absent {
        return Ok(None);
    }
    match hello(socket) {
        Ok(pid) if inspect(socket)? == Endpoint::Socket => Ok(Some(pid)),
        Ok(_) => Ok(None),
        Err(HelloError::Unreachable(_)) => Ok(None),
        Err(HelloError::Refused(e)) => Err(e),
    }
}

/// Acha o daemon desta versão — primeiro o de um TYBA de mesa vivo em
/// `desktop`, depois o de `socket` — ou sobe `exe _daemon --socket <socket>`
/// e espera ele responder. Duas chamadas seguidas dão o mesmo daemon.
/// `create_dir`: só a pasta padrão do remoto pode ser criada ou apertada
/// para 0700; a de um `--socket` já tem de ser privada.
///
/// Adiado (gate do #504): um daemon que sai por ociosidade logo depois do
/// `hello` deixa o caminho impresso sem ninguém. Quem encaminhar o socket
/// (blocos 3 e 6) refaz o `ensure` quando a conexão falhar.
pub fn ensure(
    socket: &Path,
    desktop: Option<&Path>,
    create_dir: bool,
    exe: &Path,
) -> Result<Ensured, String> {
    let ensured = |socket: &Path, pid| -> Result<Ensured, String> {
        Ok(Ensured {
            socket: socket
                .to_str()
                .ok_or("o caminho do socket não é UTF-8")?
                .to_owned(),
            v: PROTOCOL_VERSION,
            app: crate::VERSION.to_owned(),
            pid,
            also: None,
            account: account(),
            login_home: std::env::var("HOME").ok().filter(|h| h.starts_with('/')),
        })
    };
    // O de mesa é só um atalho: qualquer coisa estranha nele é ignorada, e
    // o daemon do remoto sobe no lugar de sempre.
    if let Some(desktop) = desktop {
        if let Ok(Some(pid)) = live(desktop) {
            // O do remoto vivo ao lado vai junto, só se passar pela mesma
            // conferência; nada sobe aqui.
            let also = match live(socket) {
                Ok(Some(_)) => socket.to_str().map(str::to_owned),
                _ => None,
            };
            return Ok(Ensured {
                also,
                ..ensured(desktop, pid)?
            });
        }
    }
    socket.to_str().ok_or("o caminho do socket não é UTF-8")?;
    if let Some(pid) = live(socket)? {
        return ensured(socket, pid);
    }
    let dir = socket.parent().ok_or("o socket do daemon não tem pasta")?;
    if create_dir {
        crate::private_dir::create_private_dir(dir).map_err(|e| e.to_string())?;
        crate::private_dir::verify_private_dir(dir).map_err(|e| e.to_string())?;
    } else {
        crate::private_dir::check_private_dir(dir).map_err(|e| e.to_string())?;
    }
    let mut child = start_daemon(exe, socket)?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Some(pid) = live(socket)? {
            return ensured(socket, pid);
        }
        // Saiu antes de responder: colhe (sem zumbi) e diz por quê. Saída 0
        // é outro daemon servindo no nome; o `live` seguinte o acha.
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if let Some(pid) = live(socket)? {
                return ensured(socket, pid);
            }
            return Err(format!(
                "o daemon não subiu ({status}): {}",
                child_stderr(&mut child)
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "o daemon não respondeu em {} s",
                START_TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `tyba-ptyd _remote bridge --socket <socket>` (plano B do remoto, decisão
/// 6): o servidor SSH recusa encaminhar socket Unix
/// (`AllowStreamLocalForwarding no`), então o app fala com o daemon pelo
/// stdin/stdout de um exec do `ssh`, e esta ponte repassa os bytes
/// `input` → socket e socket → `output` até um dos lados fechar. Nada além
/// do próprio binário roda no servidor (sem `socat`/`nc`).
///
/// A mesma regra do `ensure` ([`inspect`]): caminho absoluto, pasta privada
/// conferida (do usuário, 0700, sem symlink; só olha) e a entrada um SOCKET
/// por `lstat`; depois de conectar, o peer tem de ser do mesmo usuário. A
/// ponte nunca repassa para um caminho fora de uma pasta assim.
pub fn bridge(
    socket: &Path,
    input: impl std::io::Read + Send + 'static,
    output: impl std::io::Write,
) -> Result<(), String> {
    if !socket.is_absolute() {
        return Err(format!(
            "a ponte precisa de caminho absoluto: {}",
            socket.display()
        ));
    }
    if inspect(socket)? == Endpoint::Absent {
        return Err(format!("{} não existe", socket.display()));
    }
    let stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    let own_uid = unsafe { libc::getuid() };
    let trusted = crate::peercred::peer_cred(&stream)
        .is_some_and(|cred| crate::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err("o socket do daemon não é deste usuário".into());
    }
    let to_daemon = stream.try_clone().map_err(|e| e.to_string())?;
    // Fim do `input` (o app fechou): meia-volta no socket, e o daemon fecha
    // a conexão, o que encerra o laço de baixo.
    std::thread::spawn(move || {
        let mut input = input;
        let mut to_daemon = to_daemon;
        let _ = pump(&mut input, &mut to_daemon);
        let _ = to_daemon.shutdown(std::net::Shutdown::Write);
    });
    // Pelo `poll` antes do `recv`: o daemon fecha a conexão por `shutdown`,
    // e o que coincide com a entrada na leitura não pode prender a ponte.
    let mut from_daemon = crate::woken::Woken(stream);
    let mut output = output;
    // Saída fechada (o `ssh` caiu) também é o fim, não um erro.
    let _ = pump(&mut from_daemon, &mut output);
    let _ = from_daemon.0.shutdown(std::net::Shutdown::Both);
    Ok(())
}

/// Copia até o EOF, com `flush` a cada bloco: o stdout do Rust é por linha,
/// e um frame do protocolo não termina em quebra de linha.
fn pump(from: &mut impl std::io::Read, to: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&buf[..n])?;
        to.flush()?;
    }
}

/// O stderr do daemon que já saiu, numa linha e com teto: é o motivo real
/// (pasta recusada, trava, etc.).
fn child_stderr(child: &mut std::process::Child) -> String {
    use std::io::Read;

    let mut text = String::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(4096).read_to_string(&mut text);
    }
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        "sem mensagem".into()
    } else {
        line
    }
}

/// `exe _daemon --socket <socket>` em sessão própria: não recebe o SIGHUP
/// quando o `ssh` cai, e sem o stdin/stdout do `ssh` a conexão fecha sem
/// esperar por ele. O stderr vem num pipe só para ler o motivo se ele
/// morrer subindo; depois de publicar, o daemon o troca por `/dev/null`
/// (`run`). Quem chamou sai logo; o `init` colhe o daemon.
fn start_daemon(exe: &Path, socket: &Path) -> Result<std::process::Child, String> {
    use std::os::unix::process::CommandExt;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("_daemon")
        .arg("--socket")
        .arg(socket)
        .current_dir("/")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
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
    cmd.spawn().map_err(|e| e.to_string())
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
            also: None,
            account: None,
            login_home: None,
        })
        .unwrap();
        assert_eq!(
            line,
            r#"{"socket":"/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock","v":6,"app":"2.0.0","pid":4242}"#
        );
    }

    /// A conta vai achatada na mesma linha (R2, decisão 9).
    #[test]
    fn ensured_json_carries_the_account_flat() {
        let line = serde_json::to_string(&Ensured {
            socket: "/tmp/s.sock".into(),
            v: 6,
            app: "2.0.0".into(),
            pid: 1,
            also: None,
            account: Some(Account {
                user: "u".into(),
                home: "/home/u".into(),
                shell: "/bin/bash".into(),
            }),
            login_home: Some("/home/u".into()),
        })
        .unwrap();
        assert_eq!(
            line,
            r#"{"socket":"/tmp/s.sock","v":6,"app":"2.0.0","pid":1,"user":"u","home":"/home/u","shell":"/bin/bash","login_home":"/home/u"}"#
        );
    }

    /// A conta é a do uid de quem roda, lida do `passwd`.
    #[test]
    fn account_is_the_current_uid() {
        let account = account().expect("conta legível");
        assert!(account.home.starts_with('/'), "{account:?}");
        assert!(account.shell.starts_with('/'), "{account:?}");
        assert!(!account.user.is_empty());
    }

    /// A ponte repassa nos dois sentidos e termina quando a entrada fecha
    /// (meia-volta no socket, o outro lado fecha).
    #[test]
    fn bridge_pumps_both_ways_until_input_closes() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::Builder::new()
            .prefix("tpb")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().join("e.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        // Eco: devolve tudo e fecha no EOF.
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut all = Vec::new();
            conn.read_to_end(&mut all).unwrap();
            conn.write_all(&all).unwrap();
        });
        let mut out = Vec::new();
        bridge(
            &socket,
            std::io::Cursor::new(b"frame\0sem quebra".to_vec()),
            &mut out,
        )
        .unwrap();
        assert_eq!(out, b"frame\0sem quebra");
    }

    #[test]
    fn bridge_refuses_relative_and_missing_sockets() {
        let err = bridge(Path::new("rel.sock"), std::io::empty(), std::io::sink()).unwrap_err();
        assert!(err.contains("absoluto"), "{err}");
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = bridge(
            &dir.path().join("x.sock"),
            std::io::empty(),
            std::io::sink(),
        )
        .unwrap_err();
        assert!(err.contains("não existe"), "{err}");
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
