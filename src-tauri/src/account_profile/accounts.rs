//! Estado das contas de um perfil, e os comandos de entrar e sair.
//!
//! Cada consulta roda no env do perfil, com timeout curto, e a saída **nunca
//! vai para log**: ela traz e-mail, usuário e, em versões futuras dos CLIs,
//! quem sabe o quê. Binário ausente é "não instalado", não erro.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{AccountProfile, GitAccess};

/// Teto de cada consulta. O `gh auth status` vai à rede para conferir o token.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Teto do `logout`.
pub const LOGOUT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    In,
    Out,
    Missing,
    /// Não deu para conferir (timeout, sem rede, saída que não se lê). Nunca
    /// vira "não entrou": o dono acabaria logando de novo à toa.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountLine {
    pub state: AccountState,
    pub who: Option<String>,
}

impl AccountLine {
    fn new(state: AccountState, who: Option<String>) -> Self {
        Self { state, who }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountStatus {
    pub claude: AccountLine,
    pub codex: AccountLine,
    pub gh: AccountLine,
    pub git: AccountLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    Claude,
    Codex,
    Gh,
}

impl Account {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gh => "gh",
        }
    }

    /// O nome do binário no PATH.
    pub fn binary(self) -> &'static str {
        self.as_str()
    }

    /// O que a aba de login digita.
    pub fn login_line(self, access: GitAccess) -> String {
        match self {
            Self::Claude => "claude auth login".into(),
            Self::Codex => "codex login".into(),
            // `--insecure-storage`: o token fica no `hosts.yml` da pasta do
            // perfil (0600 numa pasta 0700). No Keychain, o `gh` grava o
            // token ativo num item comum a todo `GH_CONFIG_DIR`, e logar no
            // perfil trocaria a conta de fora dele.
            // `--skip-ssh-key`: a chave do perfil a tela mostra; o `gh` não
            // oferece nem sobe uma de `~/.ssh`.
            Self::Gh => match access {
                GitAccess::HttpsGh => {
                    "gh auth login --hostname github.com --git-protocol https --insecure-storage"
                        .into()
                }
                GitAccess::Ssh => "gh auth login --hostname github.com --git-protocol ssh \
                     --skip-ssh-key --insecure-storage"
                    .into(),
            },
        }
    }

    pub fn logout_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "logout"],
            Self::Codex => &["logout"],
            Self::Gh => &["auth", "logout", "--hostname", "github.com"],
        }
    }

    fn status_args(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["auth", "status", "--json"],
            Self::Codex => &["login", "status"],
            Self::Gh => &["auth", "status", "--hostname", "github.com"],
        }
    }
}

/// `claude auth status --json`: `loggedIn` e o e-mail, se vier. Saída que
/// não é o JSON esperado é "não deu para conferir".
pub fn parse_claude(stdout: &str) -> AccountLine {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return AccountLine::new(AccountState::Unknown, None);
    };
    match value.get("loggedIn").and_then(|v| v.as_bool()) {
        Some(true) => {}
        Some(false) => return AccountLine::new(AccountState::Out, None),
        None => return AccountLine::new(AccountState::Unknown, None),
    }
    let email = ["email", "emailAddress"]
        .iter()
        .find_map(|k| value.get(*k))
        .or_else(|| {
            ["account", "oauthAccount"].iter().find_map(|k| {
                let inner = value.get(*k)?;
                inner.get("email").or_else(|| inner.get("emailAddress"))
            })
        })
        .and_then(|v| v.as_str())
        .map(str::to_string);
    AccountLine::new(AccountState::In, email)
}

/// `codex login status`: sai 0 e diz "Logged in" quando entrou; "Not logged
/// in" quando não. Outra coisa é "não deu para conferir".
pub fn parse_codex(text: &str, exit: Option<i32>) -> AccountLine {
    let lower = text.to_ascii_lowercase();
    let state = if lower.contains("not logged in") {
        AccountState::Out
    } else if exit == Some(0) && lower.contains("logged in") {
        AccountState::In
    } else {
        AccountState::Unknown
    };
    AccountLine::new(state, None)
}

/// O `gh auth status` saiu com erro por rede (timeout, DNS, conexão): o
/// token pode estar bom.
fn gh_network_failure(lower: &str) -> bool {
    [
        "timeout",
        "timed out",
        "error connecting",
        "dial tcp",
        "no such host",
        "could not resolve",
        "connection refused",
        "network is unreachable",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

/// `gh auth status`: sai 0 com a conta ativa. O usuário vem de
/// "Logged in to github.com account NOME" (ou "… as NOME", versões antigas).
pub fn parse_gh(text: &str, exit: Option<i32>) -> AccountLine {
    if exit != Some(0) {
        let lower = text.to_ascii_lowercase();
        // Sem conta, ou token recusado pelo GitHub: não entrou. Rede ou
        // saída que não se lê: não deu para conferir.
        let out = !gh_network_failure(&lower)
            && (lower.contains("not logged into")
                || lower.contains("not logged in")
                || lower.contains("is invalid")
                || lower.contains("has expired"));
        let state = if out {
            AccountState::Out
        } else {
            AccountState::Unknown
        };
        return AccountLine::new(state, None);
    }
    let who = text.lines().find_map(|line| {
        let rest = line.split("Logged in to github.com").nth(1)?;
        let rest = rest.trim_start();
        let rest = rest
            .strip_prefix("account ")
            .or_else(|| rest.strip_prefix("as "))?;
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        (!name.is_empty()).then_some(name)
    });
    AccountLine::new(AccountState::In, who)
}

/// A identidade do git sai do próprio perfil.
pub fn git_line(profile: &AccountProfile) -> AccountLine {
    match (&profile.git_name, &profile.git_email) {
        (None, None) => AccountLine::new(AccountState::Out, None),
        (_, Some(email)) => AccountLine::new(AccountState::In, Some(email.clone())),
        (Some(name), None) => AccountLine::new(AccountState::In, Some(name.clone())),
    }
}

/// A saída de uma consulta: stdout, stderr e o código.
pub(crate) struct Probe {
    pub stdout: String,
    pub stderr: String,
    pub exit: Option<i32>,
}

/// Uma consulta, sem herdar nada do processo do TYBA além do `env` dado.
/// `None` no timeout ou se não subiu.
pub(crate) fn run(
    binary: &Path,
    args: &[&str],
    env: &HashMap<String, String>,
    cwd: &Path,
    timeout: Duration,
) -> Option<Probe> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Grupo próprio, para o timeout matar o que o CLI tiver aberto junto
    // (princípio 9), como no preflight do Claude.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    // Lido em threads: saída grande encheria o pipe e o processo nunca
    // terminaria antes do timeout.
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut buf);
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stderr, &mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&mut child);
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return None,
        }
    };
    let text = |h: std::thread::JoinHandle<Vec<u8>>| {
        String::from_utf8_lossy(&h.join().unwrap_or_default()).into_owned()
    };
    Some(Probe {
        stdout: text(out),
        stderr: text(err),
        exit: status.code(),
    })
}

#[cfg(unix)]
fn kill_group(child: &mut std::process::Child) {
    // SAFETY: o pgid é o pid do nosso filho, líder do próprio grupo
    // (`process_group(0)`).
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_group(child: &mut std::process::Child) {
    let _ = child.kill();
}

/// O binário pelo PATH do `env`.
pub fn find_binary(name: &str, env: &HashMap<String, String>) -> Option<PathBuf> {
    let path = env.get("PATH")?;
    // No Windows o `gh` é `gh.exe` (e o `claude` do npm, `claude.cmd`).
    let pathext = cfg!(windows).then(|| {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATHEXT"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
    });
    find_in_path(name, path, pathext.as_deref())
}

/// `name` no `path`; com `pathext` (Windows), também `name` + cada extensão.
pub fn find_in_path(name: &str, path: &str, pathext: Option<&str>) -> Option<PathBuf> {
    let exts: Vec<String> = pathext
        .map(|list| {
            list.split(';')
                .filter(|e| !e.is_empty())
                .flat_map(|e| [e.to_ascii_lowercase(), e.to_ascii_uppercase()])
                .collect()
        })
        .unwrap_or_default();
    std::env::split_paths(path).find_map(|dir| {
        let bare = dir.join(name);
        if bare.is_file() {
            return Some(bare);
        }
        exts.iter()
            .map(|ext| dir.join(format!("{name}{ext}")))
            .find(|p| p.is_file())
    })
}

fn probe(account: Account, env: &HashMap<String, String>, cwd: &Path) -> AccountLine {
    probe_with(account, env, cwd, STATUS_TIMEOUT)
}

fn probe_with(
    account: Account,
    env: &HashMap<String, String>,
    cwd: &Path,
    timeout: Duration,
) -> AccountLine {
    let Some(binary) = find_binary(account.binary(), env) else {
        return AccountLine::new(AccountState::Missing, None);
    };
    let Some(out) = run(&binary, account.status_args(), env, cwd, timeout) else {
        // Timeout ou não subiu: não dá para afirmar que não entrou.
        return AccountLine::new(AccountState::Unknown, None);
    };
    // O codex e o gh antigo escrevem o estado no stderr.
    let text = format!("{}\n{}", out.stdout, out.stderr);
    match account {
        Account::Claude => parse_claude(&out.stdout),
        Account::Codex => parse_codex(&text, out.exit),
        Account::Gh => parse_gh(&text, out.exit),
    }
}

/// O estado das quatro contas, as três consultas em paralelo.
pub fn status(
    profile: &AccountProfile,
    env: &HashMap<String, String>,
    cwd: &Path,
) -> AccountStatus {
    std::thread::scope(|scope| {
        let claude = scope.spawn(|| probe(Account::Claude, env, cwd));
        let codex = scope.spawn(|| probe(Account::Codex, env, cwd));
        let gh = scope.spawn(|| probe(Account::Gh, env, cwd));
        let out = |h: std::thread::ScopedJoinHandle<'_, AccountLine>| {
            h.join()
                .unwrap_or_else(|_| AccountLine::new(AccountState::Unknown, None))
        };
        AccountStatus {
            claude: out(claude),
            codex: out(codex),
            gh: out(gh),
            git: git_line(profile),
        }
    })
}

/// Sai da conta no env do perfil. Saída descartada.
pub fn logout(account: Account, env: &HashMap<String, String>, cwd: &Path) -> Result<(), String> {
    let Some(binary) = find_binary(account.binary(), env) else {
        return Ok(());
    };
    run(&binary, account.logout_args(), env, cwd, LOGOUT_TIMEOUT)
        .map(|_| ())
        .ok_or_else(|| format!("{} logout não terminou", account.as_str()))
}

#[cfg(test)]
mod tests {
    use super::super::ProfileColor;
    use super::*;

    #[test]
    fn claude_status_json() {
        assert_eq!(
            parse_claude(
                r#"{"loggedIn":true,"authMethod":"claude.ai","email":"dev@example.invalid"}"#
            ),
            AccountLine::new(AccountState::In, Some("dev@example.invalid".into()))
        );
        assert_eq!(
            parse_claude(r#"{"loggedIn":true,"account":{"email":"x@example.invalid"}}"#).who,
            Some("x@example.invalid".into())
        );
        assert_eq!(
            parse_claude(r#"{"loggedIn":true}"#),
            AccountLine::new(AccountState::In, None)
        );
        assert_eq!(
            parse_claude(r#"{"loggedIn":false}"#).state,
            AccountState::Out
        );
        // C4 do gate: o que não se lê não é "não entrou".
        assert_eq!(parse_claude("lixo").state, AccountState::Unknown);
        assert_eq!(parse_claude("{}").state, AccountState::Unknown);
    }

    #[test]
    fn codex_status_text() {
        assert_eq!(
            parse_codex("Logged in using ChatGPT\n", Some(0)).state,
            AccountState::In
        );
        assert_eq!(
            parse_codex("Not logged in\n", Some(1)).state,
            AccountState::Out
        );
        assert_eq!(
            parse_codex("Not logged in\n", Some(0)).state,
            AccountState::Out
        );
        assert_eq!(
            parse_codex("error: request timed out\n", Some(1)).state,
            AccountState::Unknown
        );
    }

    #[test]
    fn gh_status_text() {
        let new = "github.com\n  ✓ Logged in to github.com account fixture-user (keyring)\n  - Active account: true\n";
        assert_eq!(
            parse_gh(new, Some(0)),
            AccountLine::new(AccountState::In, Some("fixture-user".into()))
        );
        let old = "github.com\n  ✓ Logged in to github.com as fixture-old (oauth_token)\n";
        assert_eq!(parse_gh(old, Some(0)).who, Some("fixture-old".into()));
        assert_eq!(
            parse_gh("You are not logged into any GitHub hosts.", Some(1)).state,
            AccountState::Out
        );
        let invalid = "github.com\n  X Failed to log in to github.com account fixture-user (keyring)\n  - The token in keyring is invalid.\n";
        assert_eq!(parse_gh(invalid, Some(1)).state, AccountState::Out);
        // C4 do gate: offline não é "não entrou".
        let offline = "github.com\n  X Timeout trying to log in to github.com account fixture-user (default)\n";
        assert_eq!(parse_gh(offline, Some(1)).state, AccountState::Unknown);
        let dns = "error connecting to api.github.com\ncheck your internet connection";
        assert_eq!(parse_gh(dns, Some(1)).state, AccountState::Unknown);
        assert_eq!(
            serde_json::to_value(AccountState::Unknown).unwrap(),
            serde_json::json!("unknown")
        );
    }

    #[test]
    fn git_identity_comes_from_the_profile() {
        let mut p = AccountProfile {
            id: "a".into(),
            name: "A".into(),
            color: ProfileColor::Red,
            folders: vec![],
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        };
        assert_eq!(git_line(&p).state, AccountState::Out);
        p.git_name = Some("Dev".into());
        assert_eq!(
            git_line(&p),
            AccountLine::new(AccountState::In, Some("Dev".into()))
        );
    }

    #[test]
    fn login_lines_follow_the_git_access() {
        assert_eq!(
            Account::Claude.login_line(GitAccess::HttpsGh),
            "claude auth login"
        );
        assert_eq!(Account::Codex.login_line(GitAccess::Ssh), "codex login");
        assert_eq!(
            Account::Gh.login_line(GitAccess::HttpsGh),
            "gh auth login --hostname github.com --git-protocol https --insecure-storage"
        );
        assert_eq!(
            Account::Gh.login_line(GitAccess::Ssh),
            "gh auth login --hostname github.com --git-protocol ssh --skip-ssh-key --insecure-storage"
        );
    }

    /// Binário falso no PATH do env: a consulta roda no env dado (o do
    /// perfil), não no do processo, e ausente vira "não instalado".
    #[cfg(unix)]
    #[test]
    fn probe_runs_in_the_given_env_and_missing_is_not_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let fake = bin.join("claude");
        std::fs::write(
            &fake,
            "#!/bin/sh\nif [ \"$CLAUDE_CONFIG_DIR\" = /perfil/claude ]; then\n  printf '{\"loggedIn\":true,\"email\":\"fixture@example.invalid\"}'\nelse\n  printf '{\"loggedIn\":false}'\nfi\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env: HashMap<String, String> = [
            ("PATH".to_string(), bin.to_string_lossy().into_owned()),
            (
                "CLAUDE_CONFIG_DIR".to_string(),
                "/perfil/claude".to_string(),
            ),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            probe(Account::Claude, &env, tmp.path()),
            AccountLine::new(AccountState::In, Some("fixture@example.invalid".into()))
        );
        assert_eq!(
            probe(Account::Gh, &env, tmp.path()).state,
            AccountState::Missing
        );
    }

    /// C3 do gate: no Windows o binário tem extensão (`gh.exe`,
    /// `claude.cmd`); com `PATHEXT` ele é achado.
    #[test]
    fn find_in_path_tries_pathext() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("claude.cmd"), "").unwrap();
        let path = tmp.path().to_string_lossy().into_owned();
        assert_eq!(find_in_path("claude", &path, None), None);
        assert_eq!(
            find_in_path("claude", &path, Some(".COM;.EXE;.BAT;.CMD")),
            Some(tmp.path().join("claude.cmd"))
        );
    }

    /// C4 do gate: consulta que não termina vira "não deu para conferir".
    #[cfg(unix)]
    #[test]
    fn probe_that_never_answers_is_unknown() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("gh");
        std::fs::write(&fake, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env: HashMap<String, String> = [(
            "PATH".to_string(),
            tmp.path().to_string_lossy().into_owned(),
        )]
        .into();
        let line = probe_with(Account::Gh, &env, tmp.path(), Duration::from_millis(100));
        assert_eq!(line, AccountLine::new(AccountState::Unknown, None));
    }

    #[cfg(unix)]
    #[test]
    fn run_kills_on_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let env: HashMap<String, String> = HashMap::new();
        let started = Instant::now();
        let out = run(
            Path::new("/bin/sleep"),
            &["5"],
            &env,
            tmp.path(),
            Duration::from_millis(200),
        );
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
