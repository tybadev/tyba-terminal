//! Achar e conferir o `tyba-ptyd` num host SSH (bloco R1.4), só leitura:
//! nada é instalado, nenhum daemon sobe, nada é encaminhado.
//!
//! Uma ida só pelo construtor único do `ssh` (o master do host): `uname -s -m`,
//! `id -u`, o `stat` sem seguir symlink de cada elo da cadeia (`$HOME`,
//! `~/.tyba`, `~/.tyba/remote-server`, o binário; todos do usuário e sem
//! escrita de grupo/outros) e o sha256 do binário. O
//! candidato **nunca é executado** — nem `--version`. Decisão 10 do dono
//! (2026-12-02): o binário que já está no host só serve se o sha256 bater com
//! o que o TYBA leva para aquele alvo; senão é `Mismatch` e o TYBA envia o
//! dele (bloco seguinte).
//!
//! O script remoto é texto fixo; o único dado que entra é a cadeia até o
//! candidato, montada aqui com a versão do crate (conferida) e passada como
//! argumentos, entre aspas simples.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::AppError;

/// Pasta da instalação no host, relativa ao `$HOME` remoto. É a
/// `~/.tyba/remote-server` da proposta do companheiro remoto
/// (`ssh/proposta-h5-ssh-integrado`): desinstalar é apagar a pasta.
pub const REMOTE_INSTALL_DIR: &str = ".tyba/remote-server";

/// Saída que se aceita do host: tudo o que o script imprime cabe folgado.
const MAX_OUTPUT: u64 = 4096;
/// Prazo da ida inteira. O sha256 de um binário de poucos MB é rápido; o
/// resto é latência.
pub(super) const DEADLINE: Duration = Duration::from_secs(30);

/// Uma linha, sem aspas simples nem barra invertida: passa igual por sh,
/// bash, zsh, fish e csh como shell de login do host. Os argumentos são a
/// cadeia relativa ao `$HOME` (`.tyba`, `.tyba/remote-server`, o binário);
/// cada elo, a começar pelo próprio `$HOME`, sai num `stat` sem seguir
/// symlink, e o primeiro symlink ou ausente encerra. No macOS o `stat` é o
/// `/usr/bin/stat`: um GNU do Homebrew no PATH não entende `-f`. Só um
/// arquivo comum (`-f`, depois de recusado o symlink) é lido: FIFO ou
/// dispositivo no lugar não trava a leitura.
const SCRIPT: &str = "echo \"os $(uname -s -m)\"; \
echo \"uid $(id -u)\"; \
if [ \"$(uname -s)\" = Darwin ]; then st() { /usr/bin/stat -f \"bsd %p %u\" \"$1\"; }; \
else st() { stat -c \"gnu %f %u\" \"$1\"; }; fi; \
n=0; q=$HOME; \
for c in \"\" \"$@\"; do \
if [ -n \"$c\" ]; then q=\"$HOME/$c\"; fi; \
if [ -L \"$q\" ]; then echo \"link $n\"; exit 0; fi; \
if [ ! -e \"$q\" ]; then echo \"missing $n\"; exit 0; fi; \
s=$(st \"$q\") || exit 3; \
echo \"stat $n $s\"; \
n=$((n+1)); \
done; \
if [ ! -f \"$q\" ]; then echo notfile; exit 0; fi; \
if command -v sha256sum >/dev/null 2>&1; then h=$(sha256sum < \"$q\") || exit 3; \
elif command -v shasum >/dev/null 2>&1; then h=$(shasum -a 256 < \"$q\") || exit 3; \
else echo nohash; exit 0; fi; \
echo \"hash $h\"";

/// Os alvos para que o TYBA leva o `tyba-ptyd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    LinuxX86_64,
    LinuxAarch64,
    MacosX86_64,
    MacosAarch64,
}

impl Target {
    /// Pela saída do `uname -s -m`. Qualquer outra combinação não tem binário.
    pub fn from_uname(os: &str, arch: &str) -> Option<Self> {
        match (os, arch) {
            ("Linux", "x86_64") => Some(Self::LinuxX86_64),
            ("Linux", "aarch64") => Some(Self::LinuxAarch64),
            ("Darwin", "x86_64") => Some(Self::MacosX86_64),
            ("Darwin", "arm64") => Some(Self::MacosAarch64),
            _ => None,
        }
    }
}

/// Os elos da cadeia, do `$HOME` ao binário. Qualquer um que outro usuário
/// possa trocar troca o binário depois da conferência.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    Home,
    /// `~/.tyba`
    TybaDir,
    /// `~/.tyba/remote-server`
    InstallDir,
    Binary,
}

const CHAIN: [Component; 4] = [
    Component::Home,
    Component::TybaDir,
    Component::InstallDir,
    Component::Binary,
];

/// Por que um elo não é confiável o bastante nem para conferir o hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsafeReason {
    Symlink,
    /// Pasta da cadeia que não é pasta.
    NotDirectory,
    NotRegularFile,
    /// Dono diferente do usuário do SSH.
    NotOwned,
    /// Gravável pelo grupo ou por todos.
    Writable,
}

/// O que se achou no host. `path` é relativo ao `$HOME` remoto.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Located {
    /// Cadeia inteira do usuário, sem escrita de outros, binário executável
    /// pelo dono e com o sha256 esperado.
    Ready { target: Target, path: String },
    /// O binário (ou a pasta dele) não existe; a cadeia que existe é segura.
    Missing { target: Target },
    /// Existe e é seguro, mas o sha256 não é o do TYBA ou o dono não pode
    /// executar: o bloco seguinte reinstala.
    Mismatch { target: Target, path: String },
    /// Um elo da cadeia não se confere: symlink, outro tipo, outro dono,
    /// gravável. Nunca se sobrescreve; o dono é avisado.
    Unsafe {
        target: Target,
        path: String,
        component: Component,
        reason: UnsafeReason,
    },
    /// SO/arquitetura sem binário do TYBA (inclusive alvo para o qual o
    /// `expected` não tem hash).
    Unsupported { os: String, arch: String },
    /// O host não tem `sha256sum` nem `shasum`: não há como conferir.
    NoHashTool { target: Target, path: String },
}

#[derive(Debug)]
pub enum LocateError {
    /// Host de senha sem sessão aberta, ou `ssh` que não roda.
    Session(AppError),
    /// O `ssh` ou o script saiu com erro.
    Failed { code: Option<i32>, detail: String },
    /// O host não respondeu no prazo.
    Timeout,
    /// Saída fora do formato: nada nela é usado.
    Malformed { detail: String },
}

impl std::fmt::Display for LocateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(err) => write!(f, "{err}"),
            Self::Failed { code, detail } => {
                write!(
                    f,
                    "falha ao procurar o tyba-ptyd no host ({code:?}): {detail}"
                )
            }
            Self::Timeout => f.write_str("o host não respondeu a tempo"),
            Self::Malformed { detail } => write!(f, "resposta inesperada do host: {detail}"),
        }
    }
}

impl std::error::Error for LocateError {}

pub(super) fn malformed(detail: impl Into<String>) -> LocateError {
    LocateError::Malformed {
        detail: detail.into(),
    }
}

/// Versão que cabe num nome de arquivo sem quoting nenhum.
fn safe_version(v: &str) -> bool {
    !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// `.tyba/remote-server/tyba-ptyd-<versão>`, relativo ao `$HOME` remoto.
pub fn candidate_path(version: &str) -> Option<String> {
    safe_version(version).then(|| format!("{REMOTE_INSTALL_DIR}/tyba-ptyd-{version}"))
}

/// Os elos depois do `$HOME`: `.tyba`, `.tyba/remote-server`, o binário.
fn chain_args(path: &str) -> Vec<String> {
    let mut acc = String::new();
    path.split('/')
        .map(|part| {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            acc.clone()
        })
        .collect()
}

/// O comando que o shell de login do host recebe.
fn remote_command(path: &str) -> String {
    use crate::files::remote::sftpwire::sh_quote;
    let mut cmd = format!("sh -c {} tyba-locate", sh_quote(SCRIPT));
    for arg in chain_args(path) {
        cmd.push(' ');
        cmd.push_str(&sh_quote(&arg));
    }
    cmd
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stat {
    pub(super) mode: u32,
    pub(super) uid: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Hash {
    Sum([u8; 32]),
    NoTool,
    NotFile,
}

/// Como a cadeia terminou depois dos `stat`.
#[derive(Debug, PartialEq, Eq)]
enum End {
    Missing(usize),
    Link(usize),
    /// Os quatro elos existem; o que veio do binário.
    Hash(Hash),
}

#[derive(Debug, PartialEq, Eq)]
struct Probe {
    os: String,
    arch: String,
    uid: u32,
    stats: Vec<Stat>,
    end: End,
}

pub(super) fn parse_uid(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `gnu <modo hex> <uid>` (`stat -c "%f %u"`) ou `bsd <modo octal> <uid>`
/// (`stat -f "%p %u"`). Os dois trazem o tipo junto das permissões.
pub(super) fn parse_stat(rest: &str) -> Option<Stat> {
    let fields: Vec<&str> = rest.split(' ').collect();
    let [flavor, mode, uid] = fields.as_slice() else {
        return None;
    };
    let radix = match *flavor {
        "gnu" => 16,
        "bsd" => 8,
        _ => return None,
    };
    if mode.is_empty() || mode.len() > 7 || !mode.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    Some(Stat {
        mode: u32::from_str_radix(mode, radix).ok()?,
        uid: parse_uid(uid)?,
    })
}

/// `<64 hex>  -`, a saída de `sha256sum`/`shasum -a 256` lendo do stdin.
pub(super) fn parse_hash(rest: &str) -> Option<[u8; 32]> {
    let (hex, tail) = rest.split_once("  ")?;
    if tail != "-" || hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let pair = hex.get(i * 2..i * 2 + 2)?;
        if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// `<palavra> <n>[ <resto>]`, com `n` exatamente o índice esperado.
pub(super) fn indexed<'a>(line: &'a str, word: &str, n: usize) -> Option<&'a str> {
    let rest = line.strip_prefix(word)?.strip_prefix(' ')?;
    let (idx, tail) = rest.split_once(' ').unwrap_or((rest, ""));
    (idx == n.to_string()).then_some(tail)
}

/// Linha a linha, na ordem do script, e nada além: linha a mais, a menos ou
/// fora do formato é `Malformed`.
fn parse_probe(raw: &[u8]) -> Result<Probe, LocateError> {
    let text = std::str::from_utf8(raw).map_err(|_| malformed("saída não é UTF-8"))?;
    let text = text
        .strip_suffix('\n')
        .ok_or_else(|| malformed("saída sem a quebra final"))?;
    let mut lines = text.split('\n');
    let mut next = |what: &str| {
        lines
            .next()
            .ok_or_else(|| malformed(format!("faltou a linha {what}")))
    };

    let os_line = next("os")?;
    let (os, arch) = os_line
        .strip_prefix("os ")
        .and_then(|r| r.split_once(' '))
        .filter(|(o, a)| {
            let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic());
            ok(o) && ok(a)
        })
        .ok_or_else(|| malformed(format!("linha do uname: {os_line:?}")))?;
    let uid_line = next("uid")?;
    let uid = uid_line
        .strip_prefix("uid ")
        .and_then(parse_uid)
        .ok_or_else(|| malformed(format!("linha do id: {uid_line:?}")))?;

    let mut stats = Vec::new();
    let end = loop {
        let n = stats.len();
        let line = next("da cadeia")?;
        if n == CHAIN.len() {
            break End::Hash(match line {
                "notfile" => Hash::NotFile,
                "nohash" => Hash::NoTool,
                line => Hash::Sum(
                    line.strip_prefix("hash ")
                        .and_then(parse_hash)
                        .ok_or_else(|| malformed(format!("linha do hash: {line:?}")))?,
                ),
            });
        }
        if indexed(line, "link", n) == Some("") {
            break End::Link(n);
        }
        if indexed(line, "missing", n) == Some("") {
            break End::Missing(n);
        }
        let stat = indexed(line, "stat", n)
            .and_then(parse_stat)
            .ok_or_else(|| malformed(format!("linha do stat: {line:?}")))?;
        stats.push(stat);
    };
    if lines.next().is_some() {
        return Err(malformed("linhas a mais"));
    }
    Ok(Probe {
        os: os.to_string(),
        arch: arch.to_string(),
        uid,
        stats,
        end,
    })
}

pub(super) const S_IFMT: u32 = 0o170000;
pub(super) const S_IFDIR: u32 = 0o040000;
pub(super) const S_IFREG: u32 = 0o100000;

/// A decisão, sem I/O.
fn decide(
    probe: Probe,
    path: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<Located, LocateError> {
    let unsupported = || Located::Unsupported {
        os: probe.os.clone(),
        arch: probe.arch.clone(),
    };
    let Some(target) = Target::from_uname(&probe.os, &probe.arch) else {
        return Ok(unsupported());
    };
    let Some(want) = expected(target) else {
        return Ok(unsupported());
    };
    let path = path.to_string();
    let unsafe_ = |component, reason| Located::Unsafe {
        target,
        path: path.clone(),
        component,
        reason,
    };
    for (stat, &component) in probe.stats.iter().zip(CHAIN.iter()) {
        let kind = stat.mode & S_IFMT;
        if component == Component::Binary {
            if kind != S_IFREG {
                return match probe.end {
                    End::Hash(Hash::NotFile) => {
                        Ok(unsafe_(component, UnsafeReason::NotRegularFile))
                    }
                    _ => Err(malformed("stat diz que não é arquivo comum e o hash veio")),
                };
            }
        } else if kind != S_IFDIR {
            return Ok(unsafe_(component, UnsafeReason::NotDirectory));
        }
        if stat.uid != probe.uid {
            return Ok(unsafe_(component, UnsafeReason::NotOwned));
        }
        if stat.mode & 0o022 != 0 {
            return Ok(unsafe_(component, UnsafeReason::Writable));
        }
    }
    let got = match probe.end {
        End::Link(n) => return Ok(unsafe_(CHAIN[n], UnsafeReason::Symlink)),
        End::Missing(0) => {
            return Err(LocateError::Failed {
                code: None,
                detail: "o $HOME do host não existe".into(),
            })
        }
        End::Missing(_) => return Ok(Located::Missing { target }),
        End::Hash(Hash::NotFile) => {
            return Err(malformed("stat diz arquivo comum e o teste -f não"))
        }
        End::Hash(Hash::NoTool) => None,
        End::Hash(Hash::Sum(got)) => Some(got),
    };
    // Sem execução para o dono o `exec` do bloco seguinte daria EACCES.
    if probe.stats[CHAIN.len() - 1].mode & 0o100 == 0 {
        return Ok(Located::Mismatch { target, path });
    }
    match got {
        None => Ok(Located::NoHashTool { target, path }),
        Some(got) if got == want => Ok(Located::Ready { target, path }),
        Some(_) => Ok(Located::Mismatch { target, path }),
    }
}

pub(super) fn kill_group(child: &mut Child) {
    // O `ssh` pode ter filhos (ProxyJump, ProxyCommand): o grupo inteiro sai.
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `killpg` só manda um sinal ao grupo que o filho lidera.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

pub(super) fn capped(stream: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut stream = stream;
        let mut buf = Vec::new();
        let _ = (&mut stream).take(MAX_OUTPUT + 1).read_to_end(&mut buf);
        // O resto é descartado, mas lido: com o pipe cheio o `ssh` não sai.
        let _ = std::io::copy(&mut stream, &mut std::io::sink());
        buf
    })
}

/// Roda `remote` (já com quoting) no host pelo construtor único, com prazo,
/// saída capada e `killpg` no estouro. O `install` usa o mesmo caminho.
pub(super) fn run_in(
    make: &dyn Fn() -> Command,
    alias: &str,
    remote: &str,
    deadline: Duration,
) -> Result<Vec<u8>, LocateError> {
    use std::os::unix::process::CommandExt;

    let mut cmd = make();
    cmd.args(crate::files::remote::sftpwire::SSH_LIVENESS_OPTS)
        .arg("--")
        .arg(alias)
        .arg(remote)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        LocateError::Session(AppError::new("ssh.query_failed").with("detail", e.to_string()))
    })?;
    let stdout = capped(child.stdout.take().expect("stdout piped"));
    let stderr = capped(child.stderr.take().expect("stderr piped"));
    let until = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= until => {
                kill_group(&mut child);
                let _ = child.wait();
                return Err(LocateError::Timeout);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                return Err(LocateError::Failed {
                    code: None,
                    detail: e.to_string(),
                })
            }
        }
    };
    let out = stdout.join().unwrap_or_default();
    let err = stderr.join().unwrap_or_default();
    if !status.success() {
        let text = String::from_utf8_lossy(&err);
        let detail = text
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("sem mensagem")
            .to_string();
        return Err(LocateError::Failed {
            code: status.code(),
            detail,
        });
    }
    if out.len() as u64 > MAX_OUTPUT {
        return Err(malformed("saída grande demais"));
    }
    Ok(out)
}

pub(super) fn locate_with(
    make: &dyn Fn() -> Command,
    alias: &str,
    version: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
    deadline: Duration,
) -> Result<Located, LocateError> {
    let path = candidate_path(version)
        .ok_or_else(|| malformed(format!("versão {version:?} não cabe num nome de arquivo")))?;
    let raw = run_in(make, alias, &remote_command(&path), deadline)?;
    decide(parse_probe(&raw)?, &path, expected)
}

/// Procura o `tyba-ptyd` desta versão no host `alias` e confere o sha256
/// contra `expected(alvo)`. Só leitura; o candidato nunca é executado.
pub fn locate(
    alias: &str,
    expected: &dyn Fn(Target) -> Option<[u8; 32]>,
) -> Result<Located, LocateError> {
    crate::ssh::command::require_session_if_password(alias).map_err(LocateError::Session)?;
    locate_with(
        &crate::ssh::command::std_command,
        alias,
        tyba_ptyd::VERSION,
        expected,
        DEADLINE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn any_target(h: [u8; 32]) -> impl Fn(Target) -> Option<[u8; 32]> {
        move |_| Some(h)
    }

    fn canned(out: &str) -> Result<Located, LocateError> {
        decide(parse_probe(out.as_bytes())?, "p", &any_target([0xaa; 32]))
    }

    #[test]
    fn alvos_suportados_e_o_resto_nao() {
        assert_eq!(
            Target::from_uname("Linux", "x86_64"),
            Some(Target::LinuxX86_64)
        );
        assert_eq!(
            Target::from_uname("Linux", "aarch64"),
            Some(Target::LinuxAarch64)
        );
        assert_eq!(
            Target::from_uname("Darwin", "arm64"),
            Some(Target::MacosAarch64)
        );
        assert_eq!(
            Target::from_uname("Darwin", "x86_64"),
            Some(Target::MacosX86_64)
        );
        for (os, arch) in [
            ("Linux", "armv7l"),
            ("Linux", "arm64"),
            ("Darwin", "aarch64"),
            ("FreeBSD", "amd64"),
            ("linux", "x86_64"),
        ] {
            assert_eq!(Target::from_uname(os, arch), None, "{os} {arch}");
        }
    }

    #[test]
    fn caminho_do_candidato_e_constante_e_versao_conferida() {
        assert_eq!(
            candidate_path("0.8.1").as_deref(),
            Some(".tyba/remote-server/tyba-ptyd-0.8.1")
        );
        assert!(candidate_path(tyba_ptyd::VERSION).is_some());
        for bad in ["", "1.0/../x", "1 0", "1'0", "1;0", "$(x)"] {
            assert_eq!(candidate_path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn script_atravessa_qualquer_shell_de_login() {
        assert!(!SCRIPT.contains(['\'', '\\', '\n']));
        assert_eq!(
            remote_command(".tyba/remote-server/tyba-ptyd-1"),
            format!(
                "sh -c '{SCRIPT}' tyba-locate '.tyba' '.tyba/remote-server' \
                 '.tyba/remote-server/tyba-ptyd-1'"
            )
        );
        assert_eq!(
            chain_args(&candidate_path("0.8.1").unwrap()).len() + 1,
            CHAIN.len(),
            "um argumento por elo depois do $HOME"
        );
    }

    #[test]
    fn stat_gnu_e_bsd() {
        assert_eq!(
            parse_stat("gnu 81ed 1000"),
            Some(Stat {
                mode: 0o100755,
                uid: 1000
            })
        );
        assert_eq!(
            parse_stat("bsd 100755 501"),
            Some(Stat {
                mode: 0o100755,
                uid: 501
            })
        );
        assert_eq!(
            parse_stat("bsd 120755 501").map(|s| s.mode & S_IFMT),
            Some(0o120000)
        );
        for bad in [
            "gnu 81ed",
            "gnu 81ed 1000 x",
            "bsd 81ed 501",
            "gnu 81ed -1",
            "gnu  81ed 1000",
            "xyz 81ed 1000",
            "gnu 81ed 1000\r",
            "gnu ffffffffff 1000",
        ] {
            assert_eq!(parse_stat(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hash_so_com_64_hex_e_stdin() {
        assert_eq!(parse_hash(&format!("{HASH_A}  -")), Some([0xaa; 32]));
        assert_eq!(
            parse_hash(&format!("{}  -", HASH_A.to_uppercase())),
            Some([0xaa; 32])
        );
        for bad in [
            format!("{}  -", &HASH_A[..62]),
            format!("{HASH_A}a  -"),
            format!("{HASH_A}  arquivo"),
            format!("{HASH_A} -"),
            format!("{}g  -", &HASH_A[..63]),
            HASH_A.to_string(),
            "+a".repeat(32) + "  -",
        ] {
            assert_eq!(parse_hash(&bad), None, "{bad:?}");
        }
    }

    /// Saída de um Linux com as três pastas sãs, `uid 1000`, e o resto.
    fn linux(tail: &str) -> String {
        format!(
            "os Linux x86_64\nuid 1000\nstat 0 gnu 41ed 1000\nstat 1 gnu 41c0 1000\n\
             stat 2 gnu 41c0 1000\n{tail}"
        )
    }

    fn unsafe_at(component: Component, reason: UnsafeReason) -> Located {
        Located::Unsafe {
            target: Target::LinuxX86_64,
            path: "p".into(),
            component,
            reason,
        }
    }

    #[test]
    fn cada_resultado_pela_saida() {
        let t = Target::LinuxX86_64;
        let p = || "p".to_string();
        assert_eq!(
            canned(&linux(&format!("stat 3 gnu 81ed 1000\nhash {HASH_A}  -\n"))).unwrap(),
            Located::Ready {
                target: t,
                path: p()
            }
        );
        assert_eq!(
            canned(&linux(&format!(
                "stat 3 gnu 81ed 1000\nhash {}  -\n",
                "b".repeat(64)
            )))
            .unwrap(),
            Located::Mismatch {
                target: t,
                path: p()
            }
        );
        assert_eq!(
            canned(&linux("missing 3\n")).unwrap(),
            Located::Missing { target: t }
        );
        // Pasta ainda não criada é o mesmo que binário ausente.
        for out in [
            "os Linux x86_64\nuid 1000\nstat 0 gnu 41ed 1000\nmissing 1\n",
            "os Linux x86_64\nuid 1000\nstat 0 gnu 41ed 1000\nstat 1 gnu 41c0 1000\nmissing 2\n",
        ] {
            assert_eq!(
                canned(out).unwrap(),
                Located::Missing { target: t },
                "{out}"
            );
        }
        assert_eq!(
            canned(&linux("stat 3 gnu 81ed 1000\nnohash\n")).unwrap(),
            Located::NoHashTool {
                target: t,
                path: p()
            }
        );
        assert_eq!(
            canned(
                "os Darwin arm64\nuid 501\nstat 0 bsd 40755 501\nstat 1 bsd 40700 501\n\
                 stat 2 bsd 40700 501\nstat 3 bsd 100755 501\nnohash\n"
            )
            .unwrap(),
            Located::NoHashTool {
                target: Target::MacosAarch64,
                path: p()
            }
        );
        assert_eq!(
            canned("os FreeBSD amd64\nuid 1001\nstat 0 gnu 41ed 1001\nmissing 1\n").unwrap(),
            Located::Unsupported {
                os: "FreeBSD".into(),
                arch: "amd64".into()
            }
        );
    }

    #[test]
    fn binario_sem_execucao_do_dono_e_mismatch() {
        // 0644 com o hash certo: o `exec` do bloco seguinte daria EACCES.
        assert_eq!(
            canned(&linux(&format!("stat 3 gnu 81a4 1000\nhash {HASH_A}  -\n"))).unwrap(),
            Located::Mismatch {
                target: Target::LinuxX86_64,
                path: "p".into()
            }
        );
    }

    #[test]
    fn cada_elo_da_cadeia_e_conferido() {
        use Component::*;
        use UnsafeReason::*;
        let binary_ok = format!("stat 3 gnu 81ed 1000\nhash {HASH_A}  -\n");
        // (modo e dono dos elos 0..=2, elo e motivo esperados)
        let cases = [
            (["41ff 1000", "41c0 1000", "41c0 1000"], Home, Writable),
            (["41ed 0", "41c0 1000", "41c0 1000"], Home, NotOwned),
            (["41ed 1000", "41c0 1001", "41c0 1000"], TybaDir, NotOwned),
            (["41ed 1000", "41f0 1000", "41c0 1000"], TybaDir, Writable),
            (
                ["41ed 1000", "81c0 1000", "41c0 1000"],
                TybaDir,
                NotDirectory,
            ),
            (
                ["41ed 1000", "41c0 1000", "41ff 1000"],
                InstallDir,
                Writable,
            ),
            (
                ["41ed 1000", "41c0 1000", "41c6 1000"],
                InstallDir,
                Writable,
            ),
            (["41ed 1000", "41c0 1000", "41c0 0"], InstallDir, NotOwned),
            (
                ["41ed 1000", "41c0 1000", "a1ff 1000"],
                InstallDir,
                NotDirectory,
            ),
        ];
        for (dirs, component, reason) in cases {
            let mut out = "os Linux x86_64\nuid 1000\n".to_string();
            for (i, d) in dirs.iter().enumerate() {
                out.push_str(&format!("stat {i} gnu {d}\n"));
            }
            out.push_str(&binary_ok);
            assert_eq!(canned(&out).unwrap(), unsafe_at(component, reason), "{out}");
        }
        // Elo inseguro antes de uma pasta ausente ainda é inseguro.
        assert_eq!(
            canned("os Linux x86_64\nuid 1000\nstat 0 gnu 41ff 1000\nmissing 1\n").unwrap(),
            unsafe_at(Home, Writable)
        );
        for (n, component) in [(0, Home), (1, TybaDir), (2, InstallDir), (3, Binary)] {
            let mut out = "os Linux x86_64\nuid 1000\n".to_string();
            for i in 0..n {
                out.push_str(&format!("stat {i} gnu 41c0 1000\n"));
            }
            out.push_str(&format!("link {n}\n"));
            assert_eq!(
                canned(&out).unwrap(),
                unsafe_at(component, Symlink),
                "{out}"
            );
        }
        assert_eq!(
            canned(&linux("stat 3 gnu 41c0 1000\nnotfile\n")).unwrap(),
            unsafe_at(Binary, NotRegularFile)
        );
        assert_eq!(
            canned(&linux(&format!("stat 3 gnu 81ed 0\nhash {HASH_A}  -\n"))).unwrap(),
            unsafe_at(Binary, NotOwned)
        );
        for mode in ["81fd", "81ef"] {
            assert_eq!(
                canned(&linux(&format!(
                    "stat 3 gnu {mode} 1000\nhash {HASH_A}  -\n"
                )))
                .unwrap(),
                unsafe_at(Binary, Writable),
                "{mode}"
            );
        }
        assert!(matches!(
            canned("os Linux x86_64\nuid 1000\nmissing 0\n"),
            Err(LocateError::Failed { .. })
        ));
    }

    #[test]
    fn alvo_sem_hash_esperado_e_unsupported() {
        let out = linux("missing 3\n").replace("x86_64", "aarch64");
        let probe = parse_probe(out.as_bytes()).unwrap();
        let only_x86 = |t| (t == Target::LinuxX86_64).then_some([0; 32]);
        assert_eq!(
            decide(probe, "p", &only_x86).unwrap(),
            Located::Unsupported {
                os: "Linux".into(),
                arch: "aarch64".into()
            }
        );
    }

    #[test]
    fn saida_hostil_falha_fechado() {
        let good_hash = format!("hash {HASH_A}  -");
        let head = "os Linux x86_64\nuid 1000\n";
        for out in [
            String::new(),
            linux("missing 3"),
            linux("missing 3\nextra\n"),
            format!("banner do bashrc\n{}", linux("missing 3\n")),
            "os Linux x86_64\nuid 1000\r\nmissing 1\n".into(),
            "os Linux\nuid 1000\nmissing 1\n".into(),
            "os Linux x86_64 extra\nuid 1000\nmissing 1\n".into(),
            "os Linux x86_64\nuid mil\nmissing 1\n".into(),
            // Índice fora de ordem, repetido ou sem índice.
            format!("{head}stat 1 gnu 41ed 1000\nmissing 2\n"),
            format!("{head}stat 0 gnu 41ed 1000\nstat 0 gnu 41ed 1000\nmissing 2\n"),
            format!("{head}stat 0 gnu 41ed 1000\nmissing\n"),
            format!("{head}stat 0 gnu 41ed 1000\nmissing 1 x\n"),
            format!("{head}link 00\n"),
            format!("{head}stat gnu 41ed 1000\nmissing 1\n"),
            // A saída da versão sem cadeia.
            format!("{head}stat gnu 81ed 1000\n{good_hash}\n"),
            linux("stat 3 gnu 81ed 1000\n"),
            linux(&format!("stat 3 gnu 81ed 1000\n{good_hash}\n{good_hash}\n")),
            linux(&format!(
                "stat 3 gnu 81ed 1000\nstat 4 gnu 81ed 1000\n{good_hash}\n"
            )),
            linux(&format!(
                "stat 3 gnu 81ed 1000\nhash {}  -\n",
                &HASH_A[..60]
            )),
            linux(&format!("stat 3 gnu 81ed 1000\nhash {HASH_A}  /x\n")),
            linux(&format!("{good_hash}\n")),
            // Inconsistências entre stat e o teste `-f`.
            linux("stat 3 gnu 81ed 1000\nnotfile\n"),
            linux(&format!("stat 3 gnu 41ed 1000\n{good_hash}\n")),
        ] {
            assert!(
                matches!(canned(&out), Err(LocateError::Malformed { .. })),
                "{out:?} → {:?}",
                canned(&out)
            );
        }
        assert!(matches!(
            parse_probe(b"os Linux x86_64\nuid 1\nmissing 0\n\xff\n"),
            Err(LocateError::Malformed { .. })
        ));
    }

    /// `ssh` falso: grava o argv e roda o comando remoto (último argumento)
    /// com `sh` local, num `$HOME` de teste — o script de verdade, contra o
    /// `stat` e o `sha256sum`/`shasum` desta máquina.
    struct FakeHost {
        home: tempfile::TempDir,
        record: tempfile::TempDir,
        script: PathBuf,
    }

    impl FakeHost {
        fn new() -> Self {
            Self::build(None, None)
        }

        /// `path`: o PATH do "host"; `body`: corpo inteiro no lugar do `sh`.
        fn build(path: Option<&str>, body: Option<&str>) -> Self {
            let home = tempfile::tempdir().unwrap();
            chmod(home.path(), 0o700);
            let record = tempfile::tempdir().unwrap();
            let script = record.path().join("fake-ssh");
            let path = path.map(|p| format!("PATH='{p}' ")).unwrap_or_default();
            let body = body.map(str::to_string).unwrap_or_else(|| {
                format!(
                    "for a; do last=$a; done\nHOME='{}' {path}exec /bin/sh -c \"$last\"",
                    home.path().display()
                )
            });
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}/argv'\n{body}\n",
                    record.path().display()
                ),
            )
            .unwrap();
            chmod(&script, 0o755);
            Self {
                home,
                record,
                script,
            }
        }

        fn with_body(body: &str) -> Self {
            Self::build(None, Some(body))
        }

        fn tyba_dir(&self) -> PathBuf {
            self.home.path().join(".tyba")
        }

        fn install_dir(&self) -> PathBuf {
            self.home.path().join(REMOTE_INSTALL_DIR)
        }

        fn candidate(&self) -> PathBuf {
            self.home.path().join(candidate_path("9.9.9").unwrap())
        }

        /// As pastas 0700 (como o bloco 5 cria), sem o binário.
        fn dirs(&self) {
            for dir in [self.tyba_dir(), self.install_dir()] {
                std::fs::create_dir_all(&dir).unwrap();
                chmod(&dir, 0o700);
            }
        }

        fn install(&self, content: &[u8], mode: u32) -> PathBuf {
            self.dirs();
            let path = self.candidate();
            std::fs::write(&path, content).unwrap();
            chmod(&path, mode);
            path
        }

        fn locate(&self, want: [u8; 32]) -> Result<Located, LocateError> {
            let script = self.script.clone();
            locate_with(
                &move || Command::new(&script),
                "host-de-teste",
                "9.9.9",
                &any_target(want),
                Duration::from_secs(10),
            )
        }

        fn argv(&self) -> Vec<String> {
            std::fs::read_to_string(self.record.path().join("argv"))
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    fn sha(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn assert_unsafe(got: Located, component: Component, reason: UnsafeReason) {
        assert!(
            matches!(
                got,
                Located::Unsafe { component: c, reason: r, .. } if c == component && r == reason
            ),
            "{got:?}, esperado {component:?}/{reason:?}"
        );
    }

    #[test]
    fn host_falso_pronto_quando_o_hash_bate() {
        let host = FakeHost::new();
        let marker = host.home.path().join("rodou");
        let body = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
        host.install(body.as_bytes(), 0o755);

        let got = host.locate(sha(body.as_bytes())).unwrap();

        match &got {
            Located::Ready { path, .. } => {
                assert_eq!(path, ".tyba/remote-server/tyba-ptyd-9.9.9")
            }
            other => panic!("{other:?}"),
        }
        assert!(!marker.exists(), "locate nunca executa o candidato");
        let argv = host.argv();
        let dash = argv
            .iter()
            .position(|a| a == "--")
            .expect("-- antes do alias");
        assert_eq!(argv[dash + 1], "host-de-teste");
        assert_eq!(argv.len(), dash + 3, "alias e o comando remoto, nada mais");
    }

    #[test]
    fn host_falso_mismatch_missing_e_inseguros() {
        let host = FakeHost::new();
        assert!(matches!(
            host.locate([0; 32]).unwrap(),
            Located::Missing { .. }
        ));
        host.dirs();
        assert!(matches!(
            host.locate([0; 32]).unwrap(),
            Located::Missing { .. }
        ));

        let path = host.install(b"outro binario", 0o755);
        assert!(matches!(
            host.locate(sha(b"tyba")).unwrap(),
            Located::Mismatch { .. }
        ));

        chmod(&path, 0o644);
        assert!(
            matches!(
                host.locate(sha(b"outro binario")).unwrap(),
                Located::Mismatch { .. }
            ),
            "hash certo sem execução do dono"
        );

        for mode in [0o775, 0o757] {
            chmod(&path, mode);
            assert_unsafe(
                host.locate(sha(b"outro binario")).unwrap(),
                Component::Binary,
                UnsafeReason::Writable,
            );
        }

        std::fs::remove_file(&path).unwrap();
        let real = host.home.path().join("real");
        std::fs::write(&real, b"tyba").unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_unsafe(
            host.locate(sha(b"tyba")).unwrap(),
            Component::Binary,
            UnsafeReason::Symlink,
        );

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_unsafe(
            host.locate(sha(b"tyba")).unwrap(),
            Component::Binary,
            UnsafeReason::NotRegularFile,
        );
    }

    #[test]
    fn host_falso_pasta_da_cadeia_insegura() {
        let host = FakeHost::new();
        let body = b"tyba";
        host.install(body, 0o755);
        assert!(matches!(
            host.locate(sha(body)).unwrap(),
            Located::Ready { .. }
        ));

        chmod(&host.install_dir(), 0o777);
        assert_unsafe(
            host.locate(sha(body)).unwrap(),
            Component::InstallDir,
            UnsafeReason::Writable,
        );
        chmod(&host.install_dir(), 0o700);

        chmod(&host.tyba_dir(), 0o770);
        assert_unsafe(
            host.locate(sha(body)).unwrap(),
            Component::TybaDir,
            UnsafeReason::Writable,
        );
        chmod(&host.tyba_dir(), 0o700);

        chmod(host.home.path(), 0o777);
        assert_unsafe(
            host.locate(sha(body)).unwrap(),
            Component::Home,
            UnsafeReason::Writable,
        );
        chmod(host.home.path(), 0o700);

        // ~/.tyba apontando para uma pasta aberta a todos, com o binário certo
        // lá dentro.
        let open = tempfile::tempdir().unwrap();
        chmod(open.path(), 0o777);
        let inner = open.path().join("remote-server");
        std::fs::create_dir(&inner).unwrap();
        chmod(&inner, 0o700);
        std::fs::write(inner.join("tyba-ptyd-9.9.9"), body).unwrap();
        chmod(&inner.join("tyba-ptyd-9.9.9"), 0o755);
        std::fs::remove_dir_all(host.tyba_dir()).unwrap();
        std::os::unix::fs::symlink(open.path(), host.tyba_dir()).unwrap();
        assert_unsafe(
            host.locate(sha(body)).unwrap(),
            Component::TybaDir,
            UnsafeReason::Symlink,
        );
    }

    #[test]
    fn fifo_no_lugar_nao_trava() {
        let host = FakeHost::new();
        host.dirs();
        let c = std::ffi::CString::new(host.candidate().as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: caminho válido terminado em NUL.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_unsafe(
            host.locate([0; 32]).unwrap(),
            Component::Binary,
            UnsafeReason::NotRegularFile,
        );
    }

    /// Homebrew com gnubin no PATH: o `stat` achado primeiro é GNU e não
    /// entende `-f`. No macOS o script usa o `/usr/bin/stat`.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ignora_stat_gnu_no_path() {
        let gnubin = tempfile::tempdir().unwrap();
        let fake = gnubin.path().join("stat");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho 'stat: invalid option -- f' >&2\nexit 1\n",
        )
        .unwrap();
        chmod(&fake, 0o755);
        let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", gnubin.path().display());
        let host = FakeHost::build(Some(&path), None);
        host.install(b"tyba", 0o755);

        assert!(matches!(
            host.locate(sha(b"tyba")).unwrap(),
            Located::Ready { .. }
        ));
    }

    #[test]
    fn ssh_que_falha_e_erro_com_motivo() {
        let host =
            FakeHost::with_body("echo 'ssh: connect to host x: Connection refused' >&2\nexit 255");
        match host.locate([0; 32]) {
            Err(LocateError::Failed { code, detail }) => {
                assert_eq!(code, Some(255));
                assert!(detail.contains("Connection refused"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn host_mudo_estoura_o_prazo() {
        let host = FakeHost::with_body("sleep 30");
        let script = host.script.clone();
        let start = Instant::now();
        let got = locate_with(
            &move || Command::new(&script),
            "h",
            "9.9.9",
            &any_target([0; 32]),
            Duration::from_millis(300),
        );
        assert!(matches!(got, Err(LocateError::Timeout)), "{got:?}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn saida_gigante_e_recusada() {
        let host = FakeHost::with_body("yes os Linux x86_64 | head -c 100000");
        assert!(matches!(
            host.locate([0; 32]),
            Err(LocateError::Malformed { .. })
        ));
    }

    #[test]
    fn sem_ferramenta_de_hash() {
        // PATH só com o que o script precisa fora o hash.
        let bin = tempfile::tempdir().unwrap();
        for tool in ["uname", "id", "stat"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
        }
        // O `sh -c` do comando remoto também precisa achar o `sh`.
        std::os::unix::fs::symlink("/bin/sh", bin.path().join("sh")).unwrap();
        let host = FakeHost::build(Some(&bin.path().display().to_string()), None);
        host.install(b"x", 0o755);

        assert!(matches!(
            host.locate(sha(b"x")).unwrap(),
            Located::NoHashTool { .. }
        ));
    }
}
