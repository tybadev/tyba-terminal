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
//! temporário o apaga.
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
const DIR_MODE: u32 = 0o700;
/// SSH_FX_OP_UNSUPPORTED: servidor sem `posix-rename@openssh.com`.
const FX_OP_UNSUPPORTED: u32 = 8;

/// Só imprime o `$HOME` do shell de login. Mesmas regras do script do
/// `locate`: sem aspas simples nem barra invertida.
const HOME_SCRIPT: &str = "echo \"home $HOME\"";
/// sha256 do arquivo `$1` pelo stdin, como o `locate`.
const HASH_SCRIPT: &str =
    "if command -v sha256sum >/dev/null 2>&1; then h=$(sha256sum < \"$1\") || exit 3; \
elif command -v shasum >/dev/null 2>&1; then h=$(shasum -a 256 < \"$1\") || exit 3; \
else echo nohash; exit 0; fi; \
echo \"hash $h\"";
/// `mv` para servidor sem `posix-rename`; destino pasta ou symlink recusado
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
fn read_verified(local: &Path, expected: &[u8; 32]) -> Result<Vec<u8>, InstallError> {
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
fn sh_command(script: &str, arg0: &str, args: &[&str]) -> String {
    let mut cmd = format!("sh -c {} {arg0}", sh_quote(script));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&sh_quote(a));
    }
    cmd
}

/// `$HOME` absoluto, sem barra final, e que passa entre aspas simples por
/// sh, bash, zsh, fish e csh (sem `'`, `\`, `!` nem controle).
fn parse_home(raw: &[u8]) -> Result<String, InstallError> {
    let bad = |d: &str| InstallError::Home(d.to_string());
    let text = std::str::from_utf8(raw).map_err(|_| bad("não é UTF-8"))?;
    let home = text
        .strip_prefix("home ")
        .and_then(|t| t.strip_suffix('\n'))
        .ok_or_else(|| bad("resposta fora do formato"))?;
    if !home.starts_with('/') {
        return Err(bad("não é absoluto"));
    }
    if home
        .chars()
        .any(|c| c.is_control() || matches!(c, '\'' | '\\' | '!'))
    {
        return Err(bad("caractere que não passa pelo shell"));
    }
    Ok(home.trim_end_matches('/').to_string())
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
fn ensure_dir(fs: &dyn RemoteFs, path: &str) -> Result<(), InstallError> {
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
        match fs.posix_rename(&tmp, final_path) {
            Ok(()) => Ok(()),
            Err(RemoteError::Sftp {
                code: FX_OP_UNSUPPORTED,
                ..
            }) => {
                run_in(
                    make,
                    alias,
                    &sh_command(MV_SCRIPT, "tyba-mv", &[&tmp, final_path]),
                    deadline,
                )?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    })();
    if result.is_err() {
        // Já renomeado não existe mais; ausente é o esperado.
        let _ = fs.remove(&tmp);
    }
    result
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
    let home = parse_home(&run_in(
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
/// binário do bundle `local_binary` com sha256 `expected_sha` (do
/// [`super::manifest`]). Chamar só depois do consentimento do dono (decisão 2).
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
mod tests {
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

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Falhas que o SFTP falso injeta.
    #[derive(Default, Clone, Copy)]
    struct Faults {
        /// Cria o arquivo e falha no meio da escrita.
        write_fails: bool,
        /// Grava um byte trocado.
        corrupt: bool,
        /// Servidor sem `posix-rename`.
        no_posix_rename: bool,
    }

    /// SFTP falso sobre o disco local: os caminhos absolutos do `$HOME` de
    /// teste são os mesmos dos dois lados.
    struct LocalFs {
        faults: Faults,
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

    impl RemoteFs for LocalFs {
        fn host(&self) -> &str {
            "local"
        }
        fn realpath(&self, _: &str) -> RemoteResult<String> {
            unimplemented!()
        }
        fn readdir(&self, _: &str) -> RemoteResult<Vec<RemoteDirEntry>> {
            unimplemented!()
        }
        fn lstat(&self, path: &str) -> RemoteResult<RemoteStat> {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::symlink_metadata(path).map_err(io_err)?;
            Ok(RemoteStat {
                size: m.len(),
                mode: m.mode(),
            })
        }
        fn stat(&self, _: &str) -> RemoteResult<RemoteStat> {
            unimplemented!()
        }
        fn read_chunk(&self, _: &str, _: u64, _: usize) -> RemoteResult<Vec<u8>> {
            unimplemented!()
        }
        fn write_new(&self, path: &str, data: &[u8], mode: u32) -> RemoteResult<()> {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(path)
                .map_err(io_err)?;
            if self.faults.write_fails {
                f.write_all(&data[..data.len() / 2]).unwrap();
                return Err(RemoteError::Disconnected);
            }
            let mut data = data.to_vec();
            if self.faults.corrupt {
                data[0] ^= 1;
            }
            f.write_all(&data).map_err(io_err)
        }
        fn posix_rename(&self, from: &str, to: &str) -> RemoteResult<()> {
            if self.faults.no_posix_rename {
                return Err(RemoteError::Sftp {
                    code: FX_OP_UNSUPPORTED,
                    message: "unsupported".into(),
                });
            }
            std::fs::rename(from, to).map_err(io_err)
        }
        fn rename(&self, _: &str, _: &str) -> RemoteResult<()> {
            unimplemented!()
        }
        fn remove(&self, path: &str) -> RemoteResult<()> {
            std::fs::remove_file(path).map_err(io_err)
        }
        fn rmdir(&self, _: &str) -> RemoteResult<()> {
            unimplemented!()
        }
        fn mkdir(&self, path: &str, mode: u32) -> RemoteResult<()> {
            use std::os::unix::fs::DirBuilderExt;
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
    struct Host {
        home: tempfile::TempDir,
        _bin: tempfile::TempDir,
        script: PathBuf,
        local: PathBuf,
        connects: Arc<AtomicUsize>,
        faults: Faults,
    }

    const BODY: &[u8] = b"#!/bin/sh\necho tyba-ptyd de teste\n";

    impl Host {
        fn new() -> Self {
            Self::with_path(None)
        }

        fn with_path(path: Option<&str>) -> Self {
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

        fn ssh_calls(&self) -> usize {
            std::fs::read_to_string(self._bin.path().join("count"))
                .map(|s| s.lines().count())
                .unwrap_or(0)
        }

        fn install_dir(&self) -> PathBuf {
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
            let faults = self.faults;
            install_with(
                &move || Command::new(&script),
                &move || {
                    connects.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(LocalFs { faults }) as Box<dyn RemoteFs>)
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

    fn mode(path: &Path) -> u32 {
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

    #[test]
    fn falha_no_envio_apaga_o_temporario() {
        let mut host = Host::new();
        host.faults.write_fails = true;
        let got = host.run();
        assert!(
            matches!(got, Err(InstallError::Sftp(RemoteError::Disconnected))),
            "{got:?}"
        );
        assert!(host.install_dir().is_dir());
        assert!(host.leftovers().is_empty(), "{:?}", host.leftovers());
        assert!(!host.final_path().exists());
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
        host.faults.no_posix_rename = true;
        assert!(matches!(host.run().unwrap(), Installed::Installed { .. }));
        assert_eq!(std::fs::read(host.final_path()).unwrap(), BODY);
        assert!(host.leftovers().is_empty());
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
        assert_eq!(parse_home(b"home /home/u\n").unwrap(), "/home/u");
        assert_eq!(parse_home(b"home /home/u/\n").unwrap(), "/home/u");
        assert_eq!(parse_home(b"home /\n").unwrap(), "");
        for bad in [
            &b"home \n"[..],
            b"home rel\n",
            b"home /a\n\n",
            b"home /a",
            b"/a\n",
            b"home /a'b\n",
            b"home /a\\b\n",
            b"home /a!b\n",
            b"home /a\tb\n",
            b"home /a\rb\n",
            b"home /\xff\n",
        ] {
            assert!(
                matches!(parse_home(bad), Err(InstallError::Home(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn scripts_atravessam_qualquer_shell_de_login() {
        for s in [HOME_SCRIPT, HASH_SCRIPT, MV_SCRIPT] {
            assert!(!s.contains(['\'', '\\', '\n']), "{s}");
        }
    }
}
