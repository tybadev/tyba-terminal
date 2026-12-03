//! `hello` e lista das sessões do daemon remoto (bloco R1.6), só leitura:
//! nada se instala, nenhuma sessão nasce nem morre.
//!
//! 1. `locate` tem que dar `Ready`; qualquer outro resultado volta como está.
//! 2. O binário que o `locate` conferiu (o mesmo caminho, `$HOME/...` entre
//!    aspas) roda `_remote ensure` pelo master, com prazo, `killpg` e saída
//!    capada; a linha JSON é lida sem tolerância.
//! 3. `stream_forward` do socket que o `ensure` disse, `hello` e `list` pelo
//!    socket local, e o encaminhamento desfeito em todo caminho (guarda com
//!    `Drop`).
//!
//! Servidor com `AllowStreamLocalForwarding no`: o `-O forward` sai 0 e a
//! recusa só aparece como EOF antes do `hello` (gate do #505). Como o daemon
//! recém-achado pode ter saído por ociosidade entre o `ensure` e a conexão
//! (nota do #504), o primeiro EOF refaz o `ensure` uma vez; o segundo troca
//! para a ponte por stdio ([`super::bridge`], decisão 6), com o mesmo
//! binário conferido e o socket do último `ensure`; a ponte que fecha antes
//! do `hello` refaz o `ensure` uma vez. Só se a segunda ponte também fechar
//! o erro é [`HelloListError::StreamLocalRefused`].
//!
//! Tudo que vem do host é dado não confiável: o `pid` do `ensure`, do
//! `hello` e de cada PTY nunca sai daqui nem entra em kill ou comparação; o
//! `meta` (com o `TYBA_PANE_TOKEN`) é descartado; texto remoto em erro passa
//! pela redação antes de chegar ao webview. Aqui não se varre a pasta
//! privada local: o socket encaminhado é só o caminho que o `stream_forward`
//! devolveu.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tyba_ptyd::protocol::{read_frame, write_frame, Frame, PtyInfo, Reply, Request};
use uuid::Uuid;

use super::locate::{self, LocateError, Located, Target};
use crate::error::AppError;
use crate::ssh::stream_forward::{self, StreamForward, StreamForwardError};

/// Uma linha, sem aspas simples nem barra invertida (passa por qualquer
/// shell de login, como o script do `locate`). `$1` é o caminho relativo que
/// o `locate` conferiu; o `$HOME` é o mesmo que o script dele leu.
const ENSURE_SCRIPT: &str =
    "case $HOME in /*) ;; *) exit 3;; esac; exec \"$HOME/$1\" _remote ensure";

/// Teto da conversa inteira com o daemon pelo socket encaminhado (connect,
/// `hello` e `list`), com a latência do SSH: um daemon hostil que pinga um
/// byte por vez não segura o comando além disto.
const TALK_DEADLINE: Duration = Duration::from_secs(20);

/// O que volta ao webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HelloList {
    /// O `locate` não deu `Ready`: nada foi executado no host.
    NotReady { located: Located },
    /// O daemon atendeu.
    Listed {
        v: u32,
        app: String,
        sessions: Vec<RemoteSession>,
    },
}

/// Uma sessão do daemon remoto, sem `pid` nem `meta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteSession {
    pub id: Uuid,
    pub cols: u16,
    pub rows: u16,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub attached: bool,
}

impl From<PtyInfo> for RemoteSession {
    fn from(info: PtyInfo) -> Self {
        Self {
            id: info.id,
            cols: info.cols,
            rows: info.rows,
            alive: info.exited.is_none(),
            exit_code: info.exited.flatten(),
            attached: info.attached,
        }
    }
}

#[derive(Debug)]
pub enum HelloListError {
    /// O `locate` não conseguiu responder.
    Locate(LocateError),
    /// O `_remote ensure` falhou, estourou o prazo ou respondeu fora do
    /// formato.
    Ensure(LocateError),
    Forward(StreamForwardError),
    /// EOF antes do `hello`, duas vezes: o servidor recusa encaminhar socket
    /// Unix (`AllowStreamLocalForwarding no`); e a ponte por stdio também
    /// fechou antes do `hello`. `bridge` é a última linha do stderr dela
    /// (texto do host, redigido no [`Self::to_app_error`]).
    StreamLocalRefused {
        bridge: String,
    },
    /// O daemon atendeu e o `hello`/`list` falhou.
    Daemon(String),
}

impl std::fmt::Display for HelloListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locate(e) => write!(f, "{e}"),
            Self::Ensure(e) => write!(f, "falha ao achar o daemon no host: {e}"),
            Self::Forward(e) => write!(f, "{e}"),
            Self::StreamLocalRefused { bridge } => write!(
                f,
                "o servidor SSH recusa encaminhar o socket do daemon \
                 (AllowStreamLocalForwarding no) e a ponte por stdio também \
                 falhou ({bridge}). Peça ao administrador para liberar o \
                 encaminhamento"
            ),
            Self::Daemon(e) => write!(f, "o daemon do host não respondeu como esperado: {e}"),
        }
    }
}

impl std::error::Error for HelloListError {}

impl HelloListError {
    fn code(&self) -> &'static str {
        match self {
            Self::Locate(_) => "remote.locate_failed",
            Self::Ensure(_) => "remote.ensure_failed",
            Self::Forward(_) => "remote.forward_failed",
            Self::StreamLocalRefused { .. } => "remote.stream_local_refused",
            Self::Daemon(_) => "remote.daemon_failed",
        }
    }

    /// Para o webview: o texto (que pode trazer stderr do host) redigido.
    pub fn to_app_error(&self) -> AppError {
        if let Self::Locate(LocateError::Session(err)) = self {
            return err.clone();
        }
        AppError::new(self.code()).with(
            "detail",
            crate::session::redact::redact(&self.to_string()).into_owned(),
        )
    }
}

/// A linha do `_remote ensure`. O `pid` é lido só para a linha bater com o
/// formato; nunca é usado.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ensured {
    socket: String,
    v: u32,
    app: String,
    #[serde(rename = "pid")]
    _pid: u32,
}

fn bad_ensure(detail: impl Into<String>) -> HelloListError {
    HelloListError::Ensure(LocateError::Malformed {
        detail: detail.into(),
    })
}

/// Versão do app: o que cabe num nome de arquivo, curta.
fn safe_app_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// Uma linha JSON, a quebra final e nada mais.
fn parse_ensure(raw: &[u8]) -> Result<Ensured, HelloListError> {
    let text = std::str::from_utf8(raw).map_err(|_| bad_ensure("saída não é UTF-8"))?;
    let line = text
        .strip_suffix('\n')
        .filter(|l| !l.contains('\n'))
        .ok_or_else(|| bad_ensure("a saída não é uma linha só"))?;
    let ensured: Ensured =
        serde_json::from_str(line).map_err(|e| bad_ensure(format!("JSON do ensure: {e}")))?;
    stream_forward::validate_remote_socket(&ensured.socket)
        .map_err(|e| bad_ensure(e.to_string()))?;
    if !safe_app_version(&ensured.app) {
        return Err(bad_ensure("versão do app fora do formato"));
    }
    Ok(ensured)
}

fn ensure_command(path: &str) -> String {
    use crate::files::remote::sftpwire::sh_quote;
    format!(
        "sh -c {} tyba-ensure {}",
        sh_quote(ENSURE_SCRIPT),
        sh_quote(path)
    )
}

/// Onde e como falar com o host. Os testes trocam o `ssh` e a pasta.
pub(crate) struct Env<'a> {
    pub make: &'a dyn Fn() -> Command,
    /// A pasta privada onde o socket encaminhado mora.
    pub forward_dir: &'a Path,
    pub version: &'a str,
    pub deadline: Duration,
    /// Teto da conversa com o daemon ([`TALK_DEADLINE`]).
    pub talk_deadline: Duration,
}

/// O encaminhamento de pé; sai de cena com `-O cancel` em todo caminho.
struct Forwarded<'a> {
    env: &'a Env<'a>,
    fwd: Option<StreamForward>,
}

impl<'a> Forwarded<'a> {
    fn open(env: &'a Env<'a>, alias: &str, remote: &str) -> Result<Self, HelloListError> {
        let fwd = stream_forward::forward_in(env.make, env.forward_dir, alias, remote)
            .map_err(HelloListError::Forward)?;
        Ok(Self {
            env,
            fwd: Some(fwd),
        })
    }

    fn local(&self) -> &Path {
        &self.fwd.as_ref().expect("até o drop").local
    }
}

impl Drop for Forwarded<'_> {
    fn drop(&mut self) {
        if let Some(fwd) = self.fwd.take() {
            // Falhando, o socket fica e o próximo forward o limpa (#505).
            let _ = stream_forward::cancel_in(self.env.make, self.env.forward_dir, fwd);
        }
    }
}

/// Como a conversa com o daemon acabou mal.
#[derive(Debug)]
enum Talk {
    /// Fechou antes do `hello`.
    Eof,
    Failed(String),
}

fn is_eof(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
    )
}

/// `os`/`arch` do `Unsupported` vêm do `uname` remoto: texto do host,
/// redigido antes de ir ao webview.
fn for_webview(located: Located) -> Located {
    use crate::session::redact::redact;
    match located {
        Located::Unsupported { os, arch } => Located::Unsupported {
            os: redact(&os).into_owned(),
            arch: redact(&arch).into_owned(),
        },
        other => other,
    }
}

/// O socket com um prazo para a conversa inteira: antes de cada leitura ou
/// escrita, o timeout do socket vira o que resta do prazo.
struct Deadlined<'a> {
    stream: &'a UnixStream,
    until: Instant,
}

impl Deadlined<'_> {
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "o daemon não respondeu no prazo",
            ));
        }
        Ok(left)
    }
}

impl Read for Deadlined<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.left()?))?;
        (&mut &*self.stream).read(buf)
    }
}

impl Write for Deadlined<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        (&mut &*self.stream).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&mut &*self.stream).flush()
    }
}

/// Conecta no socket encaminhado. O peer local é o `ssh` (ou quem o socket
/// encaminhado é): tem de ser do dono.
fn connect(socket: &Path) -> Result<UnixStream, Talk> {
    let stream = UnixStream::connect(socket).map_err(|e| Talk::Failed(e.to_string()))?;
    let own_uid = unsafe { libc::getuid() };
    let trusted = crate::hook_ipc::peercred::peer_cred(&stream)
        .is_some_and(|cred| crate::hook_ipc::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err(Talk::Failed(
            "o socket encaminhado não é deste usuário".into(),
        ));
    }
    Ok(stream)
}

/// `hello` na versão que o `ensure` disse (o `hello` e o `list` não mudam
/// de forma incompatível entre versões) e `list`, tudo dentro de `limit`.
/// Nada mais vai ao daemon. `stream` é o socket encaminhado ou a ponta da
/// ponte por stdio.
fn hello_and_list(stream: &UnixStream, v: u32, limit: Duration) -> Result<Vec<PtyInfo>, Talk> {
    let until = Instant::now() + limit;
    let failed = |e: std::io::Error| Talk::Failed(e.to_string());
    let mut out = Deadlined { stream, until };
    let mut input = std::io::BufReader::new(Deadlined { stream, until });

    let eof_or = |e: std::io::Error| if is_eof(&e) { Talk::Eof } else { failed(e) };
    write_frame(&mut out, &Frame::new(Request::Hello { v })).map_err(eof_or)?;
    match read_frame::<Reply>(&mut input).map_err(eof_or)? {
        None => return Err(Talk::Eof),
        Some(Frame {
            header: Reply::HelloOk { v: got, .. },
            ..
        }) if got == v => {}
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => return Err(Talk::Failed(message)),
        Some(_) => return Err(Talk::Failed("resposta inesperada ao hello".into())),
    }

    const SEQ: u64 = 1;
    write_frame(&mut out, &Frame::new(Request::List { seq: SEQ })).map_err(failed)?;
    match read_frame::<Reply>(&mut input).map_err(failed)? {
        Some(Frame {
            header: Reply::Ptys { seq: SEQ, ptys },
            ..
        }) => Ok(ptys),
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => Err(Talk::Failed(message)),
        None => Err(Talk::Failed("o daemon fechou a conexão no list".into())),
        Some(_) => Err(Talk::Failed("resposta inesperada ao list".into())),
    }
}

pub(crate) fn hello_list_with(
    env: &Env<'_>,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<HelloList, HelloListError> {
    let located = locate::locate_with(env.make, alias, env.version, expected, env.deadline)
        .map_err(HelloListError::Locate)?;
    let path = match &located {
        Located::Ready { path, .. } => path.clone(),
        _ => {
            return Ok(HelloList::NotReady {
                located: for_webview(located),
            })
        }
    };
    let mut retried = false;
    loop {
        let ensured = ensure(env, alias, &path)?;
        let forwarded = Forwarded::open(env, alias, &ensured.socket)?;
        let talk = connect(forwarded.local())
            .and_then(|stream| hello_and_list(&stream, ensured.v, env.talk_deadline));
        match talk {
            Ok(ptys) => return Ok(listed(ensured, ptys)),
            // O daemon pode ter saído por ociosidade logo depois do
            // `ensure`: mais uma volta, com o encaminhamento refeito.
            Err(Talk::Eof) if !retried => retried = true,
            Err(Talk::Eof) => {
                drop(forwarded);
                return via_bridge(env, alias, &path, ensured);
            }
            Err(Talk::Failed(e)) => return Err(HelloListError::Daemon(e)),
        }
    }
}

fn listed(ensured: Ensured, ptys: Vec<PtyInfo>) -> HelloList {
    HelloList::Listed {
        v: ensured.v,
        app: ensured.app,
        sessions: ptys.into_iter().map(RemoteSession::from).collect(),
    }
}

/// `_remote ensure` no binário conferido, com prazo, e a linha conferida.
fn ensure(env: &Env<'_>, alias: &str, path: &str) -> Result<Ensured, HelloListError> {
    let raw = locate::run_in(env.make, alias, &ensure_command(path), env.deadline)
        .map_err(HelloListError::Ensure)?;
    parse_ensure(&raw)
}

/// Plano B: o servidor recusou o encaminhamento duas vezes. A mesma conversa
/// (com o mesmo prazo) pela ponte por stdio; a ponte sai com o grupo no
/// `Drop`. O `ensure` não estica a vida do daemon (gate do #511): ele pode
/// sair por ociosidade logo antes da ponte conectar, e a ponte fecha antes
/// do `hello`. Então, no primeiro EOF, mais um `ensure` e mais uma ponte;
/// só o segundo EOF é [`HelloListError::StreamLocalRefused`].
fn via_bridge(
    env: &Env<'_>,
    alias: &str,
    path: &str,
    mut ensured: Ensured,
) -> Result<HelloList, HelloListError> {
    let mut retried = false;
    loop {
        let bridge =
            super::bridge::Bridge::open(env.make, alias, path, &ensured.socket).map_err(|e| {
                HelloListError::StreamLocalRefused {
                    bridge: e.to_string(),
                }
            })?;
        match hello_and_list(bridge.stream(), ensured.v, env.talk_deadline) {
            Ok(ptys) => return Ok(listed(ensured, ptys)),
            Err(Talk::Eof) if !retried => {
                retried = true;
                drop(bridge);
                ensured = ensure(env, alias, path)?;
            }
            Err(Talk::Eof) => {
                return Err(HelloListError::StreamLocalRefused {
                    bridge: bridge.finish(),
                })
            }
            Err(Talk::Failed(e)) => return Err(HelloListError::Daemon(e)),
        }
    }
}

/// O daemon do TYBA no host `alias`: acha (sem instalar), garante que está
/// de pé, e lista as sessões dele. `expected` é o sha256 do `tyba-ptyd` de
/// cada alvo, como no [`locate::locate`].
pub fn hello_list(
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<HelloList, HelloListError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| HelloListError::Locate(LocateError::Session(e)))?;
    let dir = stream_forward::daemon_dir().map_err(HelloListError::Forward)?;
    hello_list_with(
        &Env {
            make: &crate::ssh::command::std_command,
            forward_dir: &dir,
            version: tyba_ptyd::VERSION,
            deadline: locate::DEADLINE,
            talk_deadline: TALK_DEADLINE,
        },
        alias,
        expected,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tyba_ptyd::protocol::{Opaque, Sweep, PROTOCOL_VERSION};

    /// O master falso: liga o socket local e repassa cada conexão ao socket
    /// "remoto" (`relay`), fecha toda conexão na hora (`eof`, a recusa do
    /// servidor) ou só a primeira (`eof-once`, o daemon que saiu ocioso).
    const RELAY: &str = r#"
import os, socket, sys, threading
local, remote, mode, flag = sys.argv[1:5]
s = socket.socket(socket.AF_UNIX)
s.bind(local)
s.listen(8)
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d:
                break
            b.sendall(d)
    except OSError:
        pass
    try:
        b.shutdown(socket.SHUT_WR)
    except OSError:
        pass
while True:
    c, _ = s.accept()
    if mode == "eof" or (mode == "eof-once" and not os.path.exists(flag)):
        open(flag, "w").close()
        c.close()
        continue
    r = socket.socket(socket.AF_UNIX)
    r.connect(remote)
    threading.Thread(target=pipe, args=(c, r), daemon=True).start()
    threading.Thread(target=pipe, args=(r, c), daemon=True).start()
"#;

    /// A ponte falsa do lado "remoto": stdin → socket e socket → stdout até
    /// um lado fechar, como o `tyba-ptyd _remote bridge`.
    const BRIDGE: &str = r#"
import os, socket, sys, threading
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
def up():
    while True:
        d = os.read(0, 65536)
        if not d:
            break
        s.sendall(d)
    try:
        s.shutdown(socket.SHUT_WR)
    except OSError:
        pass
threading.Thread(target=up, daemon=True).start()
out = sys.stdout.buffer
while True:
    d = s.recv(65536)
    if not d:
        break
    out.write(d)
    out.flush()
"#;

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Pasta privada curta: o `sun_path` não cabe no `TMPDIR` do macOS.
    fn short_dir(prefix: &str) -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .unwrap();
        chmod(dir.path(), 0o700);
        dir
    }

    /// Um daemon de verdade (o servidor do `tyba-ptyd`) numa pasta de teste.
    struct Daemon {
        dir: tempfile::TempDir,
        server: Arc<tyba_ptyd::server::Server>,
    }

    impl Daemon {
        fn start() -> Self {
            let dir = short_dir("thd");
            let published = tyba_ptyd::endpoint::publish(&dir.path().join("d.sock")).unwrap();
            let host = Arc::new(tyba_ptyd::host::Host::new());
            let server = tyba_ptyd::server::Server::new(host);
            let serving = Arc::clone(&server);
            std::thread::spawn(move || serving.serve(&published.listener));
            Self { dir, server }
        }

        fn socket(&self) -> PathBuf {
            self.dir.path().join("d.sock")
        }

        /// Uma conexão crua, com `hello` feito.
        fn client(&self) -> (UnixStream, std::io::BufReader<UnixStream>) {
            let out = UnixStream::connect(self.socket()).unwrap();
            out.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut input = std::io::BufReader::new(out.try_clone().unwrap());
            let mut w = &out;
            write_frame(
                &mut w,
                &Frame::new(Request::Hello {
                    v: PROTOCOL_VERSION,
                }),
            )
            .unwrap();
            let reply = read_frame::<Reply>(&mut input).unwrap().unwrap().header;
            assert!(matches!(reply, Reply::HelloOk { .. }), "{reply:?}");
            (out, input)
        }

        /// Uma sessão com o token do pane no `meta`, como o app grava.
        fn spawn_with_token(&self, token: &str) -> Uuid {
            let (out, mut input) = self.client();
            let id = Uuid::new_v4();
            let mut w = &out;
            write_frame(
                &mut w,
                &Frame::new(Request::Spawn {
                    seq: 1,
                    id,
                    argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                    env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                    cwd: None,
                    cols: 80,
                    rows: 24,
                    meta: Some(Opaque(format!("TYBA_PANE_TOKEN={token}"))),
                    sweep: Sweep::Never,
                }),
            )
            .unwrap();
            let reply = read_frame::<Reply>(&mut input).unwrap().unwrap().header;
            assert!(matches!(reply, Reply::Spawned { .. }), "{reply:?}");
            id
        }

        fn kill(&self, id: Uuid) {
            let (out, mut input) = self.client();
            let mut w = &out;
            write_frame(&mut w, &Frame::new(Request::Kill { seq: 1, id })).unwrap();
            let _ = read_frame::<Reply>(&mut input);
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            self.server.stop(&self.socket());
        }
    }

    /// O host falso: o `ssh` roda o comando remoto com `sh` local num
    /// `$HOME` de teste e faz o `-O forward|cancel` com o [`RELAY`]. O
    /// "binário" instalado imprime a linha de `ensure-out`.
    struct FakeHost {
        home: tempfile::TempDir,
        state: tempfile::TempDir,
        forward_dir: tempfile::TempDir,
        ssh: PathBuf,
        binary_sha: [u8; 32],
        talk_deadline: Duration,
    }

    impl FakeHost {
        fn new(mode: &str) -> Self {
            let home = tempfile::tempdir().unwrap();
            chmod(home.path(), 0o700);
            let state = tempfile::tempdir().unwrap();
            let s = state.path();
            std::fs::write(s.join("relay.py"), RELAY).unwrap();
            std::fs::write(s.join("mode"), mode).unwrap();
            let ssh = s.join("fake-ssh");
            std::fs::write(
                &ssh,
                format!(
                    "#!/bin/sh\n\
                     S='{s}'\n\
                     printf '%s\\n' \"$*\" >> \"$S/argv\"\n\
                     if [ \"$1\" = -O ]; then\n\
                       spec=$4; l=${{spec%%:*}}; r=${{spec#*:}}\n\
                       if [ \"$2\" = forward ]; then\n\
                         python3 \"$S/relay.py\" \"$l\" \"$r\" \"$(cat \"$S/mode\")\" \"$S/eof-flag\" \
                           </dev/null >/dev/null 2>&1 &\n\
                         echo $! > \"$S/relay.pid\"\n\
                         i=0; while [ ! -S \"$l\" ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done\n\
                       elif [ -f \"$S/relay.pid\" ]; then\n\
                         kill \"$(cat \"$S/relay.pid\")\" 2>/dev/null; rm -f \"$S/relay.pid\"\n\
                       fi\n\
                       exit 0\n\
                     fi\n\
                     for a; do last=$a; done\n\
                     HOME='{home}' exec /bin/sh -c \"$last\"\n",
                    s = s.display(),
                    home = home.path().display()
                ),
            )
            .unwrap();
            chmod(&ssh, 0o755);

            let install = home.path().join(locate::REMOTE_INSTALL_DIR);
            std::fs::create_dir_all(&install).unwrap();
            chmod(&home.path().join(".tyba"), 0o700);
            chmod(&install, 0o700);
            std::fs::write(s.join("bridge.py"), BRIDGE).unwrap();
            // `_remote ensure` imprime `ensure-out`; `_remote bridge` faz o
            // papel do `tyba-ptyd` (testado de verdade no crate) com o
            // [`BRIDGE`], ou falha com `bridge-fail` no stderr (sempre, ou
            // só a primeira vez com `bridge-fail-once`: o daemon que saiu
            // ocioso logo antes), ou trava com `bridge-hang`. Cada modo anota
            // o argv em `<modo>-argv`.
            let binary = format!(
                "#!/bin/sh\n\
                 S='{s}'\n\
                 printf '%s\\n' \"$*\" >> \"$S/$2-argv\"\n\
                 if [ \"$2\" = bridge ]; then\n\
                   [ -f \"$S/bridge-fail-once\" ] && {{ rm \"$S/bridge-fail-once\"; \
                 echo 'tyba-ptyd: Connection refused' >&2; exit 1; }}\n\
                   [ -f \"$S/bridge-fail\" ] && {{ cat \"$S/bridge-fail\" >&2; exit 1; }}\n\
                   [ -f \"$S/bridge-hang\" ] && exec sleep 30\n\
                   exec python3 \"$S/bridge.py\" \"$4\"\n\
                 fi\n\
                 cat \"$S/ensure-out\"\n",
                s = s.display()
            );
            let binary_sha = Sha256::digest(binary.as_bytes()).into();
            Self {
                home,
                state,
                forward_dir: short_dir("thf"),
                ssh,
                binary_sha,
                talk_deadline: TALK_DEADLINE,
            }
            .with_binary(&binary)
        }

        fn candidate(&self) -> PathBuf {
            self.home
                .path()
                .join(locate::candidate_path("9.9.9").unwrap())
        }

        fn with_binary(self, body: &str) -> Self {
            let path = self.candidate();
            std::fs::write(&path, body).unwrap();
            chmod(&path, 0o755);
            self
        }

        fn without_binary(self) -> Self {
            std::fs::remove_file(self.candidate()).unwrap();
            self
        }

        fn ensure_out(&self, line: &str) {
            std::fs::write(self.state.path().join("ensure-out"), line).unwrap();
        }

        fn ensure_says(&self, socket: &Path, app: &str) {
            self.ensure_out(&format!(
                "{{\"socket\":\"{}\",\"v\":{PROTOCOL_VERSION},\"app\":\"{app}\",\"pid\":4242}}\n",
                socket.display()
            ));
        }

        fn run(&self) -> Result<HelloList, HelloListError> {
            let ssh = self.ssh.clone();
            let sha = self.binary_sha;
            hello_list_with(
                &Env {
                    make: &move || Command::new(&ssh),
                    forward_dir: self.forward_dir.path(),
                    version: "9.9.9",
                    deadline: Duration::from_secs(20),
                    talk_deadline: self.talk_deadline,
                },
                "host-de-teste",
                &move |_| Some(sha),
            )
        }

        fn lines(&self, name: &str) -> Vec<String> {
            std::fs::read_to_string(self.state.path().join(name))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn ensures(&self) -> usize {
            self.lines("ensure-argv").len()
        }

        fn bridges(&self) -> usize {
            self.lines("bridge-argv").len()
        }

        fn bridge_fails_with(&self, stderr: &str) {
            std::fs::write(self.state.path().join("bridge-fail"), stderr).unwrap();
        }

        fn forwards(&self) -> usize {
            self.lines("argv")
                .iter()
                .filter(|l| l.starts_with("-O forward"))
                .count()
        }

        /// Todo `-O forward` teve o `-O cancel` dele: nenhum relay de pé e
        /// nenhum socket local sobrando.
        fn assert_forward_undone(&self) {
            let argv = self.lines("argv");
            assert!(
                argv.last().is_some_and(|l| l.starts_with("-O cancel")),
                "o último passo é o cancel: {argv:?}"
            );
            assert!(!self.state.path().join("relay.pid").exists());
            let left: Vec<_> = std::fs::read_dir(self.forward_dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert!(left.is_empty(), "socket local sobrando: {left:?}");
        }
    }

    #[test]
    fn lista_as_sessoes_sem_pid_nem_token_e_desfaz_o_forward() {
        let daemon = Daemon::start();
        let token = "token-sintetico-de-teste";
        let id = daemon.spawn_with_token(token);
        let host = FakeHost::new("relay");
        host.ensure_says(&daemon.socket(), "9.9.9");

        let got = host.run();
        daemon.kill(id);
        let got = got.unwrap();

        match &got {
            HelloList::Listed { v, app, sessions } => {
                assert_eq!(*v, PROTOCOL_VERSION);
                assert_eq!(app, "9.9.9");
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].id, id);
                assert!(sessions[0].alive);
            }
            other => panic!("{other:?}"),
        }
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains(token), "{json}");
        assert!(!json.contains("TYBA_PANE_TOKEN"), "{json}");
        assert!(!json.contains("pid") && !json.contains("meta"), "{json}");

        assert_eq!(host.lines("ensure-argv"), vec!["_remote ensure"]);
        let exec = host
            .lines("argv")
            .into_iter()
            .find(|l| l.contains("tyba-ensure"))
            .expect("o ensure passou pelo ssh");
        assert!(
            exec.contains("-- host-de-teste sh -c "),
            "-- antes do alias: {exec}"
        );
        assert!(
            exec.ends_with(" tyba-ensure '.tyba/remote-server/tyba-ptyd-9.9.9'"),
            "o caminho que o locate conferiu: {exec}"
        );
        assert_eq!(host.forwards(), 1);
        host.assert_forward_undone();
    }

    /// Servidor sem StreamLocal: o forward sempre dá EOF, e a ponte por
    /// stdio, com o binário conferido e o socket do `ensure`, lista.
    #[test]
    fn forward_sempre_eof_cai_na_ponte_e_lista() {
        let daemon = Daemon::start();
        let token = "token-sintetico-de-teste";
        let id = daemon.spawn_with_token(token);
        let host = FakeHost::new("eof");
        host.ensure_says(&daemon.socket(), "9.9.9");

        let got = host.run();
        daemon.kill(id);
        let got = got.unwrap();

        match &got {
            HelloList::Listed { v, app, sessions } => {
                assert_eq!(*v, PROTOCOL_VERSION);
                assert_eq!(app, "9.9.9");
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].id, id);
            }
            other => panic!("{other:?}"),
        }
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains(token), "{json}");
        assert!(!json.contains("pid") && !json.contains("meta"), "{json}");

        assert_eq!(host.ensures(), 2, "o ensure refeito uma vez");
        assert_eq!(host.forwards(), 2);
        assert_eq!(host.bridges(), 1, "a ponte, uma vez");
        assert_eq!(
            host.lines("bridge-argv"),
            vec![format!(
                "_remote bridge --socket {}",
                daemon.socket().display()
            )]
        );
        let exec = host
            .lines("argv")
            .into_iter()
            .find(|l| l.contains("tyba-bridge"))
            .expect("a ponte passou pelo ssh");
        assert!(
            exec.contains("-- host-de-teste sh -c "),
            "-- antes do alias: {exec}"
        );
        assert!(
            exec.ends_with(&format!(
                " tyba-bridge '.tyba/remote-server/tyba-ptyd-9.9.9' '{}'",
                daemon.socket().display()
            )),
            "o caminho que o locate conferiu e o socket do ensure: {exec}"
        );
        let argv = host.lines("argv");
        assert!(
            argv[argv.len() - 2].starts_with("-O cancel") && argv[argv.len() - 1] == exec,
            "o forward foi desfeito antes da ponte: {argv:?}"
        );
        assert!(!host.state.path().join("relay.pid").exists());
    }

    /// O daemon saiu ocioso logo antes da ponte conectar (a primeira ponte
    /// vê `Connection refused`): mais um `ensure`, mais uma ponte, e lista.
    #[test]
    fn primeira_ponte_sem_daemon_refaz_o_ensure_e_lista() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof");
        host.ensure_says(&daemon.socket(), "9.9.9");
        std::fs::write(host.state.path().join("bridge-fail-once"), "").unwrap();

        let got = host.run().unwrap();

        assert!(matches!(got, HelloList::Listed { .. }), "{got:?}");
        assert_eq!(host.ensures(), 3, "mais um ensure antes da segunda ponte");
        assert_eq!(host.forwards(), 2);
        assert_eq!(host.bridges(), 2);
    }

    #[test]
    fn forward_e_ponte_recusados_e_stream_local_refused_redigido() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof");
        host.ensure_says(&daemon.socket(), "9.9.9");
        host.bridge_fails_with("tyba-ptyd: recusado sk-abcdef1234567890ABCDEFghijkl\n");

        let err = host.run().unwrap_err();

        assert!(
            matches!(&err, HelloListError::StreamLocalRefused { bridge } if bridge.contains("recusado")),
            "{err:?}"
        );
        assert_eq!(host.ensures(), 3, "mais um ensure antes da segunda ponte");
        assert_eq!(host.forwards(), 2);
        assert_eq!(host.bridges(), 2, "a ponte refeita uma vez só");
        let app = err.to_app_error();
        assert_eq!(app.code, "remote.stream_local_refused");
        assert!(app.params["detail"].contains("AllowStreamLocalForwarding"));
        assert!(app.params["detail"].contains("recusado"), "{app:?}");
        assert!(!app.params["detail"].contains("sk-abcdef"), "{app:?}");
    }

    /// O `ssh` da ponte (e o que ele subiu no grupo) sai no `Drop`.
    #[test]
    fn ponte_derruba_o_grupo_do_ssh_no_drop() {
        let host = FakeHost::new("relay");
        std::fs::write(host.state.path().join("bridge-hang"), "").unwrap();
        let ssh = host.ssh.clone();
        let make = move || Command::new(&ssh);
        let bridge = super::super::bridge::Bridge::open(
            &make,
            "host-de-teste",
            ".tyba/remote-server/tyba-ptyd-9.9.9",
            "/tmp/tyba-teste/d.sock",
        )
        .unwrap();
        let pgid = bridge.pid() as libc::pid_t;
        let started = Instant::now();
        while host.bridges() == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "a ponte não subiu"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: sinal 0 só pergunta se o grupo existe.
        assert_eq!(unsafe { libc::killpg(pgid, 0) }, 0, "o grupo está de pé");

        drop(bridge);

        let started = Instant::now();
        while unsafe { libc::killpg(pgid, 0) } == 0 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "o grupo da ponte sobreviveu ao drop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn um_eof_so_refaz_o_ensure_e_lista() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof-once");
        host.ensure_says(&daemon.socket(), "9.9.9");

        let got = host.run().unwrap();

        assert!(matches!(got, HelloList::Listed { .. }), "{got:?}");
        assert_eq!(host.ensures(), 2);
        assert_eq!(host.forwards(), 2);
        host.assert_forward_undone();
    }

    #[test]
    fn saida_do_ensure_fora_do_formato_e_erro_sem_forward() {
        let host = FakeHost::new("relay");
        host.ensure_out("isto não é json\n");

        let err = host.run().unwrap_err();

        assert!(
            matches!(err, HelloListError::Ensure(LocateError::Malformed { .. })),
            "{err:?}"
        );
        assert_eq!(host.forwards(), 0);
        assert_eq!(err.to_app_error().code, "remote.ensure_failed");
    }

    #[test]
    fn locate_que_nao_e_ready_volta_como_esta_sem_executar_nada() {
        let host = FakeHost::new("relay").without_binary();

        let got = host.run().unwrap();

        assert!(
            matches!(
                got,
                HelloList::NotReady {
                    located: Located::Missing { .. }
                }
            ),
            "{got:?}"
        );
        assert_eq!(host.ensures(), 0);
        assert_eq!(host.forwards(), 0);
    }

    #[test]
    fn binario_trocado_nao_roda() {
        let host = FakeHost::new("relay");
        let body = format!(
            "#!/bin/sh\necho x >> '{}/ensure-argv'\n",
            host.state.path().display()
        );
        let host = host.with_binary(&body);

        let got = host.run().unwrap();

        assert!(
            matches!(
                got,
                HelloList::NotReady {
                    located: Located::Mismatch { .. }
                }
            ),
            "{got:?}"
        );
        assert_eq!(host.ensures(), 0);
    }

    #[test]
    fn daemon_que_recusa_o_hello_e_erro_redigido_e_o_forward_sai() {
        let dir = short_dir("thr");
        let socket = dir.path().join("r.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut input = std::io::BufReader::new(conn.try_clone().unwrap());
            let _ = read_frame::<Request>(&mut input);
            let mut out = &conn;
            write_frame(
                &mut out,
                &Frame::new(Reply::Error {
                    seq: 0,
                    message: "recusado sk-abcdef1234567890ABCDEFghijkl".into(),
                }),
            )
            .unwrap();
        });
        let host = FakeHost::new("relay");
        host.ensure_says(&socket, "9.9.9");

        let err = host.run().unwrap_err();

        assert!(matches!(err, HelloListError::Daemon(_)), "{err:?}");
        let app = err.to_app_error();
        assert_eq!(app.code, "remote.daemon_failed");
        assert!(!app.params["detail"].contains("sk-abcdef"), "{app:?}");
        host.assert_forward_undone();
    }

    #[test]
    fn daemon_que_pinga_bytes_estoura_o_prazo_da_conversa() {
        let dir = short_dir("ths");
        let socket = dir.path().join("s.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut input = std::io::BufReader::new(conn.try_clone().unwrap());
            let _ = read_frame::<Request>(&mut input);
            // Um cabeçalho que nunca termina, um byte a cada 100 ms: bem
            // abaixo de qualquer timeout por leitura.
            let mut out = &conn;
            for b in [0u8, 0, 1, 0, 0, 0, 0, 0]
                .into_iter()
                .chain(std::iter::repeat(b'x'))
            {
                if out.write_all(&[b]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let mut host = FakeHost::new("relay");
        host.talk_deadline = Duration::from_secs(2);
        host.ensure_says(&socket, "9.9.9");

        let started = Instant::now();
        let err = host.run().unwrap_err();

        assert!(matches!(err, HelloListError::Daemon(_)), "{err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "{:?}",
            started.elapsed()
        );
        host.assert_forward_undone();
    }

    #[test]
    fn uname_remoto_vai_ao_webview_redigido() {
        let got = for_webview(Located::Unsupported {
            os: "AKIAIOSFODNN7EXAMPLE".into(),
            arch: "x86_64".into(),
        });
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains("AKIAIOSFODNN7EXAMPLE"), "{json}");
        assert!(json.contains("x86_64"), "{json}");
        let missing = Located::Missing {
            target: Target::LinuxX86_64,
        };
        assert_eq!(for_webview(missing.clone()), missing);
    }

    #[test]
    fn linha_do_ensure_estrita() {
        let ok = "{\"socket\":\"/tmp/x/d.sock\",\"v\":6,\"app\":\"1.2.3\",\"pid\":1}\n";
        assert!(parse_ensure(ok.as_bytes()).is_ok());
        for bad in [
            ok.trim_end().to_string(),
            format!("{ok}{ok}"),
            ok.replace("\"pid\":1", "\"pid\":1,\"x\":2"),
            ok.replace(",\"pid\":1", ""),
            ok.replace("/tmp/x/d.sock", "relativo.sock"),
            ok.replace("/tmp/x/d.sock", "/tmp/a:b"),
            ok.replace("1.2.3", "1.2.3; rm"),
            ok.replace("1.2.3", ""),
            ok.replace("\"pid\":1", "\"pid\":-1"),
        ] {
            assert!(parse_ensure(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn script_do_ensure_atravessa_qualquer_shell_de_login() {
        assert!(!ENSURE_SCRIPT.contains(['\'', '\\', '\n']));
        assert_eq!(
            ensure_command(".tyba/remote-server/tyba-ptyd-1"),
            format!("sh -c '{ENSURE_SCRIPT}' tyba-ensure '.tyba/remote-server/tyba-ptyd-1'")
        );
    }

    #[test]
    fn located_vai_ao_webview_com_a_forma_do_ipc_ts() {
        let json = serde_json::to_value(HelloList::NotReady {
            located: Located::Unsafe {
                target: Target::LinuxAarch64,
                path: "p".into(),
                component: locate::Component::InstallDir,
                reason: locate::UnsafeReason::NotOwned,
            },
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "state": "not_ready",
                "located": {
                    "state": "unsafe",
                    "target": "linux_aarch64",
                    "path": "p",
                    "component": "install_dir",
                    "reason": "not_owned"
                }
            })
        );
    }
}
