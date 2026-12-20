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
        /// O caminho do socket no host, como o `ensure` disse (conferido por
        /// `validate_remote_socket`): onde o daemon mora e se o host tem
        /// linger ([`super::state::without_linger`]).
        socket: String,
        /// Pelo socket encaminhado ou pela ponte por stdio.
        via: Via,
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
    /// O nome que o TYBA que a criou gravou (v7), conferido e redigido aqui.
    /// Texto puro: a tela não interpreta nada dele.
    #[serde(default)]
    pub label: Option<String>,
    /// Do Orbit do TYBA de lá (`sweep ≠ Never`): aparece, mas não abre
    /// (decisão 4). Fica fora do nome, como o `attached`.
    #[serde(default)]
    pub orbit: bool,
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
            label: crate::daemon::client::foreign_label(info.label),
            orbit: info.sweep != tyba_ptyd::protocol::Sweep::Never,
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
pub(super) struct Ensured {
    pub(super) socket: String,
    v: u32,
    app: String,
    #[serde(rename = "pid")]
    _pid: u32,
    /// O daemon do remoto vivo ao lado do de mesa (Linux sem linger).
    #[serde(default)]
    pub(super) also: Option<String>,
    /// A conta de lá (R2, decisão 9). Ausente quando o servidor não a lê.
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    shell: Option<String>,
    /// O `$HOME` do login do `ssh`, onde o `locate` confere os hooks.
    #[serde(default)]
    login_home: Option<String>,
}

/// A conta do servidor, como o `_remote ensure` a leu do `passwd` (dado do
/// servidor: conferido em [`parse_ensure`]). Monta o env da sessão no daemon
/// de lá; nunca vai a log nem banco (o `Debug` não mostra os valores).
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteAccount {
    pub user: String,
    pub home: String,
    pub shell: String,
}

impl std::fmt::Debug for RemoteAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemoteAccount(..)")
    }
}

impl Ensured {
    /// O `$HOME` do login do `ssh` (o dos hooks conferidos), se veio certo.
    pub(super) fn login_home(&self) -> Option<String> {
        self.login_home.clone()
    }

    pub(super) fn account(&self) -> Option<RemoteAccount> {
        Some(RemoteAccount {
            user: self.user.clone()?,
            home: self.home.clone()?,
            shell: self.shell.clone()?,
        })
    }
}

/// Texto de conta que pode ir a um env: curto, sem controle nem NUL.
fn safe_account_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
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
    // A conta vem inteira, com `home`/`shell` absolutos; fora disso vale
    // como ausente (a sessão no daemon é recusada, listar e remover não).
    let mut ensured = ensured;
    let parts = [&ensured.user, &ensured.home, &ensured.shell];
    let ok = parts
        .iter()
        .all(|p| p.as_deref().is_some_and(safe_account_text))
        && [&ensured.home, &ensured.shell]
            .iter()
            .all(|p| p.as_deref().is_some_and(|v| v.starts_with('/')));
    if !ok {
        (ensured.user, ensured.home, ensured.shell) = (None, None, None);
    }
    if !ensured
        .login_home
        .as_deref()
        .is_some_and(|h| safe_account_text(h) && h.starts_with('/'))
    {
        ensured.login_home = None;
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
    /// O id do host no registro: o forward local é dele, não só do alias.
    pub host: &'a str,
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
        let fwd = stream_forward::forward_in(env.make, env.forward_dir, env.host, alias, remote)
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
pub(super) fn for_webview(located: Located) -> Located {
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

/// No macOS, `setsockopt` num socket cujo outro lado já fechou dá `EINVAL`
/// (o encaminhamento recusado fecha logo depois do `connect`): é EOF, não
/// erro do daemon, senão a troca para a ponte não acontece.
fn closed_as_eof(e: std::io::Error) -> std::io::Error {
    if e.raw_os_error() == Some(libc::EINVAL) {
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, e)
    } else {
        e
    }
}

impl Read for Deadlined<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream
            .set_read_timeout(Some(self.left()?))
            .map_err(closed_as_eof)?;
        (&mut &*self.stream).read(buf)
    }
}

impl Write for Deadlined<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream
            .set_write_timeout(Some(self.left()?))
            .map_err(closed_as_eof)?;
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
    trust(stream)
}

/// A conferência do par de [`connect`], separada para teste.
fn trust(stream: UnixStream) -> Result<UnixStream, Talk> {
    let own_uid = unsafe { libc::getuid() };
    // Sem credencial legível o lado de lá já fechou: no macOS o `ssh` larga
    // o socket logo depois do `connect` quando o servidor recusa o túnel, e
    // o pid do par passa a dar ENOTCONN (o uid continua legível, mas o
    // `peer_cred` precisa dos dois). Conta como EOF (o chamador refaz o
    // `ensure` ou vai pela ponte); este socket nunca é lido. No Linux o
    // `SO_PEERCRED` segue legível e nada muda. Par lido e de outro dono é
    // falha.
    let Some(cred) = crate::hook_ipc::peercred::peer_cred(&stream) else {
        return Err(Talk::Eof);
    };
    if !crate::hook_ipc::peercred::is_trusted_peer(&cred, own_uid) {
        return Err(Talk::Failed(
            "o socket encaminhado não é deste usuário".into(),
        ));
    }
    Ok(stream)
}

/// Um daemon com `hello` feito, dentro do prazo da conversa.
struct Talking<'a> {
    /// O pid que o daemon disse no `hello`: só para comparar com o
    /// [`crate::daemon::client::DaemonId`] de uma queda; nunca sai daqui.
    pid: u32,
    out: Deadlined<'a>,
    input: std::io::BufReader<Deadlined<'a>>,
}

/// `hello` na versão que o `ensure` disse (o `hello`, o `list` e o `kill`
/// não mudam de forma incompatível entre versões), tudo dentro de `until`.
/// `stream` é o socket encaminhado (conferido por [`connect`]) ou a ponta
/// da ponte por stdio.
fn hello(stream: &UnixStream, v: u32, until: Instant) -> Result<Talking<'_>, Talk> {
    let failed = |e: std::io::Error| Talk::Failed(e.to_string());
    let mut out = Deadlined { stream, until };
    let mut input = std::io::BufReader::new(Deadlined { stream, until });

    let eof_or = |e: std::io::Error| if is_eof(&e) { Talk::Eof } else { failed(e) };
    write_frame(&mut out, &Frame::new(Request::Hello { v })).map_err(eof_or)?;
    match read_frame::<Reply>(&mut input).map_err(eof_or)? {
        None => Err(Talk::Eof),
        Some(Frame {
            header: Reply::HelloOk { v: got, pid },
            ..
        }) if got == v => Ok(Talking { pid, out, input }),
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
fn hello_and_list(streams: &[&UnixStream], v: u32, limit: Duration) -> Result<Vec<PtyInfo>, Talk> {
    let until = Instant::now() + limit;
    let mut all = Vec::new();
    for stream in streams {
        all.extend(hello(stream, v, until)?.list(1)?);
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
/// daemon sem sessão sai sozinho por ociosidade. Nenhum `kill` sai antes
/// de todos os `list`: um EOF (que refaz a volta) nunca pega um kill feito.
fn hello_and_kill_confirmed(
    streams: &[&UnixStream],
    v: u32,
    limit: Duration,
    confirmed: &std::collections::BTreeSet<Uuid>,
) -> Result<Killed, Talk> {
    let until = Instant::now() + limit;
    let mut talks = Vec::new();
    let mut listed = Vec::new();
    for stream in streams {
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

/// Por onde a conversa com o daemon passou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// O socket encaminhado pelo master (`-O forward`).
    Forward,
    /// A ponte por stdio (servidor com `AllowStreamLocalForwarding no`).
    Bridge,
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
        via: Via,
        out: T,
    },
}

/// A conversa com os daemons: um stream por daemon, versão, prazo.
type TalkFn<'a, T> = dyn Fn(&[&UnixStream], u32, Duration) -> Result<T, Talk> + 'a;

/// Os sockets dos daemons desta versão que o `ensure` disse: o dele e o
/// `also`, quando há.
fn sockets(ensured: &Ensured) -> Vec<&str> {
    std::iter::once(ensured.socket.as_str())
        .chain(ensured.also.as_deref())
        .collect()
}

fn talked<T>(ensured: Ensured, via: Via, out: T) -> Reached<T> {
    Reached::Talked {
        v: ensured.v,
        app: ensured.app,
        socket: ensured.socket,
        via,
        out,
    }
}

/// `_remote ensure` no binário conferido, com prazo, e a linha conferida.
pub(super) fn ensure(env: &Env<'_>, alias: &str, path: &str) -> Result<Ensured, HelloListError> {
    let raw = locate::run_in(env.make, alias, &ensure_command(path), env.deadline)
        .map_err(HelloListError::Ensure)?;
    parse_ensure(&raw)
}

/// `locate` → `ensure` → forward de cada daemon desta versão (o que o
/// `ensure` disse e o `also`) → `talk`. O primeiro EOF refaz o `ensure` e
/// o forward; o segundo troca para a ponte ([`via_bridge`]).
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
        let ensured = ensure(env, alias, &path)?;
        let forwarded = sockets(&ensured)
            .into_iter()
            .map(|socket| Forwarded::open(env, alias, socket))
            .collect::<Result<Vec<_>, _>>()?;
        let result = forwarded
            .iter()
            .map(|f| connect(f.local()))
            .collect::<Result<Vec<_>, _>>()
            .and_then(|streams| {
                let refs: Vec<&UnixStream> = streams.iter().collect();
                talk(&refs, ensured.v, env.talk_deadline)
            });
        match result {
            Ok(out) => return Ok(talked(ensured, Via::Forward, out)),
            // O daemon pode ter saído por ociosidade logo depois do
            // `ensure`: mais uma volta, com o encaminhamento refeito.
            Err(Talk::Eof) if !retried => retried = true,
            Err(Talk::Eof) => {
                drop(forwarded);
                return via_bridge(env, alias, &path, ensured, talk);
            }
            Err(Talk::Failed(e)) => return Err(HelloListError::Daemon(e)),
        }
    }
}

/// Plano B: o servidor recusou o encaminhamento duas vezes. A mesma conversa
/// (com o mesmo prazo) por uma ponte por stdio para cada daemon (o do
/// `ensure` e o `also`); lá, o `tyba-ptyd _remote bridge` só repassa com a
/// pasta privada, a entrada um socket e o peer do mesmo usuário. As pontes
/// saem com o grupo no `Drop`. O `ensure` não estica a vida do daemon (gate
/// do #511): ele pode sair por ociosidade logo antes da ponte conectar, e a
/// ponte fecha antes do `hello`. Então, no primeiro EOF, mais um `ensure` e
/// mais pontes; só o segundo EOF é [`HelloListError::StreamLocalRefused`].
fn via_bridge<T>(
    env: &Env<'_>,
    alias: &str,
    path: &str,
    mut ensured: Ensured,
    talk: &TalkFn<'_, T>,
) -> Result<Reached<T>, HelloListError> {
    let mut retried = false;
    loop {
        let bridges = sockets(&ensured)
            .into_iter()
            .map(|socket| super::bridge::Bridge::open(env.make, alias, path, socket))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| HelloListError::StreamLocalRefused {
                bridge: e.to_string(),
            })?;
        let streams: Vec<&UnixStream> = bridges.iter().map(|b| b.stream()).collect();
        match talk(&streams, ensured.v, env.talk_deadline) {
            Ok(out) => return Ok(talked(ensured, Via::Bridge, out)),
            Err(Talk::Eof) if !retried => {
                retried = true;
                drop(bridges);
                ensured = ensure(env, alias, path)?;
            }
            Err(Talk::Eof) => {
                let bridge = bridges
                    .into_iter()
                    .map(super::bridge::Bridge::finish)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(HelloListError::StreamLocalRefused { bridge });
            }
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
            via,
            out,
        } => HelloList::Listed {
            v,
            app,
            socket,
            via,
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

/// Encerra a sessão `id` no daemon desta versão que a lista, pelo protocolo.
/// Com `daemon`, só se ele é o mesmo (o da queda). Não exige a pasta de
/// hooks nem a do agente: matar um PTY não usa nenhuma das duas, e o link
/// ([`super::link::Links::connect`]) as exige para abrir agente. `true`:
/// o `kill` foi.
pub(crate) fn kill_one_with(
    env: &Env<'_>,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    id: Uuid,
    daemon: Option<crate::daemon::client::DaemonId>,
) -> Result<Reached<bool>, HelloListError> {
    with_daemon(env, alias, expected, &|streams, v, limit| {
        let until = Instant::now() + limit;
        for stream in streams {
            let mut talking = hello(stream, v, until)?;
            let same =
                daemon.is_none_or(|d| crate::daemon::client::DaemonId::of_hello(talking.pid) == d);
            if same && talking.list(1)?.iter().any(|p| p.id == id) {
                talking.kill(2, id)?;
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// [`kill_one_with`] no host de verdade: o fechar da aba de uma sessão de
/// host caída.
pub fn kill_one(
    host: &str,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    id: Uuid,
    daemon: Option<crate::daemon::client::DaemonId>,
) -> Result<Reached<bool>, HelloListError> {
    with_real_env(host, alias, |env| {
        kill_one_with(env, alias, expected, id, daemon)
    })
}

/// O daemon do TYBA no host `alias`: acha (sem instalar), garante que está
/// de pé, e lista as sessões dele. `expected` é o sha256 do `tyba-ptyd` de
/// cada alvo, como no [`locate::locate`].
pub fn hello_list(
    host: &str,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<HelloList, HelloListError> {
    with_real_env(host, alias, |env| hello_list_with(env, alias, expected))
}

/// As sessões do daemon do host param ("Remover do servidor"). Ver
/// [`kill_all_with`].
pub fn kill_all(
    host: &str,
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    confirmed: &[Uuid],
) -> Result<Reached<Killed>, HelloListError> {
    with_real_env(host, alias, |env| {
        kill_all_with(env, alias, expected, confirmed)
    })
}

fn with_real_env<T>(
    host: &str,
    alias: &str,
    run: impl FnOnce(&Env<'_>) -> Result<T, HelloListError>,
) -> Result<T, HelloListError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| HelloListError::Locate(LocateError::Session(e)))?;
    let dir = stream_forward::daemon_dir().map_err(HelloListError::Forward)?;
    run(&Env {
        make: &crate::ssh::command::std_command,
        host,
        forward_dir: &dir,
        version: tyba_ptyd::VERSION,
        deadline: locate::DEADLINE,
        talk_deadline: TALK_DEADLINE,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tyba_ptyd::protocol::{Opaque, Sweep, PROTOCOL_VERSION};

    /// O par que já fechou não vira "não é deste usuário": no macOS o pid
    /// do par dá ENOTCONN e isso é EOF (vai pela ponte); no Linux a
    /// credencial segue legível e o socket do próprio dono passa. Par vivo
    /// passa nos dois.
    #[test]
    fn par_fechado_antes_da_conferencia_e_eof_nunca_falha() {
        let (alive, _peer) = UnixStream::pair().unwrap();
        assert!(trust(alive).is_ok(), "par vivo do dono passa");

        let (mine, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        #[cfg(target_os = "macos")]
        assert!(matches!(trust(mine), Err(Talk::Eof)));
        #[cfg(target_os = "linux")]
        assert!(trust(mine).is_ok());
    }

    /// O master falso: liga o socket local e repassa cada conexão ao socket
    /// "remoto" (`relay`), fecha toda conexão na hora (`eof`, a recusa do
    /// servidor) ou só a primeira (`eof-once`, o daemon que saiu ocioso).
    /// O socket só aparece em `local` (o que o `ssh` falso espera) depois do
    /// `listen`: entre o `bind` e o `listen` o `connect` dá ECONNREFUSED, e
    /// no runner macOS carregado o teste caía nessa janela.
    const RELAY: &str = r#"
import os, socket, sys, threading
local, remote, mode, flag = sys.argv[1:5]
s = socket.socket(socket.AF_UNIX)
s.bind(local + ".tmp")
s.listen(8)
os.rename(local + ".tmp", local)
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

    pub(in crate::remote) fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Grava um script executável sem abrir o arquivo para escrita NESTE
    /// processo: quem escreve é um `sh` filho. Com `std::fs::write`, um
    /// fork de outro teste em paralelo herdava o fd de escrita até o exec
    /// dele, e o exec do script falhava com `ETXTBSY` ("Text file busy").
    ///
    /// O corpo vai como argumento, não por pipe: no macOS a `std` cria o pipe
    /// e só depois marca `CLOEXEC`, e um fork de outro teste nesse meio
    /// levava a ponta de escrita para um processo de fundo (o `relay.py` do
    /// [`FakeHost`]) — o `cat` nunca via EOF e o `wait` travava.
    pub(in crate::remote) fn write_script(path: &Path, body: impl AsRef<str>) {
        let status = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && chmod 755 \"$1\"",
                "sh",
            ])
            .arg(path)
            .arg(body.as_ref())
            .status()
            .unwrap();
        assert!(status.success(), "script {}", path.display());
    }

    /// Pasta privada curta: o `sun_path` não cabe no `TMPDIR` do macOS.
    pub(in crate::remote) fn short_dir(prefix: &str) -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .unwrap();
        chmod(dir.path(), 0o700);
        dir
    }

    /// Um daemon de verdade (o servidor do `tyba-ptyd`) numa pasta de teste.
    pub(in crate::remote) struct Daemon {
        dir: tempfile::TempDir,
        server: Arc<tyba_ptyd::server::Server>,
    }

    impl Daemon {
        pub(in crate::remote) fn start() -> Self {
            let dir = short_dir("thd");
            let published = tyba_ptyd::endpoint::publish(&dir.path().join("d.sock")).unwrap();
            let host = Arc::new(tyba_ptyd::host::Host::new());
            let server = tyba_ptyd::server::Server::new(host);
            let serving = Arc::clone(&server);
            std::thread::spawn(move || serving.serve(&published.listener));
            Self { dir, server }
        }

        pub(in crate::remote) fn socket(&self) -> PathBuf {
            self.dir.path().join("d.sock")
        }

        /// Uma conexão crua, com `hello` feito.
        pub(in crate::remote) fn client(&self) -> (UnixStream, std::io::BufReader<UnixStream>) {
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
                    label: None,
                    seq: 1,
                    id,
                    argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                    env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                    cwd: None,
                    cols: 80,
                    rows: 24,
                    meta: Some(Opaque(format!("TYBA_PANE_TOKEN={token}"))),
                    sweep: Sweep::Never,
                    relay: false,
                }),
            )
            .unwrap();
            let reply = read_frame::<Reply>(&mut input).unwrap().unwrap().header;
            assert!(matches!(reply, Reply::Spawned { .. }), "{reply:?}");
            id
        }

        pub(in crate::remote) fn kill(&self, id: Uuid) {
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
    pub(in crate::remote) struct FakeHost {
        pub(in crate::remote) home: tempfile::TempDir,
        pub(in crate::remote) state: tempfile::TempDir,
        pub(in crate::remote) forward_dir: tempfile::TempDir,
        pub(in crate::remote) ssh: PathBuf,
        pub(in crate::remote) binary_sha: [u8; 32],
        talk_deadline: Duration,
    }

    impl FakeHost {
        pub(in crate::remote) fn new(mode: &str) -> Self {
            let home = tempfile::tempdir().unwrap();
            chmod(home.path(), 0o700);
            let state = tempfile::tempdir().unwrap();
            let s = state.path();
            std::fs::write(s.join("relay.py"), RELAY).unwrap();
            std::fs::write(s.join("mode"), mode).unwrap();
            let ssh = s.join("fake-ssh");
            write_script(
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
                         i=0; while [ ! -S \"$l\" ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done\n\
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
            );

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

        /// SSH fase 2, bloco 8: o binário instalado faz o `_remote` falso de
        /// sempre e passa todo o resto (`_jail`, `_hook`, `_codex`) ao
        /// `tyba-ptyd` de verdade em `real`. O sha conferido é o do novo.
        pub(in crate::remote) fn passing_to(mut self, real: &Path) -> Self {
            let path = self.candidate();
            let body = std::fs::read_to_string(&path).unwrap();
            let (shebang, rest) = body.split_once('\n').unwrap();
            let real = real.display().to_string().replace('\'', "'\\''");
            let body = format!("{shebang}\n[ \"$1\" = _remote ] || exec '{real}' \"$@\"\n{rest}");
            self.binary_sha = Sha256::digest(body.as_bytes()).into();
            self.with_binary(&body)
        }

        pub(in crate::remote) fn without_binary(self) -> Self {
            std::fs::remove_file(self.candidate()).unwrap();
            self
        }

        fn ensure_out(&self, line: &str) {
            std::fs::write(self.state.path().join("ensure-out"), line).unwrap();
        }

        pub(in crate::remote) fn ensure_says(&self, socket: &Path, app: &str) {
            self.ensure_out(&format!(
                "{{\"socket\":\"{}\",\"v\":{PROTOCOL_VERSION},\"app\":\"{app}\",\"pid\":4242}}\n",
                socket.display()
            ));
        }

        /// O `ensure` com a conta de lá (R2, decisão 9).
        pub(in crate::remote) fn ensure_says_with_account(&self, socket: &Path, app: &str) {
            self.ensure_out(&format!(
                "{{\"socket\":\"{}\",\"v\":{PROTOCOL_VERSION},\"app\":\"{app}\",\"pid\":4242,\"user\":\"u\",\"home\":\"/home/u\",\"shell\":\"/bin/bash\"}}\n",
                socket.display()
            ));
        }

        /// O `ensure` com a conta, o `$HOME` do login e o shell do passwd
        /// dados (R2, 3b-3; bash ou zsh levam o rc integrado, com o shim do
        /// agente).
        pub(in crate::remote) fn ensure_says_login(
            &self,
            socket: &Path,
            app: &str,
            home: &Path,
            login_home: &Path,
            shell: &str,
        ) {
            self.ensure_out(&format!(
                "{{\"socket\":\"{}\",\"v\":{PROTOCOL_VERSION},\"app\":\"{app}\",\"pid\":4242,\"user\":\"u\",\"home\":\"{}\",\"shell\":\"{shell}\",\"login_home\":\"{}\"}}\n",
                socket.display(),
                home.display(),
                login_home.display()
            ));
        }

        /// O `ensure` que achou o de mesa e o do remoto vivo ao lado.
        pub(in crate::remote) fn ensure_says_both(&self, socket: &Path, also: &Path, app: &str) {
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
                    host: "h1",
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
                    host: "h1",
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

        fn run_kill_one(
            &self,
            id: Uuid,
            daemon: Option<crate::daemon::client::DaemonId>,
        ) -> Result<Reached<bool>, HelloListError> {
            let ssh = self.ssh.clone();
            let sha = self.binary_sha;
            kill_one_with(
                &Env {
                    make: &move || Command::new(&ssh),
                    host: "h1",
                    forward_dir: self.forward_dir.path(),
                    version: "9.9.9",
                    deadline: Duration::from_secs(20),
                    talk_deadline: self.talk_deadline,
                },
                "host-de-teste",
                &move |_| Some(sha),
                id,
                daemon,
            )
        }

        pub(in crate::remote) fn lines(&self, name: &str) -> Vec<String> {
            std::fs::read_to_string(self.state.path().join(name))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        pub(in crate::remote) fn ensures(&self) -> usize {
            self.lines("ensure-argv").len()
        }

        pub(in crate::remote) fn bridges(&self) -> usize {
            self.lines("bridge-argv").len()
        }

        fn bridge_fails_with(&self, stderr: &str) {
            std::fs::write(self.state.path().join("bridge-fail"), stderr).unwrap();
        }

        pub(in crate::remote) fn forwards(&self) -> usize {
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
                via,
                sessions,
            } => {
                assert_eq!(*v, PROTOCOL_VERSION);
                assert_eq!(app, "9.9.9");
                assert_eq!(socket, &daemon.socket().display().to_string());
                assert_eq!(*via, Via::Forward);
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

    /// Fechar a aba de uma sessão de host caída: o host falso não tem a
    /// pasta de hooks nem a do agente, e o `kill` chega assim mesmo; só a
    /// sessão pedida morre, e um daemon que não é o da queda não recebe nada.
    #[test]
    fn kill_one_sem_a_pasta_do_agente_encerra_so_a_sessao_do_daemon_da_queda() {
        use crate::daemon::client::DaemonId;
        let daemon = Daemon::start();
        let a = daemon.spawn_with_token("token-sintetico-a");
        let b = daemon.spawn_with_token("token-sintetico-b");
        let host = FakeHost::new("relay");
        host.ensure_says(&daemon.socket(), "9.9.9");
        let dir = host.home.path().join(".tyba/remote-server");
        let names: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with("agent-") || n.starts_with("hooks-")),
            "{names:?}"
        );

        let other = DaemonId::of_hello(std::process::id().wrapping_add(1));
        match host.run_kill_one(a, Some(other)).unwrap() {
            Reached::Talked { out, .. } => assert!(!out, "outro daemon: nada"),
            other => panic!("{other:?}"),
        }
        let same = DaemonId::of_hello(std::process::id());
        match host.run_kill_one(a, Some(same)).unwrap() {
            Reached::Talked { out, .. } => assert!(out),
            other => panic!("{other:?}"),
        }
        host.assert_forward_undone();
        match host.run().unwrap() {
            HelloList::Listed { sessions, .. } => {
                let alive: Vec<_> = sessions.iter().filter(|s| s.alive).map(|s| s.id).collect();
                assert_eq!(alive, vec![b], "{sessions:?}");
            }
            other => panic!("{other:?}"),
        }
        daemon.kill(b);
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
    fn einval_do_socket_fechado_e_eof() {
        let einval = std::io::Error::from_raw_os_error(libc::EINVAL);
        assert!(is_eof(&closed_as_eof(einval)));
        let other = std::io::Error::from_raw_os_error(libc::EACCES);
        assert!(!is_eof(&closed_as_eof(other)));
    }

    /// Encaixe com o #511: servidor sem StreamLocal e os dois daemons desta
    /// versão (o de mesa e o `also`). Listar e remover vão pela ponte, uma
    /// para cada socket, com os ids confirmados valendo do mesmo jeito.
    #[test]
    fn kill_all_pela_ponte_alcanca_os_dois_daemons() {
        let desktop = Daemon::start();
        let remote = Daemon::start();
        let a = desktop.spawn_with_token("token-sintetico-a");
        let b = remote.spawn_with_token("token-sintetico-b");
        let host = FakeHost::new("eof");
        host.ensure_says_both(&desktop.socket(), &remote.socket(), "9.9.9");

        match host.run().unwrap() {
            HelloList::Listed { via, sessions, .. } => {
                assert_eq!(via, Via::Bridge);
                assert_eq!(sessions.len(), 2, "{sessions:?}");
            }
            other => panic!("{other:?}"),
        }
        let mut sockets = host.lines("bridge-argv");
        sockets.sort();
        let mut want = vec![
            format!("_remote bridge --socket {}", desktop.socket().display()),
            format!("_remote bridge --socket {}", remote.socket().display()),
        ];
        want.sort();
        assert_eq!(sockets, want, "uma ponte por daemon");

        // Só a de mesa confirmada: a do remoto viva muda a conta, nada para.
        match host.run_kill_all(&[a]).unwrap() {
            Reached::Talked {
                via: Via::Bridge,
                out: Killed::Changed(now),
                ..
            } => assert_eq!(now.len(), 2),
            other => panic!("{other:?}"),
        }
        match host.run_kill_all(&[a, b]).unwrap() {
            Reached::Talked { via, out, .. } => {
                assert_eq!(via, Via::Bridge);
                assert_eq!(out, Killed::Done(2));
            }
            other => panic!("{other:?}"),
        }
        match host.run().unwrap() {
            HelloList::Listed { sessions, .. } => assert!(sessions.is_empty(), "{sessions:?}"),
            other => panic!("{other:?}"),
        }
    }

    /// Túnel e ponte recusados no "Remover": erro, nada encerrado.
    #[test]
    fn kill_all_com_tunel_e_ponte_recusados_e_erro() {
        let daemon = Daemon::start();
        let a = daemon.spawn_with_token("token-sintetico-a");
        let host = FakeHost::new("eof");
        host.ensure_says(&daemon.socket(), "9.9.9");
        host.bridge_fails_with("tyba-ptyd: recusado\n");

        let err = host.run_kill_all(&[a]).unwrap_err();
        assert!(
            matches!(&err, HelloListError::StreamLocalRefused { .. }),
            "{err:?}"
        );
        // Ninguém encerrou a sessão.
        let (out, mut input) = daemon.client();
        let mut w = &out;
        write_frame(&mut w, &Frame::new(Request::List { seq: 1 })).unwrap();
        match read_frame::<Reply>(&mut input).unwrap() {
            Some(Frame {
                header: Reply::Ptys { ptys, .. },
                ..
            }) => assert!(ptys.iter().any(|p| p.id == a && p.exited.is_none())),
            other => panic!("{other:?}"),
        }
        daemon.kill(a);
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
            HelloList::Listed {
                v,
                app,
                via,
                sessions,
                ..
            } => {
                assert_eq!(*v, PROTOCOL_VERSION);
                assert_eq!(app, "9.9.9");
                assert_eq!(*via, Via::Bridge);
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

    /// R2, decisão 9: a conta de lá vem inteira, com caminhos absolutos e
    /// sem controle; fora disso vale como ausente e o `ensure` segue valendo
    /// para listar e remover (só a sessão no daemon é recusada).
    #[test]
    fn conta_do_ensure_inteira_e_conferida() {
        let base = "{\"socket\":\"/tmp/x/d.sock\",\"v\":6,\"app\":\"1.2.3\",\"pid\":1";
        let line = |extra: &str| format!("{base}{extra}}}\n");
        assert_eq!(parse_ensure(line("").as_bytes()).unwrap().account(), None);
        let ok = line(",\"user\":\"u\",\"home\":\"/home/u\",\"shell\":\"/bin/zsh\"");
        assert_eq!(
            parse_ensure(ok.as_bytes()).unwrap().account(),
            Some(RemoteAccount {
                user: "u".into(),
                home: "/home/u".into(),
                shell: "/bin/zsh".into(),
            })
        );
        for bad in [
            line(",\"user\":\"u\",\"home\":\"/home/u\""),
            line(",\"user\":\"u\",\"home\":\"home/u\",\"shell\":\"/bin/sh\""),
            line(",\"user\":\"u\",\"home\":\"/home/u\",\"shell\":\"sh\""),
            line(",\"user\":\"\",\"home\":\"/home/u\",\"shell\":\"/bin/sh\""),
            line(",\"user\":\"u\\n\",\"home\":\"/home/u\",\"shell\":\"/bin/sh\""),
            line(",\"user\":\"u\",\"home\":\"/home/u\\u001b]0;x\",\"shell\":\"/bin/sh\""),
        ] {
            let parsed = parse_ensure(bad.as_bytes()).expect("o ensure segue valendo");
            assert_eq!(parsed.account(), None, "{bad:?}");
        }
        // O `$HOME` do login (o dos hooks) também: absoluto e sem controle.
        let home = |v: &str| {
            parse_ensure(line(&format!(",\"login_home\":\"{v}\"")).as_bytes())
                .unwrap()
                .login_home()
        };
        assert_eq!(home("/home/u"), Some("/home/u".into()));
        assert_eq!(home("home/u"), None);
        assert_eq!(home("/home/u\\n"), None);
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

    // --- R2 bloco 1: o `DaemonClient` por um conector remoto, com o daemon
    // de verdade atrás do relay (forward) ou da ponte do host falso.

    use crate::daemon::client::{Connector, DaemonClient, RemoteSpawn};
    use portable_pty::PtySize;

    /// Manda o que `reader` lê para a fila, até o EOF.
    pub(in crate::remote) fn pump(
        mut reader: Box<dyn Read + Send>,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        rx
    }

    /// Junta a saída até `needle` aparecer, com prazo.
    pub(in crate::remote) fn wait_for(
        rx: &std::sync::mpsc::Receiver<Vec<u8>>,
        seen: &mut Vec<u8>,
        needle: &str,
    ) {
        let until = Instant::now() + Duration::from_secs(15);
        while !String::from_utf8_lossy(seen).contains(needle) {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(chunk) => seen.extend(chunk),
                Err(_) => panic!("{needle} não chegou: {:?}", String::from_utf8_lossy(seen)),
            }
        }
    }

    /// O que sobe no daemon remoto: tudo explícito, nada do env local.
    pub(in crate::remote) fn remote_spawn(script: &str) -> RemoteSpawn {
        RemoteSpawn {
            label: None,
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("TYBA_REMOTO_TESTE".into(), "1".into()),
            ],
            cwd: Some("/".into()),
            relay: false,
        }
    }

    /// As chaves do env que o processo remoto imprimiu entre os marcos.
    fn printed_env_keys(out: &str) -> Vec<String> {
        let start = out.find("inicio-env").expect("marco") + "inicio-env".len();
        let end = out.find("fim-env").expect("marco");
        out[start..end]
            .lines()
            .filter_map(|l| l.trim().split_once('=').map(|(k, _)| k.to_string()))
            .collect()
    }

    /// Sobe um shell no daemon remoto pelo cliente, conversa com ele e o
    /// mata pelo daemon. O par nunca tem pid: nem o do processo, nem o do
    /// grupo em primeiro plano. O processo lá recebe só o env e a pasta do
    /// `RemoteSpawn` — nem o token do pane nem o env deste processo (o do
    /// teste, que traz `HOME`, `USER`, `CARGO_*`…).
    fn exercise_remote_client(client: &Arc<DaemonClient>, daemon: &Daemon) {
        assert!(client.is_remote());
        // Mesmo que o env deste processo tenha o token, ele não vai.
        assert!(std::env::var_os("HOME").is_some());
        let id = Uuid::new_v4();
        let (master, mut child) = client
            .spawn_remote(
                id,
                remote_spawn(
                    "printf 'inicio-env\\n'; env; printf 'fim-env\\n'; \
                     printf 'cwd:%s\\n' \"$(pwd)\"; printf pronto; read x; \
                     printf 'eco:%s' \"$x\"; sleep 30",
                ),
                PtySize::default(),
                Sweep::Never,
            )
            .unwrap();
        assert_eq!(child.process_id(), None);
        assert_eq!(master.process_group_leader(), None);

        let output = pump(master.try_clone_reader().unwrap());
        let mut seen = Vec::new();
        wait_for(&output, &mut seen, "pronto");
        let text = String::from_utf8_lossy(&seen).into_owned();
        let keys = printed_env_keys(&text);
        assert!(keys.contains(&"TYBA_REMOTO_TESTE".to_string()), "{keys:?}");
        // `PWD`/`SHLVL`/`_`/`OLDPWD` são do `sh`; `SHELL` o `portable-pty` do
        // daemon põe sempre, pelo passwd DA MÁQUINA DO DAEMON (lá).
        for key in &keys {
            assert!(
                [
                    "PATH",
                    "TYBA_REMOTO_TESTE",
                    "PWD",
                    "SHLVL",
                    "_",
                    "OLDPWD",
                    "SHELL"
                ]
                .contains(&key.as_str()),
                "o processo remoto recebeu {key}: {keys:?}"
            );
        }
        assert!(text.contains("cwd:/\r\n"), "{text:?}");
        master.take_writer().unwrap().write_all(b"oi\n").unwrap();
        wait_for(&output, &mut seen, "eco:oi");

        // Do lado do daemon: a sessão existe, sem `meta`. E o cliente lista
        // sem pid nem `meta`, mesmo quando o host tem.
        let (out, mut input) = daemon.client();
        let mut w = &out;
        write_frame(&mut w, &Frame::new(Request::List { seq: 1 })).unwrap();
        match read_frame::<Reply>(&mut input).unwrap().unwrap().header {
            Reply::Ptys { ptys, .. } => {
                let pty = ptys.iter().find(|p| p.id == id).expect("listada");
                assert!(pty.meta.is_none(), "o token foi ao daemon remoto");
                assert!(pty.pid.is_some(), "o daemon de lá sabe o pid");
            }
            other => panic!("{other:?}"),
        }
        let listed = client.list().unwrap();
        let pty = listed.iter().find(|p| p.id == id).expect("listada");
        assert_eq!(pty.pid, None);

        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }

    /// Alguma sessão do daemon tem assinante (conexão de dados ligada)?
    fn attached(daemon: &Daemon, id: Uuid) -> bool {
        let (out, mut input) = daemon.client();
        let mut w = &out;
        write_frame(&mut w, &Frame::new(Request::List { seq: 1 })).unwrap();
        match read_frame::<Reply>(&mut input).unwrap().unwrap().header {
            Reply::Ptys { ptys, .. } => ptys.iter().any(|p| p.id == id && p.attached),
            other => panic!("{other:?}"),
        }
    }

    fn wait_closed(client: &DaemonClient) {
        let started = Instant::now();
        while !client.is_closed() {
            assert!(started.elapsed() < Duration::from_secs(5), "não caiu");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn cliente_pelo_socket_encaminhado_fala_com_o_daemon_sem_pid() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let ssh = host.ssh.clone();
        let make = move || Command::new(&ssh);
        let socket = daemon.socket().display().to_string();
        let fwd = stream_forward::forward_in(
            &make,
            host.forward_dir.path(),
            "h1",
            "host-de-teste",
            &socket,
        )
        .unwrap();

        let client = DaemonClient::connect_via(
            Connector::Forwarded(fwd.local.clone()),
            Duration::from_secs(10),
        )
        .unwrap();
        exercise_remote_client(&client, &daemon);

        // A conexão de controle cai com o daemon vivo: a reabertura passa
        // pelo socket encaminhado e acha o mesmo daemon.
        client.break_control();
        wait_closed(&client);
        client.list().expect("reabre pelo forward");

        drop(client);
        stream_forward::cancel_in(&make, host.forward_dir.path(), fwd).unwrap();
        host.assert_forward_undone();
    }

    /// A [`BridgeDial`](super::super::bridge::BridgeDial) de verdade, contando
    /// quantas pontes (o `ssh` de cada conexão) seguem de pé.
    struct CountedDial {
        inner: super::super::bridge::BridgeDial,
        alive: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct Counted {
        _bridge: crate::daemon::client::Keep,
        alive: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Drop for Counted {
        fn drop(&mut self) {
            self.alive.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl crate::daemon::client::Dial for CountedDial {
        fn dial(&self) -> Result<(UnixStream, crate::daemon::client::Keep), String> {
            let (stream, bridge) = self.inner.dial()?;
            self.alive.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let counted = Counted {
                _bridge: bridge,
                alive: Arc::clone(&self.alive),
            };
            Ok((stream, Arc::new(counted)))
        }
    }

    fn wait_alive(alive: &std::sync::atomic::AtomicUsize, want: usize) {
        let started = Instant::now();
        while alive.load(std::sync::atomic::Ordering::SeqCst) != want {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "pontes de pé: {} (esperado {want})",
                alive.load(std::sync::atomic::Ordering::SeqCst)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn cliente_pela_ponte_fala_com_o_daemon_sem_pid_e_larga_cada_ssh() {
        let daemon = Daemon::start();
        let host = FakeHost::new("relay");
        let ssh = host.ssh.clone();
        let socket = daemon.socket().display().to_string();
        let alive = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dial = CountedDial {
            inner: super::super::bridge::BridgeDial {
                make: Arc::new(move || Command::new(&ssh)),
                alias: "host-de-teste".into(),
                path: locate::candidate_path("9.9.9").unwrap(),
                socket: socket.clone(),
            },
            alive: Arc::clone(&alive),
        };

        let client =
            DaemonClient::connect_via(Connector::Bridge(Arc::new(dial)), Duration::from_secs(10))
                .unwrap();
        exercise_remote_client(&client, &daemon);
        // Controle + dados do PTY: um `ssh` exec cada, para o mesmo socket.
        let argv = host.lines("bridge-argv");
        assert_eq!(argv.len(), 2, "{argv:?}");
        assert!(argv.iter().all(|l| l.ends_with(&socket)), "{argv:?}");
        // O PTY saiu: a ponte dos dados dele sai junto; a do controle fica.
        wait_alive(&alive, 1);

        // A reabertura sobe outra ponte e larga a velha.
        client.break_control();
        wait_closed(&client);
        client.list().expect("reabre por outra ponte");
        assert_eq!(host.bridges(), 3);
        wait_alive(&alive, 1);

        // Uma sessão viva e o app larga o par e o cliente: como no local, a
        // conexão de dados fica até o `Exit` (ou o `Detach`); a de controle
        // sai com o cliente.
        let id = Uuid::new_v4();
        let pair = client
            .spawn_remote(
                id,
                remote_spawn("sleep 30"),
                PtySize::default(),
                Sweep::Never,
            )
            .unwrap();
        assert!(attached(&daemon, id));
        wait_alive(&alive, 2);
        drop(pair);
        drop(client);
        wait_alive(&alive, 1);
        daemon.kill(id);
        wait_alive(&alive, 0);
    }
}
