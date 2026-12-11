//! O `gitconfig` e o `ssh_config` do perfil, gerados pelo core e nunca
//! editados à mão.
//!
//! Ordem importa no `gitconfig`: o include do `.gitconfig` do dono primeiro,
//! as trocas do perfil depois (a última vence). `helper =` vazio zera a lista
//! herdada (inclusive o `osxkeychain` da config de sistema da Apple), e a
//! senha https de um perfil nunca cai no item do Keychain de outro.

use std::path::{Path, PathBuf};

use super::{AccountProfile, GitAccess};

pub const GITCONFIG: &str = "gitconfig";
pub const SSH_CONFIG: &str = "ssh_config";
pub const SSH_KEY: &str = "id_ed25519";

/// Valor de config do git entre aspas, com `\` e `"` escapados.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Uma palavra para o `sh` que roda o helper `!…`.
fn sh_word(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// O `gitconfig` do perfil. `dir` é a pasta do perfil; `gh` o `gh` absoluto
/// (ou só `gh`, se não achado); `exists` diz quais configs do dono existem.
pub fn render_gitconfig(
    profile: &AccountProfile,
    home: &Path,
    dir: &Path,
    gh: &str,
    exists: &dyn Fn(&Path) -> bool,
) -> String {
    let mut out = format!(
        "# Gerado pelo TYBA para o perfil {}. Mudanças aqui se perdem.\n",
        quoted(&profile.name)
    );
    let includes: Vec<PathBuf> = [home.join(".gitconfig"), home.join(".config/git/config")]
        .into_iter()
        .filter(|p| exists(p))
        .collect();
    if !includes.is_empty() {
        out.push_str("[include]\n");
        for path in includes {
            out.push_str(&format!("\tpath = {}\n", quoted(&path.to_string_lossy())));
        }
    }
    if profile.git_name.is_some() || profile.git_email.is_some() {
        out.push_str("[user]\n");
        if let Some(name) = &profile.git_name {
            out.push_str(&format!("\tname = {}\n", quoted(name)));
        }
        if let Some(email) = &profile.git_email {
            out.push_str(&format!("\temail = {}\n", quoted(email)));
        }
    }
    out.push_str("[credential]\n\thelper =\n");
    match profile.git_access {
        GitAccess::HttpsGh => {
            let helper = format!("!{} auth git-credential", sh_word(gh));
            out.push_str("[credential \"https://github.com\"]\n\thelper =\n");
            out.push_str(&format!("\thelper = {}\n", quoted(&helper)));
            out.push_str("[url \"https://github.com/\"]\n");
            out.push_str("\tinsteadOf = git@github.com:\n");
            out.push_str("\tinsteadOf = ssh://git@github.com/\n");
        }
        GitAccess::Ssh => {
            let ssh_config = dir.join(SSH_CONFIG);
            let command = format!("ssh -F {}", sh_word(&ssh_config.to_string_lossy()));
            out.push_str(&format!("[core]\n\tsshCommand = {}\n", quoted(&command)));
        }
    }
    out
}

/// Argumento do `ssh_config` entre aspas.
fn ssh_quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('"', ""))
}

/// O `ssh_config` do perfil (só com acesso por SSH): a chave do perfil no
/// `github.com`, sem agente e sem as outras chaves; o resto dos hosts segue o
/// `~/.ssh/config` do dono. O `Include` vai num `Host *`: solto depois do
/// `Host github.com`, valeria só para ele.
pub fn render_ssh_config(home: &Path, dir: &Path) -> String {
    let key = dir.join("ssh").join(SSH_KEY);
    format!(
        "# Gerado pelo TYBA. Mudanças aqui se perdem.\n\
         Host github.com\n\
         \tIdentityFile {}\n\
         \tIdentitiesOnly yes\n\
         \tIdentityAgent none\n\
         \n\
         Host *\n\
         \tInclude {}\n",
        ssh_quoted(&key.to_string_lossy()),
        ssh_quoted(&home.join(".ssh/config").to_string_lossy()),
    )
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    crate::session::create_private_dir(dir)?;
    crate::session::verify_private_dir(dir)
}

/// O `gh` absoluto, pelo PATH de login.
pub fn gh_binary() -> Option<PathBuf> {
    std::env::split_paths(&crate::shell_path::agent_path())
        .map(|dir| dir.join(crate::forge::github::CLI))
        .find(|p| p.is_file())
}

/// Cria a pasta do perfil (0700) e regrava os arquivos gerados.
pub fn write_files(profile: &AccountProfile, home: &Path) -> std::io::Result<PathBuf> {
    let dir = profile.dir(home);
    private_dir(&super::profiles_root(home))?;
    private_dir(&dir)?;
    for sub in ["claude", "codex", "gh", "ssh"] {
        private_dir(&dir.join(sub))?;
    }
    let gh = gh_binary()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::forge::github::CLI.to_string());
    let body = render_gitconfig(profile, home, &dir, &gh, &|p| p.is_file());
    crate::session::write_private(&dir, GITCONFIG, &body)?;
    match profile.git_access {
        GitAccess::Ssh => {
            crate::session::write_private(&dir, SSH_CONFIG, &render_ssh_config(home, &dir))?
        }
        GitAccess::HttpsGh => {
            let _ = std::fs::remove_file(dir.join(SSH_CONFIG));
        }
    }
    Ok(dir)
}

/// A chave pública do perfil. Com acesso por SSH e sem chave, gera uma
/// (`ssh-keygen -t ed25519 -N ""`). Com https, só lê a que houver.
pub fn public_key(profile: &AccountProfile, home: &Path) -> Result<Option<String>, String> {
    let ssh = profile.dir(home).join("ssh");
    let key = ssh.join(SSH_KEY);
    let public = ssh.join(format!("{SSH_KEY}.pub"));
    if !key.is_file() {
        if profile.git_access != GitAccess::Ssh {
            return Ok(None);
        }
        private_dir(&ssh).map_err(|e| e.to_string())?;
        let comment = format!("{} (TYBA)", profile.name);
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", &comment, "-f"])
            .arg(&key)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("ssh-keygen: {e}"))?;
        if !status.success() {
            return Err("ssh-keygen falhou".into());
        }
    }
    match std::fs::read_to_string(&public) {
        Ok(text) => Ok(Some(text.trim().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::ProfileColor;
    use super::*;

    fn profile(access: GitAccess) -> AccountProfile {
        AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: ProfileColor::Blue,
            folders: vec![],
            git_access: access,
            git_name: Some("Fixture Dev".into()),
            git_email: Some("dev@example.invalid".into()),
            vars: vec![],
        }
    }

    fn render(access: GitAccess, exists: bool) -> String {
        render_gitconfig(
            &profile(access),
            Path::new("/home/fixture"),
            Path::new("/home/fixture/.tyba/profiles/acme"),
            "/opt/bin/gh",
            &|_| exists,
        )
    }

    fn at(body: &str, needle: &str) -> usize {
        body.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} ausente em {body}"))
    }

    #[test]
    fn include_comes_before_the_overrides() {
        let body = render(GitAccess::HttpsGh, true);
        let include = at(&body, "[include]");
        assert!(body.contains("\tpath = \"/home/fixture/.gitconfig\"\n"));
        assert!(body.contains("\tpath = \"/home/fixture/.config/git/config\"\n"));
        assert!(include < at(&body, "[user]"));
        assert!(include < at(&body, "[credential]"));
        assert!(body.starts_with("# Gerado pelo TYBA"));
        // Sem os arquivos do dono, sem include.
        assert!(!render(GitAccess::HttpsGh, false).contains("[include]"));
    }

    #[test]
    fn empty_helper_resets_the_inherited_list() {
        for access in [GitAccess::HttpsGh, GitAccess::Ssh] {
            let body = render(access, true);
            assert!(body.contains("[credential]\n\thelper =\n"), "{body}");
        }
        let https = render(GitAccess::HttpsGh, true);
        let reset = at(&https, "[credential \"https://github.com\"]\n\thelper =\n");
        assert!(
            reset < at(&https, "helper = \"!'/opt/bin/gh' auth git-credential\""),
            "{https}"
        );
    }

    #[test]
    fn insteadof_only_with_https_and_sshcommand_only_with_ssh() {
        let https = render(GitAccess::HttpsGh, true);
        assert!(https.contains("insteadOf = git@github.com:"));
        assert!(https.contains("insteadOf = ssh://git@github.com/"));
        assert!(!https.contains("sshCommand"));
        let ssh = render(GitAccess::Ssh, true);
        assert!(!ssh.contains("insteadOf"));
        assert!(!ssh.contains("auth git-credential"));
        assert!(
            ssh.contains("sshCommand = \"ssh -F '/home/fixture/.tyba/profiles/acme/ssh_config'\"")
        );
    }

    /// O git lê o arquivo gerado como o esperado: identidade, helper zerado e
    /// a troca de URL.
    #[test]
    fn git_reads_the_generated_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = profile(GitAccess::HttpsGh);
        p.git_name = Some("Nome \"com\" aspas".into());
        let file = tmp.path().join("gitconfig");
        std::fs::write(
            &file,
            render_gitconfig(&p, tmp.path(), tmp.path(), "/opt/my gh/gh", &|_| false),
        )
        .unwrap();
        let get = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["config", "--file"])
                .arg(&file)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(get(&["--get", "user.name"]).trim(), "Nome \"com\" aspas");
        assert_eq!(
            get(&["--get-all", "credential.https://github.com.helper"]),
            "\n!'/opt/my gh/gh' auth git-credential\n"
        );
        assert_eq!(
            get(&["--get-all", "url.https://github.com/.insteadOf"]),
            "git@github.com:\nssh://git@github.com/\n"
        );
    }

    /// Guarda-corpo: o `gitconfig` de um perfil não troca o `core.hooksPath`
    /// do TYBA. Config por env (`GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n`) vence o
    /// arquivo do `GIT_CONFIG_GLOBAL`.
    #[test]
    fn profile_gitconfig_never_beats_the_tyba_hooks_path() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(init.success());

        let global = tmp.path().join("gitconfig");
        let mut body = render(GitAccess::HttpsGh, false);
        body.push_str("[core]\n\thooksPath = /outro\n");
        std::fs::write(&global, body).unwrap();

        let tyba_hooks = tmp.path().join("tyba-hooks");
        let hooks_env =
            crate::agent::git_hooks::config_env(|_| None, &tyba_hooks.to_string_lossy());
        let out = std::process::Command::new("git")
            .args(["config", "--get", "core.hooksPath"])
            .current_dir(&repo)
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .envs(hooks_env)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            tyba_hooks.to_string_lossy()
        );

        // Sem o env do TYBA, o arquivo do perfil valeria: o teste mede algo.
        let out = std::process::Command::new("git")
            .args(["config", "--get", "core.hooksPath"])
            .current_dir(&repo)
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "/outro");
    }

    #[test]
    fn ssh_config_pins_the_key_and_includes_the_owner_config() {
        let body = render_ssh_config(
            Path::new("/home/fixture"),
            Path::new("/home/fixture/.tyba/profiles/acme"),
        );
        let host = at(&body, "Host github.com");
        assert!(body.contains("IdentityFile \"/home/fixture/.tyba/profiles/acme/ssh/id_ed25519\""));
        assert!(body.contains("IdentitiesOnly yes"));
        assert!(body.contains("IdentityAgent none"));
        assert!(host < at(&body, "Host *\n\tInclude \"/home/fixture/.ssh/config\""));
    }
}
