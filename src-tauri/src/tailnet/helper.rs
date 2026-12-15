//! O processo `tyba-tailnet`: onde fica, conferência do sha256 e spawn.
//!
//! - **Integridade:** o sha256 vem compilado no app (`TYBA_TAILNET_SHA256`,
//!   posto pelo build do release, T8, como o `tyba-ptyd` do R1). O arquivo
//!   ao lado do executável é só a fonte dos bytes. [`verify`] confere, nesta
//!   ordem: arquivo comum (sem seguir symlink); arquivo e pasta **pai** do
//!   usuário (ou root) e sem escrita de grupo/outros; cada **ancestral** acima
//!   do pai ([`check_ancestors`]); e o sha256 dos bytes lidos de um fd aberto
//!   com `O_NOFOLLOW`. Divergiu → não executa (falha fechado; build sem o
//!   hash é `no_hash`).
//! - **Executar o que se conferiu:** no Linux o `exec` é pelo fd conferido
//!   (`/proc/self/fd/<n>`, o `fexecve` da libc): trocar o arquivo ou um
//!   ancestral depois da conferência não muda o que roda. O macOS não tem
//!   `fexecve`; lá o `exec` é pelo caminho, e o que fecha a janela entre a
//!   conferência e o `exec` é a regra dos ancestrais (só eu ou root mexem no
//!   caminho). Limite registrado: pasta de root com escrita de grupo é aceita
//!   (`/Applications` é `root:admin 0775`); quem é do grupo `admin` já vira
//!   root com `sudo`, então não há fronteira a proteger ali.
//! - **Spawn** pela trait `Sandbox` (princípio 2; passthrough), com o
//!   socketpair de controle no stdin, **env vazio** e grupo de processo próprio
//!   (`killpg` ao parar, princípio 9).
//!
//! Env vazio, sem exceção: o auxiliar não lê nada do env (a pasta vem por
//! `-state`, os logs saem por tag, não há `HOME`/`PATH` a resolver) e recusa
//! subir com qualquer `TS_*`/`TSNET_*`. Consequência registrada: proxy HTTP por
//! env (`HTTPS_PROXY`) não chega ao coordenador.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use sha2::{Digest, Sha256};

use crate::sandbox::Sandbox;

/// Nome do binário ao lado do executável do app (o bundle do release põe ali,
/// sem o triplo: `externalBin` no Linux, `macOS.files` no macOS — ver
/// `scripts/sidecars.sh`).
pub const BINARY: &str = "tyba-tailnet";

/// Teto do arquivo lido para o hash (o binário tem ~20 MB).
const MAX_BINARY: u64 = 128 << 20;

/// O hash compilado; `None` em dev (sem a variável) ou fora do formato.
pub fn expected() -> Option<[u8; 32]> {
    parse_hex(option_env!("TYBA_TAILNET_SHA256")?)
}

/// O hash compilado do `tyba-ptyd` local (o `TYBA_BIN` das sessões que o
/// portão abre), posto pelo mesmo build; `None` em dev.
pub fn expected_local_ptyd() -> Option<[u8; 32]> {
    parse_hex(option_env!("TYBA_LOCAL_PTYD_SHA256")?)
}

/// 64 hex minúsculo, nada mais.
fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Onde o binário do bundle fica: ao lado do executável do app.
pub fn bundled_path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(BINARY))
}

/// O binário conferido: o caminho e o fd de onde saíram os bytes do hash.
/// O [`spawn`] executa pelo fd no Linux.
pub struct Verified {
    path: PathBuf,
    // Fora do Linux não há `fexecve`: o fd não é lido, o `exec` vai pelo
    // caminho (ver o topo do módulo).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    file: Option<std::fs::File>,
}

impl Verified {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Um binário qualquer, sem conferência (só testes: scripts de shell no
    /// papel do auxiliar, que não rodam pelo fd).
    #[cfg(test)]
    pub(super) fn unchecked(path: &Path) -> Verified {
        Verified {
            path: path.to_path_buf(),
            file: None,
        }
    }

    /// O programa do `exec`: o fd conferido no Linux, o caminho no resto.
    fn program(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(f) = &self.file {
            use std::os::fd::AsRawFd;
            return PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
        }
        self.path.clone()
    }
}

/// Confere o binário antes de executar. Os motivos são os do `Failed`.
pub fn verify(path: &Path, expected: Option<[u8; 32]>) -> Result<Verified, &'static str> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    if std::fs::symlink_metadata(path).is_err() {
        return Err("missing");
    }
    let expected = expected.ok_or("no_hash")?;
    check_owner(path)?;
    check_ancestors(path.parent().ok_or("binary_perms")?)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "missing")?;
    // O fd aberto tem de ser o arquivo conferido acima (nada trocou no meio).
    check_open(&file, path)?;
    let mut hasher = Sha256::new();
    let mut reader = (&file).take(MAX_BINARY + 1);
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|_| "missing")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    if total > MAX_BINARY {
        return Err("integrity");
    }
    let got: [u8; 32] = hasher.finalize().into();
    if got != expected {
        return Err("integrity");
    }
    Ok(Verified {
        path: path.to_path_buf(),
        file: Some(file),
    })
}

/// Dono eu ou root e sem escrita de grupo/outros.
fn owner_ok(uid: u32, mode: u32) -> bool {
    // SAFETY: geteuid não tem pré-condição nem falha.
    let me = unsafe { libc::geteuid() };
    (uid == me || uid == 0) && mode & 0o022 == 0
}

/// O fd aberto é o mesmo arquivo do caminho conferido, comum e com dono e
/// modo certos.
fn check_open(file: &std::fs::File, path: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;

    let open = file.metadata().map_err(|_| "binary_perms")?;
    let named = std::fs::symlink_metadata(path).map_err(|_| "binary_perms")?;
    if !open.file_type().is_file()
        || !owner_ok(open.uid(), open.mode())
        || (open.dev(), open.ino()) != (named.dev(), named.ino())
    {
        return Err("binary_perms");
    }
    Ok(())
}

/// As conferências do binário sem o hash: arquivo comum (sem seguir
/// symlink), dono eu ou root e sem escrita de grupo/outros, no arquivo e na
/// pasta.
pub fn check_owner(path: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;

    let meta = std::fs::symlink_metadata(path).map_err(|_| "missing")?;
    if !meta.file_type().is_file() || !owner_ok(meta.uid(), meta.mode()) {
        return Err("binary_perms");
    }
    let parent = path.parent().ok_or("binary_perms")?;
    let pmeta = std::fs::symlink_metadata(parent).map_err(|_| "binary_perms")?;
    if !pmeta.is_dir() || !owner_ok(pmeta.uid(), pmeta.mode()) {
        return Err("binary_perms");
    }
    Ok(())
}

/// Os ancestrais de `dir` (a pasta do binário), do caminho canônico até `/`:
/// cada um é pasta, do usuário ou de root, e ninguém de fora troca o que tem
/// dentro. Escrita de outros só com o sticky bit (`/tmp`: ninguém renomeia o
/// que não é dele, e o próximo componente já é meu ou de root). Escrita de
/// grupo só em pasta de root (`/Applications`, `root:admin 0775`: o grupo
/// `admin` já é root por `sudo`).
pub fn check_ancestors(dir: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: geteuid não tem pré-condição nem falha.
    let me = unsafe { libc::geteuid() };
    // O kernel segue os links do caminho (`/var` → `/private/var` no macOS):
    // confere o que ele de fato atravessa.
    let canonical = std::fs::canonicalize(dir).map_err(|_| "binary_perms")?;
    for a in canonical.ancestors() {
        let m = std::fs::symlink_metadata(a).map_err(|_| "binary_perms")?;
        if !m.is_dir() || !ancestor_ok(me, m.uid(), m.mode()) {
            return Err("binary_perms");
        }
    }
    Ok(())
}

fn ancestor_ok(me: u32, uid: u32, mode: u32) -> bool {
    let root = uid == 0;
    let world_ok = mode & 0o002 == 0 || mode & 0o1000 != 0;
    let group_ok = mode & 0o020 == 0 || root;
    (root || uid == me) && world_ok && group_ok
}

/// Recusa nome de env que o auxiliar recusaria (e que nunca deve sair daqui).
fn ts_env(key: &str) -> bool {
    key.starts_with("TS_") || key.starts_with("TSNET_")
}

/// O processo vivo. Reaper e `killpg` passam pelo mesmo lock: o pid nunca é
/// sinalizado depois de colhido (não acerta um processo que reusou o pid).
pub struct Helper {
    child: Arc<Mutex<Option<Child>>>,
}

/// Dá para matar de outra thread (o leitor, num fatal) sem colher.
#[derive(Clone)]
pub struct Killer(Arc<Mutex<Option<Child>>>);

impl Killer {
    pub fn kill(&self) {
        if let Some(child) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            // O filho ainda não foi colhido (está no Option): pid e grupo são dele.
            kill_group(child.id() as libc::pid_t);
        }
    }
}

impl Helper {
    /// O pid (= o grupo), enquanto não colhido.
    pub fn pid(&self) -> Option<i32> {
        let slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|c| c.id() as i32)
    }

    pub fn killer(&self) -> Killer {
        Killer(self.child.clone())
    }

    /// Um filho qualquer no papel do auxiliar (testes do ciclo do nó).
    #[cfg(test)]
    pub(super) fn from_child(child: Child) -> Helper {
        Helper {
            child: Arc::new(Mutex::new(Some(child))),
        }
    }

    /// Espera o processo sair por até `grace` (sem colher), depois `SIGKILL`
    /// no grupo inteiro e colhe com prazo. Devolve o código de saída (`None` =
    /// sinal, ou já parado). Idempotente.
    pub fn stop(&self, grace: Duration) -> Option<i32> {
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = slot.take()?;
        let pid = child.id() as libc::pid_t;
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && !exited(pid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        kill_group(pid);
        reap(&mut child, REAP_TIMEOUT)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.stop(Duration::ZERO);
    }
}

/// Prazo para colher depois do `SIGKILL` antes de insistir pelo pid.
const REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// `SIGKILL` no grupo do filho ainda não colhido. ESRCH = o filho trocou de
/// grupo (e o grupo dele ficou vazio): sinal direto no pid, que segue nosso
/// enquanto não colhido.
fn kill_group(pid: libc::pid_t) {
    // SAFETY: ainda não colhido: o pid (e o grupo, se existir) é do filho.
    unsafe {
        if libc::killpg(pid, libc::SIGKILL) != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

/// Colhe com prazo; estourando, `SIGKILL` pelo pid e colhe (bloqueia, mas
/// depois do `SIGKILL` o kernel termina o processo).
fn reap(child: &mut Child, timeout: Duration) -> Option<i32> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.code(),
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            // SAFETY: ainda não colhido.
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) };
            return child.wait().ok()?.code();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Saiu, sem colher (`WNOWAIT`): o pid continua reservado para o `killpg`.
fn exited(pid: libc::pid_t) -> bool {
    // SAFETY: siginfo zerado é válido; waitid só escreve nele.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let r = libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        r == 0 && info.si_pid() != 0
    }
}

/// O par de controle: a ponta do core (CLOEXEC) e a do filho.
fn control_pair() -> std::io::Result<(UnixStream, OwnedFd)> {
    // `UnixStream::pair` já cria as duas pontas CLOEXEC (SOCK_CLOEXEC no
    // Linux; `fcntl` logo depois no macOS). A do filho vira o stdin dele no
    // `dup2`, que limpa o CLOEXEC só na cópia.
    let (core, child) = UnixStream::pair()?;
    Ok((core, child.into()))
}

/// Sobe o auxiliar conferido com `-state <pasta>` e env vazio; devolve o
/// processo e a ponta do core do canal.
pub fn spawn(binary: &Verified, state: &Path) -> Result<(Helper, UnixStream), &'static str> {
    spawn_with(binary, state, &[], false)
}

/// `env`/`allow_ts` só nos testes: provam que o próprio auxiliar recusa `TS_*`.
pub(super) fn spawn_with(
    verified: &Verified,
    state: &Path,
    env: &[(&str, &str)],
    allow_ts: bool,
) -> Result<(Helper, UnixStream), &'static str> {
    let binary = verified.path();
    // No Linux, o fd conferido (`/proc/self/fd/<n>`): o `exec` abre o mesmo
    // inode cujo hash bateu. O fd é CLOEXEC: o filho não fica com ele.
    let mut cmd = CommandBuilder::new(verified.program());
    cmd.env_clear();
    cmd.arg("-state");
    cmd.arg(state);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let cmd = crate::sandbox::passthrough::PassthroughSandbox
        .wrap(cmd, &spec(binary, state))
        .map_err(|_| "spawn")?;
    let argv = cmd.get_argv();
    let program = argv.first().ok_or("spawn")?;
    let (core, child_end) = control_pair().map_err(|_| "spawn")?;
    let mut std_cmd = Command::new(program);
    std_cmd.args(&argv[1..]);
    std_cmd.env_clear();
    for (k, v) in cmd.iter_full_env_as_str() {
        if !allow_ts && ts_env(k) {
            return Err("ts_env");
        }
        std_cmd.env(k, v);
    }
    std_cmd.current_dir("/");
    std_cmd.stdin(Stdio::from(child_end));
    std_cmd.stdout(Stdio::null());
    std_cmd.stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut std_cmd, 0);
    let child = std_cmd.spawn().map_err(|_| "spawn")?;
    // A ponta do filho mora no `Command` (o `Stdio`): sem soltar aqui, o
    // auxiliar nunca veria EOF quando o core morre.
    drop(std_cmd);
    Ok((
        Helper {
            child: Arc::new(Mutex::new(Some(child))),
        },
        core,
    ))
}

/// O `SandboxSpec` do passthrough: nada nele é usado (o comando sai como
/// entrou), mas o spawn passa pelo mesmo ponto único dos agentes.
fn spec(binary: &Path, state: &Path) -> crate::sandbox::SandboxSpec {
    crate::sandbox::SandboxSpec {
        writable_root: state.to_path_buf(),
        readable_root: state.to_path_buf(),
        allow_network: true,
        repo_git_dir: PathBuf::new(),
        worktree_git_dir: PathBuf::new(),
        runtime_dir: state.to_path_buf(),
        hook_socket: PathBuf::new(),
        tyba_exe: binary.to_path_buf(),
        tyba_data_dir: PathBuf::new(),
        home: PathBuf::new(),
        tmpdir: None,
        exec_path_dirs: Vec::new(),
        agent: Default::default(),
        read_allow_extra: Vec::new(),
        data_dir_reads: Vec::new(),
    }
}

/// O motivo do `Failed` pelo código de saída do auxiliar (README). Os códigos
/// 2–6 são de antes do `hello` (argumentos, pasta, canal, build, env); depois
/// dele o auxiliar só sai com 0 ou 1, e outro código é queda (o runtime do Go
/// sai com 2 num panic): vira `exited:<código>`.
pub fn exit_reason(code: Option<i32>, after_hello: bool) -> String {
    let word = match (code, after_hello) {
        (None, _) => "killed",
        (Some(0), _) => "exited",
        (Some(1), _) => "protocol",
        (Some(c), true) => return format!("exited:{c}"),
        (Some(2), false) => "usage",
        (Some(3), false) => "state_dir",
        (Some(4), false) => "control_channel",
        (Some(5), false) => "build",
        (Some(6), false) => "ts_env",
        (Some(c), false) => return format!("exited:{c}"),
    };
    word.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    #[test]
    fn compiled_hash_format_is_strict() {
        assert!(parse_hex(&"0a".repeat(32)).is_some());
        for bad in [
            "",
            &"A".repeat(64),
            &"a".repeat(63),
            &format!("{}\n", "a".repeat(64)),
        ] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    fn private_dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[test]
    fn verify_reasons() {
        let d = private_dir();
        let bin = d.path().join(BINARY);
        let good: [u8; 32] = Sha256::digest(b"binary").into();
        let v = |p: &Path, h| verify(p, h).map(|_| ());
        assert_eq!(v(&bin, Some(good)), Err("missing"));
        std::fs::write(&bin, b"binary").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(v(&bin, None), Err("no_hash"));
        assert_eq!(v(&bin, Some(good)), Ok(()));
        assert_eq!(v(&bin, Some([0; 32])), Err("integrity"));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(v(&bin, Some(good)), Err("binary_perms"));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(v(&bin, Some(good)), Err("binary_perms"));
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&bin, &link).unwrap();
        assert_eq!(v(&link, Some(good)), Err("binary_perms"));
    }

    /// Um ancestral acima da pasta do binário que outro usuário poderia
    /// trocar (escrita de grupo/outros sem sticky) recusa, mesmo com o pai e
    /// o arquivo certos e o hash batendo.
    #[test]
    fn verify_refuses_a_writable_ancestor() {
        let d = private_dir();
        let mid = d.path().join("mid");
        let dir = mid.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = dir.join(BINARY);
        std::fs::write(&bin, b"binary").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let good: [u8; 32] = Sha256::digest(b"binary").into();
        let v = |h| verify(&bin, h).map(|_| ());
        for (mode, want) in [
            (0o755, Ok(())),
            (0o775, Err("binary_perms")),
            (0o777, Err("binary_perms")),
            // Sticky com escrita de outros só vale em pasta de root (`/tmp`,
            // em `ancestor_rule`); numa minha, a escrita de grupo recusa.
            (0o1777, Err("binary_perms")),
            (0o1757, Ok(())),
        ] {
            std::fs::set_permissions(&mid, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(v(Some(good)), want, "{mode:o}");
        }
        std::fs::set_permissions(&mid, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn ancestor_rule() {
        let me = 501;
        assert!(ancestor_ok(me, me, 0o755));
        assert!(ancestor_ok(me, 0, 0o755));
        // `/Applications`: root:admin 0775.
        assert!(ancestor_ok(me, 0, 0o775));
        assert!(ancestor_ok(me, 0, 0o1777));
        assert!(!ancestor_ok(me, me, 0o775));
        assert!(!ancestor_ok(me, 0, 0o777));
        assert!(!ancestor_ok(me, 502, 0o755));
    }

    /// No Linux o `exec` é pelo fd conferido: trocar o arquivo depois do
    /// `verify` não muda o que roda.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_execs_the_verified_fd() {
        let d = private_dir();
        let bin = d.path().join(BINARY);
        std::fs::copy("/bin/true", &bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sha: [u8; 32] = Sha256::digest(std::fs::read(&bin).unwrap()).into();
        let verified = verify(&bin, Some(sha)).unwrap();
        assert!(verified.program().starts_with("/proc/self/fd/"));
        // Troca o caminho por um script que deixaria rastro.
        let marker = d.path().join("ran");
        std::fs::remove_file(&bin).unwrap();
        std::fs::write(&bin, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (h, _core) = spawn(&verified, d.path()).unwrap();
        assert_eq!(h.stop(Duration::from_secs(5)), Some(0), "rodou o /bin/true");
        assert!(!marker.exists(), "rodou o arquivo trocado");
    }

    #[test]
    fn ts_env_is_refused_before_spawning() {
        let d = private_dir();
        let r = spawn_with(
            &Verified::unchecked(Path::new("/bin/true")),
            d.path(),
            &[("TS_AUTHKEY", "x")],
            false,
        );
        assert_eq!(r.err(), Some("ts_env"));
    }

    #[test]
    fn ts_env_prefixes() {
        assert!(ts_env("TS_AUTHKEY"));
        assert!(ts_env("TSNET_FORCE_LOGIN"));
        assert!(!ts_env("HOME"));
        assert!(!ts_env("XTS_A"));
    }

    #[test]
    fn exit_codes_map_to_reasons() {
        assert_eq!(exit_reason(Some(6), false), "ts_env");
        assert_eq!(exit_reason(Some(3), false), "state_dir");
        assert_eq!(exit_reason(Some(2), false), "usage");
        assert_eq!(exit_reason(None, false), "killed");
        // Depois do `hello`, 2 é o panic do Go, não argumento errado.
        assert_eq!(exit_reason(Some(2), true), "exited:2");
        assert_eq!(exit_reason(Some(6), true), "exited:6");
        assert_eq!(exit_reason(Some(1), true), "protocol");
        assert_eq!(exit_reason(Some(0), true), "exited");
    }

    fn gone(pid: i32) -> bool {
        // SAFETY: só pergunta se o pid existe.
        unsafe { libc::kill(pid, 0) != 0 }
    }

    #[test]
    fn drop_kills_and_reaps() {
        let child = Command::new("/bin/sh")
            .args(["-c", "sleep 60"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        drop(Helper::from_child(child));
        assert!(gone(pid), "o Drop colhe: nem zumbi sobra");
    }

    /// O filho sai do próprio grupo: `killpg` dá ESRCH e o sinal vai pelo pid.
    #[test]
    fn stop_kills_by_pid_when_the_child_left_its_group() {
        let child = Command::new("perl")
            .args(["-e", "setpgrp(0, getpgrp(getppid())) or die; sleep 60"])
            .process_group(0)
            .spawn()
            .expect("perl");
        let pid = child.id() as i32;
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: só consulta.
        while unsafe { libc::getpgid(pid) } == pid {
            assert!(Instant::now() < deadline, "o filho não trocou de grupo");
            std::thread::sleep(Duration::from_millis(10));
        }
        let h = Helper::from_child(child);
        let t = Instant::now();
        assert_eq!(h.stop(Duration::ZERO), None);
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(gone(pid));
    }

    /// Um "auxiliar" de shell: confere env vazio, stdin socket, e o grupo
    /// próprio que o `killpg` derruba junto com um neto.
    #[test]
    fn spawn_has_empty_env_own_group_and_stop_kills_group() {
        let d = private_dir();
        let script = d.path().join("fake");
        let out = d.path().join("out");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nenv > {o}.env\n[ -S /dev/stdin ] && echo sock > {o}.stdin\nsleep 60 &\necho $! > {o}.grandchild\nwait\n",
                o = out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (helper, core) = spawn(&Verified::unchecked(&script), d.path()).unwrap();
        let grandchild = {
            let p = out.with_extension("grandchild");
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(s) = std::fs::read_to_string(&p) {
                    if let Ok(pid) = s.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(Instant::now() < deadline, "o script não rodou");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let env = std::fs::read_to_string(out.with_extension("env")).unwrap();
        // `sh` acrescenta PWD/SHLVL/_ sozinho; nada herdado do teste.
        for line in env.lines() {
            let key = line.split('=').next().unwrap();
            assert!(matches!(key, "PWD" | "SHLVL" | "_" | "OLDPWD"), "{line}");
        }
        assert_eq!(
            std::fs::read_to_string(out.with_extension("stdin"))
                .unwrap()
                .trim(),
            "sock"
        );
        drop(core);
        helper.stop(Duration::from_millis(100));
        // SAFETY: só pergunta se o pid existe.
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(grandchild, 0) } == 0 {
            assert!(Instant::now() < deadline, "o neto sobreviveu ao killpg");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
