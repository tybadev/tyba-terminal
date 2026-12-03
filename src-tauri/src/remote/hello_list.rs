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
//! (nota do #504), o primeiro EOF refaz o `ensure` uma vez; o segundo é
//! [`HelloListError::StreamLocalRefused`].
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
        /// O caminho do socket no host, como o `ensure` disse (conferido por
        /// `validate_remote_socket`): onde o daemon mora e se o host tem
        /// linger ([`super::state::without_linger`]).
        socket: String,
        sessions: Vec<RemoteSession>,
    },
}

/// Uma sessão do daemon remoto, sem `pid` nem `meta`. `Deserialize`: a
/// última conferência fica guardada ([`super::state`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Unix (`AllowStreamLocalForwarding no`).
    StreamLocalRefused,
    /// O daemon atendeu e o `hello`/`list` falhou.
    Daemon(String),
}

impl std::fmt::Display for HelloListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locate(e) => write!(f, "{e}"),
            Self::Ensure(e) => write!(f, "falha ao achar o daemon no host: {e}"),
            Self::Forward(e) => write!(f, "{e}"),
            Self::StreamLocalRefused => f.write_str(
                "o servidor SSH recusa encaminhar o socket do daemon \
                 (AllowStreamLocalForwarding no). Peça ao administrador para \
                 liberar, ou use a ponte por stdio quando ela estiver disponível",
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
            Self::StreamLocalRefused => "remote.stream_local_refused",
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
    /// O daemon do remoto vivo ao lado do de mesa (Linux sem linger).
    #[serde(default)]
    also: Option<String>,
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
    for socket in std::iter::once(&ensured.socket).chain(&ensured.also) {
        stream_forward::validate_remote_socket(socket).map_err(|e| bad_ensure(e.to_string()))?;
    }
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

/// Um socket com `hello` feito, dentro do prazo da conversa.
struct Talking<'a> {
    out: Deadlined<'a>,
    input: std::io::BufReader<Deadlined<'a>>,
}

/// `hello` na versão que o `ensure` disse (o `hello`, o `list` e o `kill`
/// não mudam de forma incompatível entre versões), tudo dentro de `until`.
fn hello(stream: &UnixStream, v: u32, until: Instant) -> Result<Talking<'_>, Talk> {
    let failed = |e: std::io::Error| Talk::Failed(e.to_string());
    // O peer local é o `ssh` (ou quem o socket encaminhado é): do dono.
    let own_uid = unsafe { libc::getuid() };
    let trusted = crate::hook_ipc::peercred::peer_cred(stream)
        .is_some_and(|cred| crate::hook_ipc::peercred::is_trusted_peer(&cred, own_uid));
    if !trusted {
        return Err(Talk::Failed(
            "o socket encaminhado não é deste usuário".into(),
        ));
    }
    let mut out = Deadlined { stream, until };
    let mut input = std::io::BufReader::new(Deadlined { stream, until });

    let eof_or = |e: std::io::Error| if is_eof(&e) { Talk::Eof } else { failed(e) };
    write_frame(&mut out, &Frame::new(Request::Hello { v })).map_err(eof_or)?;
    match read_frame::<Reply>(&mut input).map_err(eof_or)? {
        None => Err(Talk::Eof),
        Some(Frame {
            header: Reply::HelloOk { v: got, .. },
            ..
        }) if got == v => Ok(Talking { out, input }),
        Some(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => Err(Talk::Failed(message)),
        Some(_) => Err(Talk::Failed("resposta inesperada ao hello".into())),
    }
}

impl Talking<'_> {
    fn list(&mut self, seq: u64) -> Result<Vec<PtyInfo>, Talk> {
        let failed = |e: std::io::Error| Talk::Failed(e.to_string());
        write_frame(&mut self.out, &Frame::new(Request::List { seq })).map_err(failed)?;
        match read_frame::<Reply>(&mut self.input).map_err(failed)? {
            Some(Frame {
                header: Reply::Ptys { seq: got, ptys },
                ..
            }) if got == seq => Ok(ptys),
            Some(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => Err(Talk::Failed(message)),
            None => Err(Talk::Failed("o daemon fechou a conexão no list".into())),
            Some(_) => Err(Talk::Failed("resposta inesperada ao list".into())),
        }
    }

    /// `kill` de uma sessão pelo id que o próprio daemon listou: o grupo de
    /// processos morre **lá**, pelo daemon. Nada local usa pid remoto.
    fn kill(&mut self, seq: u64, id: Uuid) -> Result<(), Talk> {
        let failed = |e: std::io::Error| Talk::Failed(e.to_string());
        write_frame(&mut self.out, &Frame::new(Request::Kill { seq, id })).map_err(failed)?;
        match read_frame::<Reply>(&mut self.input).map_err(failed)? {
            Some(Frame {
                header: Reply::Error { message, .. },
                ..
            }) => Err(Talk::Failed(message)),
            Some(_) => Ok(()),
            None => Err(Talk::Failed("o daemon fechou a conexão no kill".into())),
        }
    }
}

/// `hello` e `list` em cada daemon, tudo dentro de `limit`. Nada mais vai
/// ao daemon.
fn hello_and_list(sockets: &[&Path], v: u32, limit: Duration) -> Result<Vec<PtyInfo>, Talk> {
    let until = Instant::now() + limit;
    let mut all = Vec::new();
    for socket in sockets {
        let stream = UnixStream::connect(socket).map_err(|e| Talk::Failed(e.to_string()))?;
        all.extend(hello(&stream, v, until)?.list(1)?);
    }
    Ok(all)
}

/// O que o "Remover do servidor" fez com as sessões.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Killed {
    /// As vivas eram as confirmadas: todas (de todos os daemons) encerradas.
    Done(usize),
    /// As vivas agora não são as que a confirmação mostrou: nada foi
    /// encerrado. A lista nova vai para a tela confirmar de novo.
    Changed(Vec<RemoteSession>),
}

/// Os ids vivos, sem ordem nem repetição.
fn alive_ids(ptys: &[PtyInfo]) -> std::collections::BTreeSet<Uuid> {
    ptys.iter()
        .filter(|p| p.exited.is_none())
        .map(|p| p.id)
        .collect()
}

/// `hello` e `list` em todos os daemons; com as vivas iguais às
/// `confirmed`, `kill` de cada sessão listada. As sessões param lá, e o
/// daemon sem sessão sai sozinho por ociosidade.
fn hello_and_kill_confirmed(
    sockets: &[&Path],
    v: u32,
    limit: Duration,
    confirmed: &std::collections::BTreeSet<Uuid>,
) -> Result<Killed, Talk> {
    let until = Instant::now() + limit;
    let mut streams = Vec::new();
    for socket in sockets {
        streams.push(UnixStream::connect(socket).map_err(|e| Talk::Failed(e.to_string()))?);
    }
    let mut talks = Vec::new();
    let mut listed = Vec::new();
    for stream in &streams {
        let mut talking = hello(stream, v, until)?;
        let ptys = talking.list(1)?;
        listed.extend(ptys.iter().cloned());
        talks.push((talking, ptys));
    }
    if &alive_ids(&listed) != confirmed {
        return Ok(Killed::Changed(
            listed.into_iter().map(RemoteSession::from).collect(),
        ));
    }
    for (talking, ptys) in &mut talks {
        for (n, pty) in ptys.iter().enumerate() {
            talking.kill(2 + n as u64, pty.id)?;
        }
    }
    Ok(Killed::Done(listed.len()))
}

/// Até onde se chegou no daemon do host.
#[derive(Debug)]
pub enum Reached<T> {
    /// O `locate` não deu `Ready`: nada foi executado no host.
    NotReady(Located),
    Talked {
        v: u32,
        app: String,
        /// O socket que o `ensure` disse (o do TYBA de mesa, se ele serve).
        socket: String,
        out: T,
    },
}

/// A conversa com os daemons encaminhados: sockets locais, versão, prazo.
type TalkFn<'a, T> = dyn Fn(&[&Path], u32, Duration) -> Result<T, Talk> + 'a;

/// `locate` → `ensure` → forward de cada daemon desta versão (o que o
/// `ensure` disse e o `also`, quando há) → `talk`, com a volta a mais do EOF.
fn with_daemon<T>(
    env: &Env<'_>,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    talk: &TalkFn<'_, T>,
) -> Result<Reached<T>, HelloListError> {
    let located = locate::locate_with(env.make, alias, env.version, expected, env.deadline)
        .map_err(HelloListError::Locate)?;
    let path = match &located {
        Located::Ready { path, .. } => path.clone(),
        _ => return Ok(Reached::NotReady(for_webview(located))),
    };
    let mut retried = false;
    loop {
        let raw = locate::run_in(env.make, alias, &ensure_command(&path), env.deadline)
            .map_err(HelloListError::Ensure)?;
        let ensured = parse_ensure(&raw)?;
        let mut forwarded = vec![Forwarded::open(env, alias, &ensured.socket)?];
        if let Some(also) = &ensured.also {
            forwarded.push(Forwarded::open(env, alias, also)?);
        }
        let locals: Vec<&Path> = forwarded.iter().map(Forwarded::local).collect();
        match talk(&locals, ensured.v, env.talk_deadline) {
            Ok(out) => {
                return Ok(Reached::Talked {
                    v: ensured.v,
                    app: ensured.app,
                    socket: ensured.socket,
                    out,
                })
            }
            // O daemon pode ter saído por ociosidade logo depois do
            // `ensure`: mais uma volta, com o encaminhamento refeito.
            Err(Talk::Eof) if !retried => retried = true,
            Err(Talk::Eof) => return Err(HelloListError::StreamLocalRefused),
            Err(Talk::Failed(e)) => return Err(HelloListError::Daemon(e)),
        }
    }
}

pub(crate) fn hello_list_with(
    env: &Env<'_>,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<HelloList, HelloListError> {
    Ok(match with_daemon(env, alias, expected, &hello_and_list)? {
        Reached::NotReady(located) => HelloList::NotReady { located },
        Reached::Talked {
            v,
            app,
            socket,
            out,
        } => HelloList::Listed {
            v,
            app,
            socket,
            sessions: out.into_iter().map(RemoteSession::from).collect(),
        },
    })
}

/// Encerra as sessões de todos os daemons desta versão do host, pelo
/// protocolo, só se as vivas forem exatamente as `confirmed`.
pub(crate) fn kill_all_with(
    env: &Env<'_>,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    confirmed: &[Uuid],
) -> Result<Reached<Killed>, HelloListError> {
    let confirmed: std::collections::BTreeSet<Uuid> = confirmed.iter().copied().collect();
    with_daemon(env, alias, expected, &|sockets, v, limit| {
        hello_and_kill_confirmed(sockets, v, limit, &confirmed)
    })
}

/// O daemon do TYBA no host `alias`: acha (sem instalar), garante que está
/// de pé, e lista as sessões dele. `expected` é o sha256 do `tyba-ptyd` de
/// cada alvo, como no [`locate::locate`].
pub fn hello_list(
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<HelloList, HelloListError> {
    with_real_env(alias, |env| hello_list_with(env, alias, expected))
}

/// As sessões do daemon do host param ("Remover do servidor"). Ver
/// [`kill_all_with`].
pub fn kill_all(
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    confirmed: &[Uuid],
) -> Result<Reached<Killed>, HelloListError> {
    with_real_env(alias, |env| kill_all_with(env, alias, expected, confirmed))
}

fn with_real_env<T>(
    alias: &str,
    run: impl FnOnce(&Env<'_>) -> Result<T, HelloListError>,
) -> Result<T, HelloListError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| HelloListError::Locate(LocateError::Session(e)))?;
    let dir = stream_forward::daemon_dir().map_err(HelloListError::Forward)?;
    run(&Env {
        make: &crate::ssh::command::std_command,
        forward_dir: &dir,
        version: tyba_ptyd::VERSION,
        deadline: locate::DEADLINE,
        talk_deadline: TALK_DEADLINE,
    })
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
                         echo $! > \"$S/relay-${{l##*/}}.pid\"\n\
                         i=0; while [ ! -S \"$l\" ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done\n\
                       elif [ -f \"$S/relay-${{l##*/}}.pid\" ]; then\n\
                         kill \"$(cat \"$S/relay-${{l##*/}}.pid\")\" 2>/dev/null; rm -f \"$S/relay-${{l##*/}}.pid\"\n\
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
            let binary = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{s}/ensure-argv'\ncat '{s}/ensure-out'\n",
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

        /// O `ensure` que achou o de mesa e o do remoto vivo ao lado.
        fn ensure_says_both(&self, socket: &Path, also: &Path, app: &str) {
            self.ensure_out(&format!(
                "{{\"socket\":\"{}\",\"v\":{PROTOCOL_VERSION},\"app\":\"{app}\",\"pid\":4242,\"also\":\"{}\"}}\n",
                socket.display(),
                also.display()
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

        fn run_kill_all(&self, confirmed: &[Uuid]) -> Result<Reached<Killed>, HelloListError> {
            let ssh = self.ssh.clone();
            let sha = self.binary_sha;
            kill_all_with(
                &Env {
                    make: &move || Command::new(&ssh),
                    forward_dir: self.forward_dir.path(),
                    version: "9.9.9",
                    deadline: Duration::from_secs(20),
                    talk_deadline: self.talk_deadline,
                },
                "host-de-teste",
                &move |_| Some(sha),
                confirmed,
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
            let relays: Vec<_> = std::fs::read_dir(self.state.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("relay-"))
                .collect();
            assert!(relays.is_empty(), "relay de pé: {relays:?}");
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
            HelloList::Listed {
                v,
                app,
                socket,
                sessions,
            } => {
                assert_eq!(*v, PROTOCOL_VERSION);
                assert_eq!(app, "9.9.9");
                assert_eq!(socket, &daemon.socket().display().to_string());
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

    #[test]
    fn kill_all_encerra_as_sessoes_pelo_protocolo_e_desfaz_o_forward() {
        let daemon = Daemon::start();
        let a = daemon.spawn_with_token("token-sintetico-a");
        let b = daemon.spawn_with_token("token-sintetico-b");
        let host = FakeHost::new("relay");
        host.ensure_says(&daemon.socket(), "9.9.9");

        match host.run_kill_all(&[b, a]).unwrap() {
            Reached::Talked { out, .. } => assert_eq!(out, Killed::Done(2)),
            other => panic!("{other:?}"),
        }
        host.assert_forward_undone();

        // O daemon esqueceu as duas: a lista seguinte vem vazia.
        match host.run().unwrap() {
            HelloList::Listed { sessions, .. } => assert!(sessions.is_empty(), "{sessions:?}"),
            other => panic!("{other:?}"),
        }
    }

    /// Gate do #512 (1): a confirmação contou outras sessões que as vivas
    /// agora: nada é encerrado, e a lista nova volta.
    #[test]
    fn kill_all_com_sessoes_diferentes_das_confirmadas_nao_encerra_nada() {
        let daemon = Daemon::start();
        let a = daemon.spawn_with_token("token-sintetico-a");
        let b = daemon.spawn_with_token("token-sintetico-b");
        let host = FakeHost::new("relay");
        host.ensure_says(&daemon.socket(), "9.9.9");

        match host.run_kill_all(&[a]).unwrap() {
            Reached::Talked {
                out: Killed::Changed(now),
                ..
            } => {
                let mut ids: Vec<_> = now.iter().map(|s| s.id).collect();
                ids.sort();
                let mut want = vec![a, b];
                want.sort();
                assert_eq!(ids, want);
            }
            other => panic!("{other:?}"),
        }
        match host.run().unwrap() {
            HelloList::Listed { sessions, .. } => assert_eq!(sessions.len(), 2, "nada morreu"),
            other => panic!("{other:?}"),
        }
        host.assert_forward_undone();
    }

    /// Gate do #512 (2): Linux sem linger com TYBA de mesa vivo. O `ensure`
    /// diz o de mesa e o do remoto (`also`); listar e remover alcançam os
    /// dois daemons de verdade.
    #[test]
    fn kill_all_alcanca_o_daemon_de_mesa_e_o_do_remoto() {
        let desktop = Daemon::start();
        let remote = Daemon::start();
        let a = desktop.spawn_with_token("token-sintetico-a");
        let b = remote.spawn_with_token("token-sintetico-b");
        let host = FakeHost::new("relay");
        host.ensure_says_both(&desktop.socket(), &remote.socket(), "9.9.9");

        match host.run().unwrap() {
            HelloList::Listed {
                sessions, socket, ..
            } => {
                assert_eq!(socket, desktop.socket().display().to_string());
                assert_eq!(sessions.len(), 2, "{sessions:?}");
            }
            other => panic!("{other:?}"),
        }
        // Só a de mesa confirmada: a do remoto vivo muda a conta.
        assert!(matches!(
            host.run_kill_all(&[a]).unwrap(),
            Reached::Talked {
                out: Killed::Changed(_),
                ..
            }
        ));
        match host.run_kill_all(&[a, b]).unwrap() {
            Reached::Talked { out, .. } => assert_eq!(out, Killed::Done(2)),
            other => panic!("{other:?}"),
        }
        host.assert_forward_undone();
        match host.run().unwrap() {
            HelloList::Listed { sessions, .. } => assert!(sessions.is_empty(), "{sessions:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ensure_com_also_fora_do_formato_e_recusado() {
        let err = parse_ensure(
            br#"{"socket":"/tmp/tyba-channel-1000/daemon-v6-9.9.9.sock","v":6,"app":"9.9.9","pid":1,"also":"relativo.sock"}
"#,
        )
        .unwrap_err();
        assert!(matches!(err, HelloListError::Ensure(_)), "{err:?}");
    }

    #[test]
    fn kill_all_sem_binario_conferido_nao_executa_nada() {
        let host = FakeHost::new("relay").without_binary();
        match host.run_kill_all(&[]).unwrap() {
            Reached::NotReady(Located::Missing { .. }) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(host.ensures(), 0);
        assert_eq!(host.forwards(), 0);
    }

    #[test]
    fn eof_antes_do_hello_duas_vezes_e_stream_local_refused() {
        let daemon = Daemon::start();
        let host = FakeHost::new("eof");
        host.ensure_says(&daemon.socket(), "9.9.9");

        let err = host.run().unwrap_err();

        assert!(matches!(err, HelloListError::StreamLocalRefused), "{err:?}");
        assert_eq!(host.ensures(), 2, "o ensure refeito uma vez");
        assert_eq!(host.forwards(), 2);
        host.assert_forward_undone();
        let app = err.to_app_error();
        assert_eq!(app.code, "remote.stream_local_refused");
        assert!(app.params["detail"].contains("AllowStreamLocalForwarding"));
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
