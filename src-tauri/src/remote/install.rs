//! Pôr o `tyba-ptyd` do próprio TYBA no host SSH, conferido (bloco R1.5).
//!
//! Ordem: confere o sha256 do binário local (bytes não conferidos nunca
//! saem daqui) → `locate` (`Ready` não faz nada; `Unsafe`, `Unsupported` e
//! `NoHashTool` param sem tocar em nada) → `$HOME` remoto, lido uma vez pelo
//! shell de login (o mesmo que o `locate` confere; o `pw_dir` em que o
//! sftp-server começa pode divergir) → pastas 0700 se faltam, e de novo o
//! `locate` para conferir o que se criou → envio por SFTP para um nome
//! temporário único na mesma pasta (criação exclusiva, 0700) → sha256 do
//! temporário no host → `rename` atômico sobre o nome final → `locate` de
//! novo, que tem de dar `Ready`. Qualquer falha depois de criado o
//! temporário tenta apagá-lo; com a conexão SFTP caída ele fica, e o próximo
//! `install` varre os temporários desta versão com mais de uma hora.
//!
//! Sem `fsync`: o binário só é usado depois de um `locate` que confere o
//! sha256 (decisão 10), então um arquivo truncado por queda de energia vira
//! `Mismatch` e é reinstalado, nunca executado.
//!
//! Sem consentimento aqui: a pergunta por host (decisão 2) é da camada que
//! chama.

use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::locate::{
    candidate_path, locate_with, parse_hash, run_in, LocateError, Located, Target, DEADLINE,
};
use crate::files::remote::fs::{RemoteError, RemoteFs};
use crate::files::remote::sftpwire::{sh_quote, SshRemote};

/// Teto do binário local: o musl estático tem ~1,3 MB.
const MAX_BINARY: u64 = 64 * 1024 * 1024;
/// Modo do binário: só o dono lê e executa. O daemon roda como o usuário do
/// SSH, e a pasta já é 0700; ninguém mais precisa dele.
const BINARY_MODE: u32 = 0o700;
pub(super) const DIR_MODE: u32 = 0o700;
/// Temporário mais velho que isto é de um `install` que perdeu a conexão.
pub(super) const STALE_TMP: u64 = 60 * 60;

/// `$HOME` e uid do shell de login. `printf "%s"` e não `echo`: o `echo` do
/// dash e do `sh` do macOS interpreta barra invertida (`\0102` vira `B`) e
/// escaparia do filtro. Mesmas regras do script do `locate`: sem aspas
/// simples nem barra invertida; o `echo` sozinho só põe a quebra.
pub(super) const HOME_SCRIPT: &str = "printf \"home %s\" \"$HOME\"; echo; echo \"uid $(id -u)\"";
/// sha256 do arquivo `$1` pelo stdin, como o `locate`.
const HASH_SCRIPT: &str =
    "if command -v sha256sum >/dev/null 2>&1; then h=$(sha256sum < \"$1\") || exit 3; \
elif command -v shasum >/dev/null 2>&1; then h=$(shasum -a 256 < \"$1\") || exit 3; \
else echo nohash; exit 0; fi; \
echo \"hash $h\"";
/// `mv` para servidor sem (ou que recusa) `posix-rename`; destino pasta ou symlink recusado
/// (o `mv` entraria nela).
const MV_SCRIPT: &str =
    "if [ -L \"$2\" ] || [ -d \"$2\" ]; then exit 3; fi; exec mv -f -- \"$1\" \"$2\"";

/// O que o `install` fez.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// Já estava lá, conferido; nada foi tocado.
    AlreadyReady { target: Target, path: String },
    /// Enviado e conferido por um `locate` final. `path` relativo ao `$HOME`.
    Installed { target: Target, path: String },
    /// O `locate` mandou parar (`Unsafe`, `Unsupported`, `NoHashTool`): nada
    /// foi tocado. `Unsafe` nunca se sobrescreve; o dono é avisado.
    Refused(Located),
}

#[derive(Debug)]
pub enum InstallError {
    /// O binário local não abre.
    LocalRead(String),
    /// O binário local não tem o sha256 esperado: nada foi enviado.
    LocalMismatch,
    /// `ssh` (locate, `$HOME`, hash, `mv`) falhou.
    Ssh(LocateError),
    /// `$HOME` remoto inutilizável (relativo, vazio, caracteres que não passam
    /// por todo shell de login entre aspas simples).
    Home(String),
    /// Falha no SFTP.
    Sftp(RemoteError),
    /// Um elo da cadeia não é pasta (o `locate` deveria ter recusado).
    NotDirectory(String),
    /// O host perdeu a ferramenta de hash entre o `locate` e o envio, ou não
    /// tinha (binário ausente não passa pelo hash no `locate`).
    NoHashTool,
    /// O que chegou ao host não é o que saiu daqui.
    RemoteMismatch,
    /// Depois do `rename`, o `locate` não deu `Ready`.
    NotReady(Located),
    /// Os hooks que chegaram ao host não são os que saíram daqui.
    HooksRemoteMismatch,
    /// Depois do `rename`, a pasta de hooks não se confirmou.
    HooksNotReady(super::hooks::HooksLocated),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LocalRead(e) => write!(f, "falha ao ler o tyba-ptyd local: {e}"),
            Self::LocalMismatch => {
                f.write_str("o tyba-ptyd local não confere com o sha256 do bundle")
            }
            Self::Ssh(e) => write!(f, "{e}"),
            Self::Home(d) => write!(f, "$HOME do host inutilizável: {d}"),
            Self::Sftp(e) => write!(f, "{e}"),
            Self::NotDirectory(p) => write!(f, "{p} no host não é uma pasta"),
            Self::NoHashTool => f.write_str("o host não tem sha256sum nem shasum"),
            Self::RemoteMismatch => f.write_str("o tyba-ptyd chegou ao host diferente do enviado"),
            Self::NotReady(l) => write!(f, "o tyba-ptyd instalado não se confirmou: {l:?}"),
            Self::HooksRemoteMismatch => {
                f.write_str("os hooks do TYBA chegaram ao host diferentes do enviado")
            }
            Self::HooksNotReady(l) => {
                write!(f, "a pasta de hooks instalada não se confirmou: {l:?}")
            }
        }
    }
}

impl std::error::Error for InstallError {}

impl From<LocateError> for InstallError {
    fn from(e: LocateError) -> Self {
        Self::Ssh(e)
    }
}

impl From<RemoteError> for InstallError {
    fn from(e: RemoteError) -> Self {
        Self::Sftp(e)
    }
}

/// Lê o binário local inteiro (os bytes que serão enviados são os mesmos
/// conferidos) e exige o sha256 esperado.
pub(super) fn read_verified(local: &Path, expected: &[u8; 32]) -> Result<Vec<u8>, InstallError> {
    let file = std::fs::File::open(local).map_err(|e| InstallError::LocalRead(e.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_BINARY + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| InstallError::LocalRead(e.to_string()))?;
    if bytes.len() as u64 > MAX_BINARY {
        return Err(InstallError::LocalRead("grande demais".into()));
    }
    let got: [u8; 32] = Sha256::digest(&bytes).into();
    if &got != expected {
        return Err(InstallError::LocalMismatch);
    }
    Ok(bytes)
}

/// `sh -c '<script>' <arg0> '<args>'...` para o shell de login do host.
pub(super) fn sh_command(script: &str, arg0: &str, args: &[&str]) -> String {
    let mut cmd = format!("sh -c {} {arg0}", sh_quote(script));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&sh_quote(a));
    }
    cmd
}

/// `(home, uid)`: `$HOME` absoluto, sem barra final, e que passa entre aspas
/// simples por sh, bash, zsh, fish e csh (sem `'`, `\`, `!` nem controle).
pub(super) fn parse_home(raw: &[u8]) -> Result<(String, u32), InstallError> {
    let bad = |d: &str| InstallError::Home(d.to_string());
    let text = std::str::from_utf8(raw).map_err(|_| bad("não é UTF-8"))?;
    let (home_line, uid_line) = text
        .strip_suffix('\n')
        .and_then(|t| t.rsplit_once('\n'))
        .ok_or_else(|| bad("resposta fora do formato"))?;
    let home = home_line
        .strip_prefix("home ")
        .ok_or_else(|| bad("resposta fora do formato"))?;
    let uid = uid_line
        .strip_prefix("uid ")
        .filter(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|u| u.parse().ok())
        .ok_or_else(|| bad("uid fora do formato"))?;
    if !home.starts_with('/') {
        return Err(bad("não é absoluto"));
    }
    if home
        .chars()
        .any(|c| c.is_control() || matches!(c, '\'' | '\\' | '!'))
    {
        return Err(bad("caractere que não passa pelo shell"));
    }
    Ok((home.trim_end_matches('/').to_string(), uid))
}

fn remote_hash(
    make: &dyn Fn() -> Command,
    alias: &str,
    path: &str,
    deadline: Duration,
) -> Result<[u8; 32], InstallError> {
    let out = run_in(
        make,
        alias,
        &sh_command(HASH_SCRIPT, "tyba-hash", &[path]),
        deadline,
    )?;
    match out.as_slice() {
        b"nohash\n" => Err(InstallError::NoHashTool),
        raw => std::str::from_utf8(raw)
            .ok()
            .and_then(|t| t.strip_prefix("hash "))
            .and_then(|t| t.strip_suffix('\n'))
            .and_then(parse_hash)
            .ok_or_else(|| {
                InstallError::Ssh(LocateError::Malformed {
                    detail: "linha do hash do temporário".into(),
                })
            }),
    }
}

/// Cria a pasta 0700 se falta. Nunca muda o modo de uma que existe; se outro
/// criou no meio, o `locate` que vem depois confere.
pub(super) fn ensure_dir(fs: &dyn RemoteFs, path: &str) -> Result<(), InstallError> {
    let is_dir = |fs: &dyn RemoteFs| match fs.lstat(path) {
        Ok(st) if st.is_dir() => Ok(true),
        Ok(_) => Err(InstallError::NotDirectory(path.to_string())),
        Err(RemoteError::NotFound) => Ok(false),
        Err(e) => Err(e.into()),
    };
    if is_dir(fs)? {
        return Ok(());
    }
    match fs.mkdir(path, DIR_MODE) {
        Ok(()) => Ok(()),
        Err(e) => match is_dir(fs) {
            Ok(true) => Ok(()),
            _ => Err(e.into()),
        },
    }
}

/// Envia, confere e renomeia. Devolve com o temporário já apagado em erro.
#[allow(clippy::too_many_arguments)]
fn upload(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    dir: &str,
    final_path: &str,
    version: &str,
    bytes: &[u8],
    expected: &[u8; 32],
    deadline: Duration,
) -> Result<(), InstallError> {
    let tmp = format!(
        "{dir}/.tyba-ptyd-{version}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    );
    let result = (|| {
        fs.write_new(&tmp, bytes, BINARY_MODE)?;
        if &remote_hash(make, alias, &tmp, deadline)? != expected {
            return Err(InstallError::RemoteMismatch);
        }
        // Servidor sem a extensão, ou que a recusa: `mv` pelo exec. O
        // `locate` final confere o resultado de qualquer jeito.
        if fs.posix_rename(&tmp, final_path).is_err() {
            run_in(
                make,
                alias,
                &sh_command(MV_SCRIPT, "tyba-mv", &[&tmp, final_path]),
                deadline,
            )?;
        }
        Ok(())
    })();
    if result.is_err() {
        // Com a conexão caída não apaga; a varredura do próximo `install`
        // leva.
        let _ = fs.remove(&tmp);
    }
    result
}

/// `.tyba-ptyd-<versão>.<32 hex>.tmp`, o nome que [`upload`] dá.
fn is_our_tmp(name: &str, version: &str) -> bool {
    name.strip_prefix(&format!(".tyba-ptyd-{version}."))
        .and_then(|r| r.strip_suffix(".tmp"))
        .is_some_and(|id| {
            id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Apaga temporários desta versão largados por um `install` que perdeu a
/// conexão: só arquivo comum, do uid do SSH, com mtime de mais de uma hora
/// (um `install` em curso noutra janela é mais novo). Melhor esforço: erro
/// aqui não impede o envio.
fn sweep_stale(fs: &dyn RemoteFs, dir: &str, version: &str, uid: u32) {
    const S_IFMT: u32 = 0o170000;
    const S_IFREG: u32 = 0o100000;
    let Ok(entries) = fs.readdir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for e in entries {
        let stale = e
            .stat
            .mtime
            .is_some_and(|m| now.saturating_sub(u64::from(m)) > STALE_TMP);
        if is_our_tmp(&e.name, version)
            && e.stat.mode & S_IFMT == S_IFREG
            && e.stat.uid == Some(uid)
            && stale
        {
            let _ = fs.remove(&format!("{dir}/{}", e.name));
        }
    }
}

/// O `install` sem I/O fixo: `make` é o `ssh` (exec), `connect` abre o SFTP
/// só se for preciso enviar.
#[allow(clippy::too_many_arguments)]
pub(super) fn install_with(
    make: &dyn Fn() -> Command,
    connect: &dyn Fn() -> Result<Box<dyn RemoteFs>, RemoteError>,
    alias: &str,
    version: &str,
    target: Target,
    local_binary: &Path,
    expected_sha: [u8; 32],
    deadline: Duration,
) -> Result<Installed, InstallError> {
    let bytes = read_verified(local_binary, &expected_sha)?;
    let expected = move |t: Target| (t == target).then_some(expected_sha);
    let locate = || locate_with(make, alias, version, &expected, deadline);

    let first = locate()?;
    let fresh = match first {
        Located::Ready { target, path } => return Ok(Installed::AlreadyReady { target, path }),
        Located::Missing { .. } => true,
        Located::Mismatch { .. } => false,
        refused => return Ok(Installed::Refused(refused)),
    };
    let rel = candidate_path(version).ok_or_else(|| LocateError::Malformed {
        detail: format!("versão {version:?} não cabe num nome de arquivo"),
    })?;
    let (home, uid) = parse_home(&run_in(
        make,
        alias,
        &sh_command(HOME_SCRIPT, "tyba-home", &[]),
        deadline,
    )?)?;
    let tyba_dir = format!("{home}/.tyba");
    let install_dir = format!("{home}/{}", super::locate::REMOTE_INSTALL_DIR);
    let final_path = format!("{home}/{rel}");

    let fs = connect()?;
    if fresh {
        ensure_dir(fs.as_ref(), &tyba_dir)?;
        ensure_dir(fs.as_ref(), &install_dir)?;
        // Confere as pastas criadas (ou que outro criou no meio) como o
        // `locate` confere qualquer elo.
        match locate()? {
            Located::Ready { target, path } => return Ok(Installed::AlreadyReady { target, path }),
            Located::Missing { .. } | Located::Mismatch { .. } => {}
            refused => return Ok(Installed::Refused(refused)),
        }
    }
    sweep_stale(fs.as_ref(), &install_dir, version, uid);
    upload(
        make,
        fs.as_ref(),
        alias,
        &install_dir,
        &final_path,
        version,
        &bytes,
        &expected_sha,
        deadline,
    )?;
    match locate()? {
        Located::Ready { target, path } => Ok(Installed::Installed { target, path }),
        other => Err(InstallError::NotReady(other)),
    }
}

/// Põe no host `alias` o `tyba-ptyd` desta versão para `target`, a partir do
/// binário do bundle `local_binary` ([`super::bundle::binary`]) com o sha256
/// compilado `expected_sha` ([`super::bundle::expected`]). Chamar só depois do consentimento do dono (decisão 2).
pub fn install(
    alias: &str,
    target: Target,
    local_binary: &Path,
    expected_sha: [u8; 32],
) -> Result<Installed, InstallError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| InstallError::Ssh(LocateError::Session(e)))?;
    install_with(
        &crate::ssh::command::std_command,
        &|| SshRemote::connect(alias).map(|r| Box::new(r) as Box<dyn RemoteFs>),
        alias,
        tyba_ptyd::VERSION,
        target,
        local_binary,
        expected_sha,
        DEADLINE,
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::files::remote::fs::{ExecOutput, RemoteDirEntry, RemoteResult, RemoteStat};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// O alvo desta máquina, que é o "host" dos testes.
    fn here() -> Target {
        let os = if cfg!(target_os = "macos") {
            "Darwin"
        } else {
            "Linux"
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" if cfg!(target_os = "macos") => "arm64",
            a => a,
        };
        Target::from_uname(os, arch).expect("máquina de teste com alvo suportado")
    }

    fn other() -> Target {
        if here() == Target::LinuxX86_64 {
            Target::LinuxAarch64
        } else {
            Target::LinuxX86_64
        }
    }

    fn sha(bytes: &[u8]) -> [u8; 32] {
        Sha256::digest(bytes).into()
    }

    pub(in crate::remote) fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Falhas que o SFTP falso injeta.
    #[derive(Default, Clone)]
    pub(in crate::remote) struct Faults {
        /// Cria o arquivo e a conexão cai no meio da escrita.
        pub(in crate::remote) write_drops: bool,
        /// Grava um byte trocado.
        pub(in crate::remote) corrupt: bool,
        /// O que o servidor responde ao `posix-rename`.
        pub(in crate::remote) posix_rename: Option<RemoteError>,
    }

    /// SFTP falso sobre o disco local: os caminhos absolutos do `$HOME` de
    /// teste são os mesmos dos dois lados. Como o real, depois de cair não
    /// faz mais nada.
    pub(in crate::remote) struct LocalFs {
        pub(in crate::remote) faults: Faults,
        pub(in crate::remote) dead: std::sync::atomic::AtomicBool,
    }

    impl LocalFs {
        fn alive(&self) -> RemoteResult<()> {
            if self.dead.load(Ordering::SeqCst) {
                return Err(RemoteError::Disconnected);
            }
            Ok(())
        }
    }

    fn io_err(e: std::io::Error) -> RemoteError {
        match e.kind() {
            std::io::ErrorKind::NotFound => RemoteError::NotFound,
            std::io::ErrorKind::PermissionDenied => RemoteError::Denied,
            _ => RemoteError::Sftp {
                code: 4,
                message: e.to_string(),
            },
        }
    }

    fn stat_of(m: &std::fs::Metadata) -> RemoteStat {
        use std::os::unix::fs::MetadataExt;
        RemoteStat {
            size: m.len(),
            mode: m.mode(),
            uid: Some(m.uid()),
            mtime: u32::try_from(m.mtime()).ok(),
        }
    }

    impl RemoteFs for LocalFs {
        fn host(&self) -> &str {
            "local"
        }
        fn realpath(&self, _: &str) -> RemoteResult<String> {
            unimplemented!()
        }
        fn readdir(&self, path: &str) -> RemoteResult<Vec<RemoteDirEntry>> {
            self.alive()?;
            std::fs::read_dir(path)
                .map_err(io_err)?
                .map(|e| {
                    let e = e.map_err(io_err)?;
                    Ok(RemoteDirEntry {
                        name: e.file_name().to_string_lossy().into_owned(),
                        stat: stat_of(&std::fs::symlink_metadata(e.path()).map_err(io_err)?),
                    })
                })
                .collect()
        }
        fn lstat(&self, path: &str) -> RemoteResult<RemoteStat> {
            self.alive()?;
            Ok(stat_of(&std::fs::symlink_metadata(path).map_err(io_err)?))
        }
        fn stat(&self, _: &str) -> RemoteResult<RemoteStat> {
            unimplemented!()
        }
        fn read_chunk(&self, _: &str, _: u64, _: usize) -> RemoteResult<Vec<u8>> {
            unimplemented!()
        }
        fn write_new(&self, path: &str, data: &[u8], mode: u32) -> RemoteResult<()> {
            use std::io::Write;
            self.alive()?;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(path)
                .map_err(io_err)?;
            if self.faults.write_drops {
                f.write_all(&data[..data.len() / 2]).unwrap();
                self.dead.store(true, Ordering::SeqCst);
                return Err(RemoteError::Disconnected);
            }
            let mut data = data.to_vec();
            if self.faults.corrupt {
                data[0] ^= 1;
            }
            f.write_all(&data).map_err(io_err)
        }
        fn posix_rename(&self, from: &str, to: &str) -> RemoteResult<()> {
            self.alive()?;
            if let Some(e) = &self.faults.posix_rename {
                return Err(e.clone());
            }
            std::fs::rename(from, to).map_err(io_err)
        }
        fn rename(&self, _: &str, _: &str) -> RemoteResult<()> {
            unimplemented!()
        }
        fn remove(&self, path: &str) -> RemoteResult<()> {
            self.alive()?;
            std::fs::remove_file(path).map_err(io_err)
        }
        fn rmdir(&self, _: &str) -> RemoteResult<()> {
            unimplemented!()
        }
        fn mkdir(&self, path: &str, mode: u32) -> RemoteResult<()> {
            use std::os::unix::fs::DirBuilderExt;
            self.alive()?;
            std::fs::DirBuilder::new()
                .mode(mode)
                .create(path)
                .map_err(io_err)
        }
        fn exec(&self, _: &[&str]) -> RemoteResult<ExecOutput> {
            unimplemented!("o exec do install vai pelo ssh, não pelo SFTP")
        }
    }

    /// `ssh` falso que roda o comando remoto com `sh` local num `$HOME` de
    /// teste e conta as idas; o SFTP falso escreve no mesmo `$HOME`.
    pub(in crate::remote) struct Host {
        pub(in crate::remote) home: tempfile::TempDir,
        _bin: tempfile::TempDir,
        pub(in crate::remote) script: PathBuf,
        local: PathBuf,
        pub(in crate::remote) connects: Arc<AtomicUsize>,
        pub(in crate::remote) faults: Faults,
    }

    const BODY: &[u8] = b"#!/bin/sh\necho tyba-ptyd de teste\n";

    impl Host {
        pub(in crate::remote) fn new() -> Self {
            Self::with_path(None)
        }

        pub(in crate::remote) fn with_path(path: Option<&str>) -> Self {
            let home = tempfile::tempdir().unwrap();
            chmod(home.path(), 0o700);
            let bin = tempfile::tempdir().unwrap();
            let script = bin.path().join("fake-ssh");
            let count = bin.path().join("count");
            let path = path.map(|p| format!("PATH='{p}' ")).unwrap_or_default();
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho x >> '{}'\nfor a; do last=$a; done\nHOME='{}' {path}exec /bin/sh -c \"$last\"\n",
                    count.display(),
                    home.path().display()
                ),
            )
            .unwrap();
            chmod(&script, 0o755);
            let local = bin.path().join("tyba-ptyd-local");
            std::fs::write(&local, BODY).unwrap();
            Self {
                home,
                _bin: bin,
                script,
                local,
                connects: Arc::new(AtomicUsize::new(0)),
                faults: Faults::default(),
            }
        }

        pub(in crate::remote) fn ssh_calls(&self) -> usize {
            std::fs::read_to_string(self._bin.path().join("count"))
                .map(|s| s.lines().count())
                .unwrap_or(0)
        }

        pub(in crate::remote) fn install_dir(&self) -> PathBuf {
            self.home.path().join(".tyba/remote-server")
        }

        fn final_path(&self) -> PathBuf {
            self.install_dir().join("tyba-ptyd-9.9.9")
        }

        fn put(&self, content: &[u8], mode: u32) {
            for d in [self.home.path().join(".tyba"), self.install_dir()] {
                std::fs::create_dir_all(&d).unwrap();
                chmod(&d, 0o700);
            }
            std::fs::write(self.final_path(), content).unwrap();
            chmod(&self.final_path(), mode);
        }

        fn run_for(&self, target: Target, want: [u8; 32]) -> Result<Installed, InstallError> {
            let script = self.script.clone();
            let connects = self.connects.clone();
            let faults = self.faults.clone();
            install_with(
                &move || Command::new(&script),
                &move || {
                    connects.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(LocalFs {
                        faults: faults.clone(),
                        dead: Default::default(),
                    }) as Box<dyn RemoteFs>)
                },
                "host-de-teste",
                "9.9.9",
                target,
                &self.local,
                want,
                Duration::from_secs(10),
            )
        }

        fn run(&self) -> Result<Installed, InstallError> {
            self.run_for(here(), sha(BODY))
        }

        /// Nada além do binário final (sem temporário largado).
        fn leftovers(&self) -> Vec<String> {
            match std::fs::read_dir(self.install_dir()) {
                Ok(rd) => rd
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n != "tyba-ptyd-9.9.9")
                    .collect(),
                Err(_) => Vec::new(),
            }
        }
    }

    pub(in crate::remote) fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn instala_do_zero_e_termina_ready() {
        let host = Host::new();
        let got = host.run().unwrap();
        assert_eq!(
            got,
            Installed::Installed {
                target: here(),
                path: ".tyba/remote-server/tyba-ptyd-9.9.9".into()
            }
        );
        assert_eq!(std::fs::read(host.final_path()).unwrap(), BODY);
        assert_eq!(mode(&host.final_path()), BINARY_MODE);
        assert_eq!(mode(&host.install_dir()), 0o700);
        assert_eq!(mode(&host.home.path().join(".tyba")), 0o700);
        assert!(host.leftovers().is_empty(), "{:?}", host.leftovers());
        // Rodar de novo não toca em nada.
        let calls = host.connects.load(Ordering::SeqCst);
        assert!(matches!(
            host.run().unwrap(),
            Installed::AlreadyReady { .. }
        ));
        assert_eq!(host.connects.load(Ordering::SeqCst), calls);
    }

    #[test]
    fn mismatch_e_substituido() {
        let host = Host::new();
        host.put(b"binario de outro", 0o755);
        assert!(matches!(host.run().unwrap(), Installed::Installed { .. }));
        assert_eq!(std::fs::read(host.final_path()).unwrap(), BODY);
        assert!(host.leftovers().is_empty());
        // Hash certo sem execução para o dono também é Mismatch.
        chmod(&host.final_path(), 0o600);
        assert!(matches!(host.run().unwrap(), Installed::Installed { .. }));
        assert_eq!(mode(&host.final_path()), BINARY_MODE);
    }

    #[test]
    fn ready_nao_abre_sftp() {
        let host = Host::new();
        host.put(BODY, 0o755);
        assert!(matches!(
            host.run().unwrap(),
            Installed::AlreadyReady { .. }
        ));
        assert_eq!(host.connects.load(Ordering::SeqCst), 0);
        assert_eq!(host.ssh_calls(), 1, "só o locate");
    }

    #[test]
    fn hash_local_errado_recusa_antes_de_qualquer_ssh() {
        let host = Host::new();
        let got = host.run_for(here(), sha(b"outra coisa"));
        assert!(matches!(got, Err(InstallError::LocalMismatch)), "{got:?}");
        assert_eq!(host.ssh_calls(), 0);
        assert_eq!(host.connects.load(Ordering::SeqCst), 0);
        assert!(!host.home.path().join(".tyba").exists());
    }

    #[test]
    fn unsafe_para_sem_tocar() {
        let host = Host::new();
        host.put(b"binario de outro", 0o755);
        chmod(&host.install_dir(), 0o777);
        let got = host.run().unwrap();
        assert!(
            matches!(&got, Installed::Refused(Located::Unsafe { .. })),
            "{got:?}"
        );
        assert_eq!(host.connects.load(Ordering::SeqCst), 0);
        assert_eq!(
            std::fs::read(host.final_path()).unwrap(),
            b"binario de outro"
        );
        chmod(&host.install_dir(), 0o700);
    }

    #[test]
    fn alvo_diferente_e_unsupported() {
        let host = Host::new();
        let got = host.run_for(other(), sha(BODY)).unwrap();
        assert!(
            matches!(got, Installed::Refused(Located::Unsupported { .. })),
            "{got:?}"
        );
        assert_eq!(host.connects.load(Ordering::SeqCst), 0);
        assert!(!host.home.path().join(".tyba").exists());
    }

    /// PATH do "host" sem `sha256sum`/`shasum`.
    fn no_hash_path() -> tempfile::TempDir {
        let bin = tempfile::tempdir().unwrap();
        for tool in ["uname", "id", "stat", "mv"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
        }
        std::os::unix::fs::symlink("/bin/sh", bin.path().join("sh")).unwrap();
        bin
    }

    #[test]
    fn sem_ferramenta_de_hash() {
        let bin = no_hash_path();
        let host = Host::with_path(Some(&bin.path().display().to_string()));
        // Binário presente e executável: o locate já diz NoHashTool e para.
        host.put(b"binario de outro", 0o755);
        let got = host.run().unwrap();
        assert!(
            matches!(got, Installed::Refused(Located::NoHashTool { .. })),
            "{got:?}"
        );
        assert_eq!(host.connects.load(Ordering::SeqCst), 0);

        // Ausente: o locate não chega ao hash; o envio para no hash do
        // temporário e o apaga.
        std::fs::remove_file(host.final_path()).unwrap();
        let got = host.run();
        assert!(matches!(got, Err(InstallError::NoHashTool)), "{got:?}");
        assert!(!host.final_path().exists());
        assert!(host.leftovers().is_empty(), "{:?}", host.leftovers());
    }

    fn age(path: &Path, secs: u64) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn conexao_caida_larga_o_temporario_e_a_varredura_leva() {
        let mut host = Host::new();
        host.faults.write_drops = true;
        let got = host.run();
        assert!(
            matches!(got, Err(InstallError::Sftp(RemoteError::Disconnected))),
            "{got:?}"
        );
        assert!(!host.final_path().exists());
        // Sem conexão o `remove` não roda: o temporário fica.
        let left = host.leftovers();
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(is_our_tmp(&left[0], "9.9.9"), "{left:?}");
        let stale = host.install_dir().join(&left[0]);

        // Vizinhos que a varredura não toca: temporário novo (install em
        // curso), de outra versão, nome parecido e pasta com o nome certo.
        let id = "0123456789abcdef0123456789abcdef";
        let keep = [
            format!(".tyba-ptyd-9.9.9.{}.tmp", "f".repeat(32)),
            format!(".tyba-ptyd-1.0.0.{id}.tmp"),
            format!(".tyba-ptyd-9.9.9.{id}.tmp.bak"),
            format!(".tyba-ptyd-9.9.9.{}.tmp", "A".repeat(32)),
            "notas.txt".to_string(),
        ];
        for (i, name) in keep.iter().enumerate() {
            let p = host.install_dir().join(name);
            std::fs::write(&p, b"x").unwrap();
            if i > 0 {
                age(&p, 2 * STALE_TMP);
            }
        }
        let old_dir = host
            .install_dir()
            .join(format!(".tyba-ptyd-9.9.9.{id}.tmp"));
        std::fs::create_dir(&old_dir).unwrap();
        age(&stale, 2 * STALE_TMP);

        host.faults.write_drops = false;
        assert!(matches!(host.run().unwrap(), Installed::Installed { .. }));
        assert!(!stale.exists(), "temporário velho desta versão é varrido");
        for name in &keep {
            assert!(host.install_dir().join(name).exists(), "{name}");
        }
        assert!(old_dir.is_dir());
    }

    #[test]
    fn hash_remoto_diferente_aborta_e_limpa() {
        let mut host = Host::new();
        host.put(b"binario de outro", 0o755);
        host.faults.corrupt = true;
        let got = host.run();
        assert!(matches!(got, Err(InstallError::RemoteMismatch)), "{got:?}");
        assert!(host.leftovers().is_empty(), "{:?}", host.leftovers());
        assert_eq!(
            std::fs::read(host.final_path()).unwrap(),
            b"binario de outro",
            "o antigo fica até um envio conferido"
        );
    }

    #[test]
    fn sem_posix_rename_usa_mv() {
        let mut host = Host::new();
        host.put(b"binario de outro", 0o755);
        for err in [
            RemoteError::Sftp {
                code: 8,
                message: "unsupported".into(),
            },
            RemoteError::Denied,
            RemoteError::Sftp {
                code: 4,
                message: "failure".into(),
            },
        ] {
            std::fs::write(host.final_path(), b"binario de outro").unwrap();
            host.faults.posix_rename = Some(err.clone());
            assert!(
                matches!(host.run().unwrap(), Installed::Installed { .. }),
                "{err:?}"
            );
            assert_eq!(std::fs::read(host.final_path()).unwrap(), BODY);
            assert!(host.leftovers().is_empty());
        }
    }

    #[test]
    fn mv_recusa_pasta_no_destino() {
        let host = Host::new();
        let dir = host.home.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let tmp = host.home.path().join("t");
        std::fs::write(&tmp, b"x").unwrap();
        let script = host.script.clone();
        let got = run_in(
            &move || Command::new(&script),
            "h",
            &sh_command(
                MV_SCRIPT,
                "tyba-mv",
                &[tmp.to_str().unwrap(), dir.to_str().unwrap()],
            ),
            Duration::from_secs(10),
        );
        assert!(matches!(got, Err(LocateError::Failed { .. })), "{got:?}");
        assert!(tmp.exists() && !dir.join("t").exists());
    }

    #[test]
    fn home_estrito() {
        let ok = |raw: &[u8]| parse_home(raw).unwrap();
        assert_eq!(ok(b"home /home/u\nuid 1000\n"), ("/home/u".into(), 1000));
        assert_eq!(ok(b"home /home/u/\nuid 0\n"), ("/home/u".into(), 0));
        assert_eq!(ok(b"home /\nuid 501\n"), (String::new(), 501));
        for bad in [
            &b"home \nuid 1\n"[..],
            b"home rel\nuid 1\n",
            b"home /a\n",
            b"home /a\nuid 1",
            b"home /a\nuid \n",
            b"home /a\nuid -1\n",
            b"home /a\nuid 1 \n",
            b"home /a\n\nuid 1\n",
            b"home /a\nb\nuid 1\n",
            b"/a\nuid 1\n",
            b"home /a'b\nuid 1\n",
            b"home /a\\b\nuid 1\n",
            b"home /a!b\nuid 1\n",
            b"home /a\tb\nuid 1\n",
            b"home /a\rb\nuid 1\n",
            b"home /\xff\nuid 1\n",
        ] {
            assert!(
                matches!(parse_home(bad), Err(InstallError::Home(_))),
                "{bad:?}"
            );
        }
    }

    /// `echo` do dash e do `sh` do macOS trocaria `\0102` por `B`, e o `$HOME`
    /// com barra invertida passaria pelo filtro.
    #[test]
    fn home_com_barra_invertida_chega_literal_e_e_recusado() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("a\\0102c");
        std::fs::create_dir(&home).unwrap();
        let script = root.path().join("fake-ssh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor a; do last=$a; done\nHOME='{}' exec /bin/sh -c \"$last\"\n",
                home.display()
            ),
        )
        .unwrap();
        chmod(&script, 0o755);
        let raw = run_in(
            &move || Command::new(&script),
            "h",
            &sh_command(HOME_SCRIPT, "tyba-home", &[]),
            Duration::from_secs(10),
        )
        .unwrap();
        let text = String::from_utf8(raw.clone()).unwrap();
        assert!(text.contains("a\\0102c"), "{text:?}");
        assert!(matches!(parse_home(&raw), Err(InstallError::Home(_))));
    }

    #[test]
    fn scripts_atravessam_qualquer_shell_de_login() {
        for s in [HOME_SCRIPT, HASH_SCRIPT, MV_SCRIPT] {
            assert!(!s.contains(['\'', '\\', '\n']), "{s}");
        }
    }
}
