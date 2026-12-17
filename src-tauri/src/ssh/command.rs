//! O único lugar que cria processo `ssh` (e o `ssh-add`).
//!
//! Todo `ssh` do core recebe `PATH` e `SSH_AUTH_SOCK` do login shell do dono:
//! o app lançado pelo Dock herda o ambiente do launchd, e sem isso o `ssh` do
//! TYBA não enxerga o agente que o `ssh` digitado à mão enxerga.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use portable_pty::CommandBuilder;

use crate::error::AppError;
use crate::shell_path::{login_env, LoginEnv};

const SSH: &str = if cfg!(windows) { "ssh.exe" } else { "ssh" };
const SSH_ADD: &str = if cfg!(windows) {
    "ssh-add.exe"
} else {
    "ssh-add"
};
const SSH_KEYGEN: &str = if cfg!(windows) {
    "ssh-keygen.exe"
} else {
    "ssh-keygen"
};

fn find_in_path(program: &str, path: Option<&str>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// O binário resolvido no PATH do login shell. Não achou? O nome cru, e o SO
/// procura no PATH que o processo já tem.
fn program(name: &str, env: &LoginEnv) -> OsString {
    find_in_path(name, env.path.as_deref())
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|| OsString::from(name))
}

fn env_pairs(env: &LoginEnv) -> Vec<(&'static str, String)> {
    let mut pairs = Vec::new();
    if let Some(path) = &env.path {
        pairs.push(("PATH", path.clone()));
    }
    if let Some(sock) = &env.ssh_auth_sock {
        pairs.push(("SSH_AUTH_SOCK", sock.clone()));
    }
    pairs
}

fn resolved_env() -> &'static LoginEnv {
    static ENV: OnceLock<LoginEnv> = OnceLock::new();
    ENV.get_or_init(login_env)
}

fn std_command_with(name: &str, env: &LoginEnv) -> Command {
    let mut cmd = Command::new(program(name, env));
    for (k, v) in env_pairs(env) {
        cmd.env(k, v);
    }
    crate::repo::no_console_window(&mut cmd);
    cmd
}

/// `ssh` para processo sem terminal: probe, túnel, SFTP, `ssh -G`, teste.
pub fn std_command() -> Command {
    std_command_with(SSH, resolved_env())
}

/// `ssh` para o PTY do Cano.
pub fn pty_command() -> CommandBuilder {
    let env = resolved_env();
    let mut cmd = CommandBuilder::new(program(SSH, env));
    for (k, v) in env_pairs(env) {
        cmd.env(k, v);
    }
    cmd
}

/// Para o log de diagnóstico do pane: o multiplex que o `ssh` do
/// [`pty_command`] recebe pelo bloco do Host (`ControlPath` como está no
/// config, com `~`, nunca o caminho expandido) e se o agente veio do login.
pub fn diag_pty_options(alias: &str) {
    crate::diag!(
        "ssh",
        "{alias}: pane: multiplex {}; SSH_AUTH_SOCK do login: {}; PATH do login: {}",
        if cfg!(unix) {
            crate::ssh::config::MULTIPLEX
                .lines()
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            "nenhum (Windows não tem ControlMaster)".to_string()
        },
        if resolved_env().ssh_auth_sock.is_some() {
            "sim"
        } else {
            "não"
        },
        if resolved_env().path.is_some() {
            "sim"
        } else {
            "não"
        }
    );
}

/// `ssh-add` para listar as chaves do agente, com o mesmo ambiente.
pub fn ssh_add_command() -> Command {
    std_command_with(SSH_ADD, resolved_env())
}

/// `ssh-keygen` para inspecionar uma chave (digital, se abre sem passphrase).
pub fn keygen_command() -> Command {
    std_command_with(SSH_KEYGEN, resolved_env())
}

/// Para processo que chama o `ssh` por conta própria — o `docker` com
/// `DOCKER_HOST=ssh://`.
pub fn apply_env(cmd: &mut Command) {
    for (k, v) in env_pairs(resolved_env()) {
        cmd.env(k, v);
    }
}

/// O mesmo, para processo que roda num PTY (aba de container remoto).
pub fn apply_pty_env(cmd: &mut CommandBuilder) {
    for (k, v) in env_pairs(resolved_env()) {
        cmd.env(k, v);
    }
}

/// Existe um master (`ControlMaster`) vivo para este alias?
pub fn master_alive(alias: &str) -> bool {
    let started = Instant::now();
    let alive = std_command()
        .args(["-O", "check", "--", alias])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    crate::diag!(
        "ssh",
        "{alias}: master {} ({} ms)",
        if alive { "vivo" } else { "ausente" },
        crate::diag::ms(started)
    );
    alive
}

fn password_aliases() -> &'static RwLock<HashSet<String>> {
    static ALIASES: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    ALIASES.get_or_init(|| RwLock::new(HashSet::new()))
}

/// Atualizado a cada materialização: quem abre conexão de fundo só sabe o alias.
pub fn set_password_aliases(aliases: impl IntoIterator<Item = String>) {
    *password_aliases().write() = aliases.into_iter().collect();
}

/// Hosts de chave em arquivo (método `File`, ou `Auto` com `identity_file`
/// própria), com o caminho da chave: quem abre conexão de fundo só sabe o
/// alias. Atualizado a cada materialização, como o de senha.
fn key_files() -> &'static RwLock<HashMap<String, PathBuf>> {
    static FILES: OnceLock<RwLock<HashMap<String, PathBuf>>> = OnceLock::new();
    FILES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// O `ProxyJump` de cada Host cadastrado, como está no Host.
fn proxy_jumps() -> &'static RwLock<HashMap<String, String>> {
    static JUMPS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    JUMPS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Quanto vale o veredito de `key_locked` de um alias: o bastante para um
/// agente pendurado não custar o prazo do `ssh-add` a cada conexão de fundo.
const KEY_LOCKED_TTL: Duration = Duration::from_secs(5);

type LockedCache = Mutex<HashMap<String, (Instant, bool)>>;

fn key_locked_cache() -> &'static LockedCache {
    static CACHE: OnceLock<LockedCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn set_key_files(files: impl IntoIterator<Item = (String, PathBuf)>) {
    *key_files().write() = files.into_iter().collect();
    key_locked_cache().lock().clear();
}

pub fn set_proxy_jumps(jumps: impl IntoIterator<Item = (String, String)>) {
    *proxy_jumps().write() = jumps.into_iter().collect();
}

const PASSWORD_NEEDS_SESSION: &str = "ssh.password_needs_session";
const KEY_NEEDS_SESSION: &str = "ssh.key_needs_session";

/// `needs_session` devolve o código do erro quando o Host só serve por cima
/// do master, e `None` quando não precisa dele.
fn require_session_with(
    alias: &str,
    needs_session: impl FnOnce() -> Option<&'static str>,
    master_alive: impl FnOnce(&str) -> bool,
) -> Result<(), AppError> {
    let Some(code) = needs_session() else {
        return Ok(());
    };
    if master_alive(alias) {
        crate::diag!("ssh", "{alias}: gate {code}: passa pelo master");
        return Ok(());
    }
    crate::diag!(
        "ssh",
        "{alias}: gate {code}: sem master, conexão de fundo recusada"
    );
    Err(AppError::new(code).with("alias", alias))
}

/// Regra 27: conexão de fundo (SFTP, docker, túnel) não tem onde pedir senha.
/// Host de senha só serve por cima do master de uma sessão aberta; sem ele,
/// falha na hora em vez de esperar o timeout.
///
/// Chave com passphrase fora do agente é o mesmo caso: em `BatchMode` cada
/// conexão de fundo é uma autenticação recusada, e o servidor conta as
/// recusas (`PerSourcePenalties` do OpenSSH, fail2ban) até derrubar a do pane
/// — a única que pediria a passphrase. Vale para a chave do Host e para a de
/// cada salto do `ProxyJump` que é Host cadastrado.
pub fn require_session_if_password(alias: &str) -> Result<(), AppError> {
    require_session_with(
        alias,
        || {
            if password_aliases().read().contains(alias) {
                crate::diag!("ssh", "{alias}: gate: Host de senha");
                return Some(PASSWORD_NEEDS_SESSION);
            }
            let keys = key_files().read().clone();
            let jumps = proxy_jumps().read().clone();
            key_reason(alias, &keys, &jumps, |a, path| {
                cached_key_locked(key_locked_cache(), a, Instant::now(), || {
                    key_locked(a, path)
                })
            })
        },
        master_alive,
    )
}

/// `KEY_NEEDS_SESSION` quando a chave do Host, ou a de algum salto, está
/// trancada.
fn key_reason(
    alias: &str,
    keys: &HashMap<String, PathBuf>,
    jumps: &HashMap<String, String>,
    locked: impl Fn(&str, &Path) -> bool,
) -> Option<&'static str> {
    let chain = jump_chain(alias, jumps);
    if chain.len() > 1 {
        crate::diag!("ssh", "{alias}: saltos do ProxyJump {:?}", &chain[1..]);
    }
    let blocking = chain
        .iter()
        .find(|a| keys.get(*a).is_some_and(|path| locked(a, path)));
    crate::diag!(
        "ssh",
        "{alias}: gate da chave: {}",
        match blocking {
            Some(a) if a == alias => "chave do Host trancada".to_string(),
            Some(a) => format!("chave do salto {a} trancada"),
            None => "nenhuma chave trancada".to_string(),
        }
    );
    blocking.map(|_| KEY_NEEDS_SESSION)
}

/// O alias e, em seguida, cada salto do `ProxyJump` (de novo os saltos de
/// cada salto), sem repetir. `user@host:porta` vira `host`: é pelo nome que o
/// `ssh` acha o bloco do salto.
fn jump_chain(alias: &str, jumps: &HashMap<String, String>) -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut todo = vec![alias.to_string()];
    while let Some(next) = todo.pop() {
        if chain.contains(&next) {
            continue;
        }
        if let Some(spec) = jumps.get(&next) {
            for hop in spec.split(',') {
                let hop = hop.trim();
                let hop = hop.rsplit_once('@').map_or(hop, |(_, h)| h);
                let hop = hop.split_once(':').map_or(hop, |(h, _)| h);
                if !hop.is_empty() {
                    todo.push(hop.to_string());
                }
            }
        }
        chain.push(next);
    }
    chain
}

/// O veredito guardado do alias, se ainda vale em `now`; senão calcula e guarda.
fn cached_key_locked(
    cache: &LockedCache,
    alias: &str,
    now: Instant,
    compute: impl FnOnce() -> bool,
) -> bool {
    if let Some(&(at, locked)) = cache.lock().get(alias) {
        if now.saturating_duration_since(at) < KEY_LOCKED_TTL {
            crate::diag!("ssh", "{alias}: chave trancada={locked} (do cache)");
            return locked;
        }
    }
    let started = Instant::now();
    let locked = compute();
    cache.lock().insert(alias.to_string(), (now, locked));
    crate::diag!(
        "ssh",
        "{alias}: chave trancada={locked} (calculado em {} ms)",
        crate::diag::ms(started)
    );
    locked
}

/// A chave do Host é cifrada e o agente dele, que respondeu, não a tem.
fn key_locked(alias: &str, path: &Path) -> bool {
    crate::ssh::test_conn::needs_passphrase(&crate::session::expand_home(path), || {
        crate::ssh::agent_keys::fingerprints(alias)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_env(dir: &Path) -> LoginEnv {
        LoginEnv {
            path: Some(format!("{}:/usr/bin:/bin", dir.display())),
            ssh_auth_sock: Some("/tmp/fake-agent.sock".into()),
            vars: None,
        }
    }

    #[cfg(unix)]
    fn executable(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn ssh_vem_do_path_do_login_shell_com_o_agente_dele() {
        let dir = tempfile::tempdir().unwrap();
        let fake = executable(dir.path(), "ssh");
        let env = fake_env(dir.path());
        let cmd = std_command_with(SSH, &env);
        assert_eq!(cmd.get_program(), fake.as_os_str());
        let envs: Vec<(String, String)> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert!(envs.contains(&("SSH_AUTH_SOCK".into(), "/tmp/fake-agent.sock".into())));
        assert!(envs.contains(&("PATH".into(), env.path.clone().unwrap())));
        assert_eq!(
            envs.len(),
            2,
            "nenhuma outra variável do login shell atravessa"
        );
    }

    #[cfg(unix)]
    #[test]
    fn arquivo_sem_permissao_de_execucao_nao_e_o_ssh() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ssh"), "nao executa").unwrap();
        let found = find_in_path("ssh", Some(&format!("{}:/usr/bin", dir.path().display())));
        assert_ne!(found, Some(dir.path().join("ssh")));
    }

    #[test]
    fn sem_path_resolvido_o_nome_cru_fica() {
        assert_eq!(program(SSH, &LoginEnv::default()), OsString::from(SSH));
    }

    #[test]
    fn host_de_senha_sem_master_falha_na_hora() {
        let password = || Some(PASSWORD_NEEDS_SESSION);
        let err = require_session_with("vps-senha", password, |_| false).unwrap_err();
        assert_eq!(err.code, "ssh.password_needs_session");
        assert_eq!(
            err.params.get("alias").map(String::as_str),
            Some("vps-senha")
        );
        assert!(require_session_with("vps-senha", password, |_| true).is_ok());
        let mut asked = false;
        assert!(require_session_with(
            "vps-chave",
            || None,
            |_| {
                asked = true;
                false
            }
        )
        .is_ok());
        assert!(!asked, "host de chave não paga um `ssh -O check`");
    }

    #[test]
    fn registro_de_hosts_de_senha_segue_a_materializacao() {
        set_password_aliases(["tyba-test-registro-senha".to_string()]);
        let err = require_session_if_password("tyba-test-registro-senha");
        set_password_aliases(Vec::new());
        assert!(
            err.is_err(),
            "alias sem master vivo (nome que não existe) com método senha"
        );
        assert!(require_session_if_password("tyba-test-registro-senha").is_ok());
    }

    /// Chave sintética num tempdir; `None` sem `ssh-keygen` na máquina.
    #[cfg(unix)]
    fn synthetic_key(dir: &Path, name: &str, passphrase: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        let status = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-C",
                "descartavel",
                "-N",
                passphrase,
                "-f",
            ])
            .arg(&path)
            .status()
            .ok()?;
        assert!(status.success());
        Some(path)
    }

    /// O bug do usuário: chave com passphrase fora do agente recebe o mesmo
    /// tratamento do Host de senha — sem master, conexão de fundo falha aqui,
    /// sem gastar uma autenticação no servidor.
    #[cfg(unix)]
    #[test]
    fn chave_com_passphrase_fora_do_agente_e_tratada_como_host_de_senha() {
        let dir = tempfile::tempdir().unwrap();
        let Some(locked) = synthetic_key(dir.path(), "cifrada", "senha-descartavel-de-teste")
        else {
            eprintln!("ssh-keygen ausente: teste pulado");
            return;
        };
        let open = synthetic_key(dir.path(), "aberta", "").unwrap();
        let locked_out = |path: &Path, agent: Vec<String>| {
            let path = path.to_path_buf();
            move || {
                crate::ssh::test_conn::needs_passphrase(&path, move || Some(agent))
                    .then_some(KEY_NEEDS_SESSION)
            }
        };

        let err = require_session_with("vps-cifrada", locked_out(&locked, vec![]), |_| false)
            .unwrap_err();
        assert_eq!(err.code, "ssh.key_needs_session");
        assert!(
            require_session_with("vps-cifrada", locked_out(&locked, vec![]), |_| true).is_ok(),
            "com a sessão aberta o master já autenticou"
        );

        let fp = String::from_utf8(
            Command::new("ssh-keygen")
                .args(["-l", "-E", "sha256", "-f"])
                .arg(&locked)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_string();
        let mut asked = false;
        assert!(
            require_session_with("vps-cifrada", locked_out(&locked, vec![fp]), |_| {
                asked = true;
                false
            })
            .is_ok(),
            "no agente a chave autentica sozinha"
        );
        assert!(!asked);
        assert!(
            require_session_with("vps-aberta", locked_out(&open, vec![]), |_| false).is_ok(),
            "chave sem passphrase segue livre"
        );
    }

    #[cfg(unix)]
    #[test]
    fn registro_de_chaves_segue_a_materializacao() {
        let dir = tempfile::tempdir().unwrap();
        let Some(locked) = synthetic_key(dir.path(), "cifrada", "senha-descartavel-de-teste")
        else {
            eprintln!("ssh-keygen ausente: teste pulado");
            return;
        };
        let open = synthetic_key(dir.path(), "aberta", "").unwrap();
        set_key_files([
            ("tyba-test-registro-cifrada".to_string(), locked),
            ("tyba-test-registro-aberta".to_string(), open),
        ]);
        let locked_err = require_session_if_password("tyba-test-registro-cifrada");
        let open_ok = require_session_if_password("tyba-test-registro-aberta");
        set_key_files(Vec::new());
        assert_eq!(
            locked_err.unwrap_err().code,
            "ssh.key_needs_session",
            "alias sem master vivo com a chave sintética cifrada, fora de qualquer agente"
        );
        assert!(open_ok.is_ok());
        assert!(require_session_if_password("tyba-test-registro-cifrada").is_ok());
    }

    /// Chave trancada só no bastion também segura o Host que salta por ele,
    /// inclusive com `user@` e porta no `ProxyJump`, e em cadeia.
    #[test]
    fn chave_trancada_no_salto_do_proxy_jump_pede_sessao() {
        let keys: HashMap<String, PathBuf> = [
            ("bastion".to_string(), PathBuf::from("/sintetica/bastion")),
            ("vps".to_string(), PathBuf::from("/sintetica/vps")),
        ]
        .into();
        let jumps: HashMap<String, String> = [
            ("vps".to_string(), "deploy@bastion:2222".to_string()),
            ("interno".to_string(), "fora-do-cadastro, vps".to_string()),
            ("laco".to_string(), "laco".to_string()),
        ]
        .into();
        let only_bastion = |a: &str, _: &Path| a == "bastion";
        assert_eq!(
            key_reason("vps", &keys, &jumps, only_bastion),
            Some(KEY_NEEDS_SESSION)
        );
        assert_eq!(
            key_reason("interno", &keys, &jumps, only_bastion),
            Some(KEY_NEEDS_SESSION),
            "o salto do salto também conta"
        );
        assert_eq!(key_reason("bastion", &keys, &jumps, |_, _| false), None);
        assert_eq!(key_reason("laco", &keys, &jumps, |_, _| true), None);
        assert_eq!(
            jump_chain("interno", &jumps),
            ["interno", "vps", "bastion", "fora-do-cadastro"]
        );
    }

    /// O veredito vale `KEY_LOCKED_TTL` por alias; depois disso, recalcula.
    #[test]
    fn veredito_da_chave_fica_em_cache_por_pouco_tempo() {
        let cache = LockedCache::default();
        let t0 = Instant::now();
        let calls = std::cell::Cell::new(0);
        let compute = |v: bool| {
            calls.set(calls.get() + 1);
            v
        };
        assert!(cached_key_locked(&cache, "vps", t0, || compute(true)));
        assert!(cached_key_locked(
            &cache,
            "vps",
            t0 + Duration::from_secs(1),
            || compute(false)
        ));
        assert_eq!(calls.get(), 1, "dentro do prazo não consulta de novo");
        assert!(!cached_key_locked(&cache, "outro", t0, || compute(false)));
        assert_eq!(calls.get(), 2, "o cache é por alias");
        assert!(!cached_key_locked(
            &cache,
            "vps",
            t0 + KEY_LOCKED_TTL,
            || compute(false)
        ));
        assert_eq!(calls.get(), 3);
    }

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Regra 26: um `ssh` montado fora daqui nasce sem o agente do dono, e o
    /// sintoma é o Host que conecta no terminal e não conecta pelo TYBA.
    #[test]
    fn nenhum_ssh_nasce_fora_do_construtor() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let own = src.join("ssh").join("command.rs");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(
            files.len() > 50,
            "a varredura tem de alcançar o crate inteiro"
        );
        let needle = ["new(", "\"ssh\")"].concat();
        let offenders: Vec<String> = files
            .iter()
            .filter(|f| **f != own)
            .filter(|f| std::fs::read_to_string(f).unwrap().contains(&needle))
            .map(|f| f.display().to_string())
            .collect();
        assert!(
            offenders.is_empty(),
            "ssh montado fora do construtor: {offenders:?}"
        );
    }
}
