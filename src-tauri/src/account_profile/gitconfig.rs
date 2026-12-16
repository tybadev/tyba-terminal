//! O `gitconfig` e o `ssh_config` do perfil, gerados pelo core e nunca
//! editados à mão. Regravados só quando o perfil é salvo.
//!
//! Ordem importa no `gitconfig`:
//! - as trocas de URL do GitHub vêm **antes** do include: o git usa o
//!   `insteadOf` de prefixo mais longo e, no empate, o primeiro lido — então
//!   o nosso (que inclui a troca de um prefixo por ele mesmo) vence um
//!   `insteadOf` do `.gitconfig` do dono que mandaria o push pela outra via;
//! - o include do `.gitconfig` do dono (sempre: o git ignora arquivo ausente);
//! - as trocas do perfil depois (a última vence). `helper =` vazio zera a
//!   lista herdada (inclusive o `osxkeychain` da config de sistema da Apple),
//!   e a senha https de um perfil nunca cai no item do Keychain de outro;
//! - a assinatura de commit é sempre a do perfil: com Chave SSH, a chave do
//!   perfil; sem ela, desligada. Sem isso o `commit.gpgsign` e a
//!   `user.signingkey` do dono, vindos do include, assinariam os commits do
//!   perfil com a chave pessoal.

use std::path::{Path, PathBuf};

use super::{AccountProfile, GitAccess};

pub const GITCONFIG: &str = "gitconfig";
pub const SSH_CONFIG: &str = "ssh_config";
pub const SSH_KEY: &str = "id_ed25519";

/// Segunda linha do `gitconfig` gerado. Arquivo do TYBA sem ela é de uma
/// versão anterior (sem a assinatura e a identidade fechadas) e é regravado.
pub const VERSION_MARK: &str = "# tyba-gitconfig v2";

/// Os três jeitos de escrever um remote do GitHub.
const GITHUB_PREFIXES: &[&str] = &[
    "https://github.com/",
    "git@github.com:",
    "ssh://git@github.com/",
];

/// Valor de config do git entre aspas, com `\` e `"` escapados.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Uma palavra para o `sh` que roda o helper `!…`.
fn sh_word(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// O `gitconfig` do perfil. `dir` é a pasta do perfil; `gh` o `gh` absoluto
/// (ou só `gh`, se não achado).
pub fn render_gitconfig(profile: &AccountProfile, home: &Path, dir: &Path, gh: &str) -> String {
    let mut out = format!(
        "# Gerado pelo TYBA para o perfil {}. Mudanças aqui se perdem.\n{VERSION_MARK}\n",
        quoted(&profile.name)
    );
    // Todo remote do GitHub vai pela via do perfil (https com o `gh`, ou a
    // chave SSH), no fetch e no push.
    let target = match profile.git_access {
        GitAccess::HttpsGh => "https://github.com/",
        GitAccess::Ssh => "git@github.com:",
    };
    out.push_str(&format!("[url {}]\n", quoted(target)));
    for prefix in GITHUB_PREFIXES {
        out.push_str(&format!("\tinsteadOf = {prefix}\n"));
        out.push_str(&format!("\tpushInsteadOf = {prefix}\n"));
    }
    out.push_str("[include]\n");
    for path in [home.join(".gitconfig"), home.join(".config/git/config")] {
        out.push_str(&format!("\tpath = {}\n", quoted(&path.to_string_lossy())));
    }
    out.push_str(&render_identity(profile));
    out.push_str(&render_signing(profile, dir));
    out.push_str("[credential]\n\thelper =\n");
    match profile.git_access {
        GitAccess::HttpsGh => {
            let helper = format!("!{} auth git-credential", sh_word(gh));
            out.push_str("[credential \"https://github.com\"]\n\thelper =\n");
            out.push_str(&format!("\thelper = {}\n", quoted(&helper)));
        }
        GitAccess::Ssh => {
            let ssh_config = dir.join(SSH_CONFIG);
            let command = format!("ssh -F {}", sh_word(&ssh_config.to_string_lossy()));
            out.push_str(&format!("[core]\n\tsshCommand = {}\n", quoted(&command)));
        }
    }
    out
}

/// A identidade do perfil em `user`, `author` e `committer`: o `[author]` ou
/// o `[committer]` do dono, vindos do include, venceriam o `user` do perfil.
/// Sem nome **e** e-mail no perfil, tudo vazio, e o git recusa o commit
/// (`empty ident`) em vez de usar a identidade do dono. Termina dentro do
/// `[user]`, para a [`render_signing`] seguir nele.
fn render_identity(profile: &AccountProfile) -> String {
    let (name, email) = match (&profile.git_name, &profile.git_email) {
        (Some(name), Some(email)) => (quoted(name), quoted(email)),
        _ => (String::new(), String::new()),
    };
    let mut out = String::new();
    for section in ["author", "committer", "user"] {
        out.push_str(&format!(
            "[{section}]\n\tname = {name}\n\temail = {email}\n"
        ));
    }
    out.push_str("\tuseConfigOnly = true\n");
    out
}

/// A assinatura do perfil, logo depois do `name`/`email` (ainda no
/// `[user]`). Com Chave SSH, o caminho da chave privada do perfil: o perfil
/// roda sem ssh-agent, e a pública sem agente só assina nos OpenSSH que acham
/// a privada ao lado sozinhos. `ssh-keygen` troca o `gpg.ssh.program` do dono (1Password e afins),
/// que assinaria com outra chave. Tag não assina (o `tag.gpgsign` do dono
/// pediria a chave em todo `git tag`).
fn render_signing(profile: &AccountProfile, dir: &Path) -> String {
    match profile.git_access {
        GitAccess::Ssh => {
            let key = dir.join("ssh").join(SSH_KEY);
            format!(
                "\tsigningkey = {}\n\
                 [gpg]\n\tformat = ssh\n\
                 [gpg \"ssh\"]\n\tprogram = ssh-keygen\n\
                 [commit]\n\tgpgsign = true\n\
                 [tag]\n\tgpgsign = false\n",
                quoted(&key.to_string_lossy())
            )
        }
        GitAccess::HttpsGh => "\tsigningkey =\n\
             [commit]\n\tgpgsign = false\n\
             [tag]\n\tgpgsign = false\n"
            .to_string(),
    }
}

/// Argumento do `ssh_config` entre aspas.
fn ssh_quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('"', ""))
}

/// O `ssh_config` do perfil (só com acesso por SSH): a chave do perfil no
/// `github.com`, sem agente e sem as outras chaves; o resto dos hosts segue o
/// `~/.ssh/config` do dono. O `Include` vai num `Host * !github.com`: solto,
/// valeria só para o `Host` de cima; num `Host *`, somaria ao `github.com` o
/// `IdentityFile` do dono, e uma chave do perfil recusada cairia na pessoal.
pub fn render_ssh_config(home: &Path, dir: &Path) -> String {
    let key = dir.join("ssh").join(SSH_KEY);
    format!(
        "# Gerado pelo TYBA. Mudanças aqui se perdem.\n\
         Host github.com\n\
         \tIdentityFile {}\n\
         \tIdentitiesOnly yes\n\
         \tIdentityAgent none\n\
         \n\
         Host * !github.com\n\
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
    let pathext = cfg!(windows)
        .then(|| std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into()));
    super::accounts::find_in_path(
        crate::forge::github::CLI,
        &crate::shell_path::agent_path(),
        pathext.as_deref(),
    )
}

/// Cria a pasta do perfil (0700) e regrava os arquivos gerados.
pub fn write_files(profile: &AccountProfile, home: &Path) -> std::io::Result<PathBuf> {
    let dir = profile.dir(home);
    let root = super::profiles_root(home);
    // `~/.tyba` pode ainda não existir; ela não é nossa para trocar o modo.
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)?;
    }
    private_dir(&root)?;
    private_dir(&dir)?;
    for sub in ["claude", "codex", "gh", "ssh"] {
        private_dir(&dir.join(sub))?;
    }
    let gh = gh_binary()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::forge::github::CLI.to_string());
    let body = render_gitconfig(profile, home, &dir, &gh);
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

/// A pasta do perfil pronta para uso (consulta, login, logout) **sem**
/// regravar o que já existe: um `git config --global` feito no pane fica até
/// o perfil ser salvo de novo. Só gera os arquivos que faltam.
///
/// Exceção: o arquivo gerado por uma versão anterior (sem [`VERSION_MARK`])
/// é regravado uma vez; senão os commits do perfil seguiriam com a
/// assinatura e a identidade do dono até alguém salvar o perfil. O antigo
/// fica guardado em `gitconfig.perfil-<timestamp>` (0600).
pub fn ensure_files(profile: &AccountProfile, home: &Path) -> std::io::Result<PathBuf> {
    let dir = profile.dir(home);
    let file = dir.join(GITCONFIG);
    if file.is_file() {
        let Some(old) = outdated(&file) else {
            return Ok(dir);
        };
        let aside = super::shared::aside_path(&dir, GITCONFIG);
        let name = aside.file_name().unwrap_or_default().to_string_lossy();
        crate::session::write_private(&dir, &name, &old)?;
    }
    write_files(profile, home)
}

/// O texto de um `gitconfig` gerado pelo TYBA numa versão anterior.
fn outdated(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let generated = text.starts_with("# Gerado pelo TYBA");
    let current = text.lines().nth(1) == Some(VERSION_MARK);
    (generated && !current).then_some(text)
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
        let status = crate::ssh::command::keygen_command()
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

    fn render(access: GitAccess) -> String {
        render_gitconfig(
            &profile(access),
            Path::new("/home/fixture"),
            Path::new("/home/fixture/.tyba/profiles/acme"),
            "/opt/bin/gh",
        )
    }

    fn at(body: &str, needle: &str) -> usize {
        body.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} ausente em {body}"))
    }

    #[test]
    fn include_comes_before_the_overrides_and_after_the_urls() {
        let body = render(GitAccess::HttpsGh);
        let include = at(&body, "[include]");
        // Sempre os dois: o git ignora include de arquivo ausente (C9).
        assert!(body.contains("\tpath = \"/home/fixture/.gitconfig\"\n"));
        assert!(body.contains("\tpath = \"/home/fixture/.config/git/config\"\n"));
        assert!(include < at(&body, "[user]"));
        assert!(include < at(&body, "[credential]"));
        assert!(at(&body, "[url ") < include);
        assert!(body.starts_with("# Gerado pelo TYBA"));
    }

    #[test]
    fn empty_helper_resets_the_inherited_list() {
        for access in [GitAccess::HttpsGh, GitAccess::Ssh] {
            let body = render(access);
            assert!(body.contains("[credential]\n\thelper =\n"), "{body}");
        }
        let https = render(GitAccess::HttpsGh);
        let reset = at(&https, "[credential \"https://github.com\"]\n\thelper =\n");
        assert!(
            reset < at(&https, "helper = \"!'/opt/bin/gh' auth git-credential\""),
            "{https}"
        );
    }

    #[test]
    fn urls_follow_the_access_and_sshcommand_only_with_ssh() {
        let https = render(GitAccess::HttpsGh);
        assert!(https.contains("[url \"https://github.com/\"]\n\tinsteadOf = https://github.com/"));
        assert!(https.contains("insteadOf = git@github.com:"));
        assert!(https.contains("insteadOf = ssh://git@github.com/"));
        assert!(!https.contains("sshCommand"));
        let ssh = render(GitAccess::Ssh);
        assert!(ssh.contains("[url \"git@github.com:\"]\n\tinsteadOf = https://github.com/"));
        assert!(!ssh.contains("[url \"https://github.com/\"]"));
        assert!(!ssh.contains("auth git-credential"));
        assert!(
            ssh.contains("sshCommand = \"ssh -F '/home/fixture/.tyba/profiles/acme/ssh_config'\"")
        );
    }

    /// O git lê o arquivo gerado como o esperado: identidade, helper zerado e
    /// a troca de URL.
    /// C9 do gate: consultar não regrava o `gitconfig` que o dono mexeu.
    #[test]
    fn ensure_files_keeps_what_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let p = profile(GitAccess::HttpsGh);
        let dir = ensure_files(&p, home).unwrap();
        assert!(dir.join(GITCONFIG).is_file());
        std::fs::write(dir.join(GITCONFIG), "# do dono\n").unwrap();
        ensure_files(&p, home).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(GITCONFIG)).unwrap(),
            "# do dono\n"
        );
        // Salvar o perfil regrava.
        write_files(&p, home).unwrap();
        assert!(std::fs::read_to_string(dir.join(GITCONFIG))
            .unwrap()
            .starts_with("# Gerado pelo TYBA"));
    }

    #[test]
    fn git_reads_the_generated_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = profile(GitAccess::HttpsGh);
        p.git_name = Some("Nome \"com\" aspas".into());
        let file = tmp.path().join("gitconfig");
        std::fs::write(
            &file,
            render_gitconfig(&p, tmp.path(), tmp.path(), "/opt/my gh/gh"),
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
            "https://github.com/\ngit@github.com:\nssh://git@github.com/\n"
        );
    }

    /// Repo sintético com o `.gitconfig` do dono reescrevendo o GitHub para a
    /// outra via, e o `gitconfig` do perfil no `GIT_CONFIG_GLOBAL`: devolve as
    /// URLs de fetch e push do `origin`.
    fn remote_urls(access: GitAccess, owner_rewrite: &str, remote: &str) -> (String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join(".gitconfig"), owner_rewrite).unwrap();
        let dir = home.join(".tyba/profiles/acme");
        std::fs::create_dir_all(&dir).unwrap();
        let global = dir.join(GITCONFIG);
        std::fs::write(
            &global,
            render_gitconfig(&profile(access), &home, &dir, "/opt/bin/gh"),
        )
        .unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_CONFIG_COUNT")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", remote]);
        (
            git(&["ls-remote", "--get-url", "origin"]),
            git(&["remote", "get-url", "--push", "origin"]),
        )
    }

    /// C1 do gate: o `insteadOf` do dono (https para ssh) não vence o perfil
    /// https; fetch e push saem por https.
    #[test]
    fn owner_insteadof_does_not_beat_the_https_profile() {
        let owner = "[url \"git@github.com:\"]\n\tinsteadOf = https://github.com/\n\tpushInsteadOf = https://github.com/\n";
        for remote in [
            "https://github.com/acme/app.git",
            "git@github.com:acme/app.git",
        ] {
            let (fetch, push) = remote_urls(GitAccess::HttpsGh, owner, remote);
            assert_eq!(fetch, "https://github.com/acme/app.git", "{remote}");
            assert_eq!(push, "https://github.com/acme/app.git", "{remote}");
        }
    }

    /// C8 do gate: no modo SSH, remote https do GitHub vai pela chave do
    /// perfil, mesmo com o dono reescrevendo ssh para https.
    #[test]
    fn ssh_profile_turns_https_remotes_into_ssh() {
        let owner = "[url \"https://github.com/\"]\n\tinsteadOf = git@github.com:\n";
        for remote in [
            "https://github.com/acme/app.git",
            "git@github.com:acme/app.git",
        ] {
            let (fetch, push) = remote_urls(GitAccess::Ssh, owner, remote);
            assert_eq!(fetch, "git@github.com:acme/app.git", "{remote}");
            assert_eq!(push, "git@github.com:acme/app.git", "{remote}");
        }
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
        let mut body = render(GitAccess::HttpsGh);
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

    /// O `.gitconfig` sintético do dono, com a assinatura pessoal ligada.
    const OWNER_SIGNING: &str =
        "[user]\n\tname = Dono\n\tsigningkey = /home/dono/.ssh/pessoal.pub\n\
        [gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = /opt/fake-signer\n\
        [commit]\n\tgpgsign = true\n[tag]\n\tgpgsign = true\n";

    /// Pasta com o `.gitconfig` do dono e o `gitconfig` do perfil; devolve
    /// `(tmp, home, dir, gitconfig do perfil)`.
    fn signing_fixture(access: GitAccess) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = home.join(".tyba/profiles/acme");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(home.join(".gitconfig"), OWNER_SIGNING).unwrap();
        let global = dir.join(GITCONFIG);
        std::fs::write(
            &global,
            render_gitconfig(&profile(access), &home, &dir, "/opt/bin/gh"),
        )
        .unwrap();
        (tmp, home, dir, global)
    }

    fn resolved(global: &Path, key: &str) -> String {
        let out = std::process::Command::new("git")
            .args(["config", "--file"])
            .arg(global)
            .args(["--includes", "--get", key])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// A assinatura do dono não chega ao perfil https: tudo desligado e sem
    /// chave, mesmo com o include trazendo a do dono.
    #[test]
    fn https_profile_turns_the_owner_signing_off() {
        let (_tmp, _, _, global) = signing_fixture(GitAccess::HttpsGh);
        assert_eq!(resolved(&global, "commit.gpgsign"), "false");
        assert_eq!(resolved(&global, "tag.gpgsign"), "false");
        assert_eq!(resolved(&global, "user.signingkey"), "");
        assert_eq!(resolved(&global, "user.name"), "Fixture Dev");
    }

    /// Com Chave SSH, assina com a chave do perfil, pelo `ssh-keygen`.
    #[test]
    fn ssh_profile_signs_with_its_own_key() {
        let (_tmp, _, dir, global) = signing_fixture(GitAccess::Ssh);
        assert_eq!(resolved(&global, "commit.gpgsign"), "true");
        assert_eq!(resolved(&global, "tag.gpgsign"), "false");
        assert_eq!(resolved(&global, "gpg.format"), "ssh");
        assert_eq!(resolved(&global, "gpg.ssh.program"), "ssh-keygen");
        assert_eq!(
            resolved(&global, "user.signingkey"),
            dir.join("ssh").join(SSH_KEY).to_string_lossy()
        );
    }

    /// Commit de verdade num repo sintético: o perfil https não assina (sem
    /// `gpgsig`), embora o dono tenha `commit.gpgsign` com um assinador falso
    /// que falharia o commit se fosse chamado.
    #[test]
    fn https_profile_commit_is_not_signed() {
        let (tmp, home, _, global) = signing_fixture(GitAccess::HttpsGh);
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_CONFIG_COUNT")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "t"]);
        let head = git(&["cat-file", "-p", "HEAD"]);
        assert!(!head.contains("gpgsig"), "{head}");
        assert!(head.contains("author Fixture Dev <dev@example.invalid>"));
    }

    /// Commit de verdade com Chave SSH: assinado (o assinador falso do dono
    /// falharia o commit), sem ssh-agent, e a assinatura confere com a chave
    /// pública do perfil.
    #[test]
    fn ssh_profile_commit_is_signed_by_the_profile_key() {
        let (tmp, home, dir, global) = signing_fixture(GitAccess::Ssh);
        let key = dir.join("ssh").join(SSH_KEY);
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        let Ok(made) = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "fixture", "-f"])
            .arg(&key)
            .status()
        else {
            return; // sem `ssh-keygen` na máquina
        };
        assert!(made.success());
        let public =
            std::fs::read_to_string(dir.join("ssh").join(format!("{SSH_KEY}.pub"))).unwrap();
        let signers = tmp.path().join("allowed_signers");
        std::fs::write(&signers, format!("dev@example.invalid {public}")).unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("SSH_AUTH_SOCK")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "t"]);
        assert!(git(&["cat-file", "-p", "HEAD"]).contains("gpgsig"));
        git(&[
            "-c",
            &format!("gpg.ssh.allowedSignersFile={}", signers.display()),
            "verify-commit",
            "HEAD",
        ]);
    }

    /// Perfil gerado por versão anterior: o `ensure_files` regrava uma vez e
    /// guarda o antigo (0600); o atual não é regravado.
    #[test]
    fn ensure_files_upgrades_an_old_file_and_keeps_it() {
        let tmp = tempfile::tempdir().unwrap();
        let p = profile(GitAccess::HttpsGh);
        let dir = write_files(&p, tmp.path()).unwrap();
        // Versão anterior, já com `gpgsign`: o marcador decide, não a chave.
        let old = "# Gerado pelo TYBA para o perfil \"Acme\".\n[commit]\n\tgpgsign = false\n";
        std::fs::write(dir.join(GITCONFIG), old).unwrap();
        ensure_files(&p, tmp.path()).unwrap();
        let text = std::fs::read_to_string(dir.join(GITCONFIG)).unwrap();
        assert_eq!(text.lines().nth(1), Some(VERSION_MARK), "{text}");
        let asides: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("gitconfig.perfil-")
            })
            .collect();
        assert_eq!(asides.len(), 1);
        assert_eq!(std::fs::read_to_string(&asides[0]).unwrap(), old);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&asides[0]).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Atual: fica como está, sem nova cópia.
        let current = text.replace("[credential]", "# mexido\n[credential]");
        std::fs::write(dir.join(GITCONFIG), &current).unwrap();
        ensure_files(&p, tmp.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(GITCONFIG)).unwrap(),
            current
        );
    }

    /// Commit real com o `gitconfig` do perfil, sob um `.gitconfig` do dono
    /// dado; devolve o `git cat-file -p HEAD`, ou o stderr se o commit falhou.
    fn commit_with(p: &AccountProfile, owner: &str) -> Result<String, String> {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = home.join(".tyba/profiles/acme");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(home.join(".gitconfig"), owner).unwrap();
        let global = dir.join(GITCONFIG);
        std::fs::write(&global, render_gitconfig(p, &home, &dir, "/opt/bin/gh")).unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &global)
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_AUTHOR_NAME")
                .env_remove("GIT_AUTHOR_EMAIL")
                .env_remove("GIT_COMMITTER_NAME")
                .env_remove("GIT_COMMITTER_EMAIL")
                .env_remove("EMAIL")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        let out = git(&["commit", "-q", "--allow-empty", "-m", "t"]);
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        Ok(String::from_utf8_lossy(&git(&["cat-file", "-p", "HEAD"]).stdout).into_owned())
    }

    /// O `[author]`/`[committer]` do dono não vencem a identidade do perfil.
    #[test]
    fn owner_author_does_not_beat_the_profile_identity() {
        let owner = "[user]\n\tname = Dono\n\temail = dono@example.invalid\n\
            [author]\n\tname = Autor Falso\n\temail = autor@example.invalid\n\
            [committer]\n\tname = Committer Falso\n\temail = committer@example.invalid\n";
        let head = commit_with(&profile(GitAccess::HttpsGh), owner).unwrap();
        assert!(
            head.contains("\nauthor Fixture Dev <dev@example.invalid>"),
            "{head}"
        );
        assert!(
            head.contains("\ncommitter Fixture Dev <dev@example.invalid>"),
            "{head}"
        );
        assert!(!head.contains("Falso") && !head.contains("Dono"), "{head}");
    }

    /// Sem identidade no perfil (ou só metade), o git recusa o commit em vez
    /// de usar a do dono.
    #[test]
    fn profile_without_identity_cannot_commit() {
        let owner = "[user]\n\tname = Dono\n\temail = dono@example.invalid\n\
            [author]\n\tname = Autor Falso\n\temail = autor@example.invalid\n";
        let mut p = profile(GitAccess::HttpsGh);
        p.git_name = None;
        p.git_email = None;
        let err = commit_with(&p, owner).unwrap_err();
        assert!(err.contains("empty ident"), "{err}");
        p.git_name = Some("Só Nome".into());
        assert!(commit_with(&p, owner).is_err());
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
        assert!(
            host < at(
                &body,
                "Host * !github.com\n\tInclude \"/home/fixture/.ssh/config\""
            )
        );
    }

    /// S4/C5 do gate: o `IdentityFile` do `~/.ssh/config` do dono não soma ao
    /// `github.com` do perfil (a chave recusada cairia na pessoal), e continua
    /// valendo para os outros hosts. Medido pelo `ssh -G`, sem rede.
    #[test]
    fn owner_identity_does_not_reach_github() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let personal = ssh_dir.join("pessoal");
        std::fs::write(
            ssh_dir.join("config"),
            format!(
                "Host *\n\tIdentityFile {}\n\tUser fixture\n",
                personal.display()
            ),
        )
        .unwrap();
        let dir = home.join(".tyba/profiles/acme");
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join(SSH_CONFIG);
        std::fs::write(&config, render_ssh_config(&home, &dir)).unwrap();
        let resolved = |host: &str| -> Option<String> {
            // O construtor do TYBA (regra 26); o HOME sintético vem por cima.
            let out = crate::ssh::command::std_command()
                .arg("-G")
                .arg("-F")
                .arg(&config)
                .arg(host)
                .env("HOME", &home)
                .output()
                .ok()?;
            assert!(out.status.success(), "ssh -G {host}: {out:?}");
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let Some(github) = resolved("github.com") else {
            return; // sem `ssh` na máquina
        };
        let identities: Vec<&str> = github
            .lines()
            .filter_map(|l| l.strip_prefix("identityfile "))
            .collect();
        let key = dir.join("ssh").join(SSH_KEY);
        assert_eq!(identities, vec![key.to_str().unwrap()], "{github}");
        assert!(github.lines().any(|l| l == "identitiesonly yes"));
        let other = resolved("example.invalid").unwrap();
        assert!(
            other
                .lines()
                .any(|l| l == format!("identityfile {}", personal.display())),
            "{other}"
        );
    }
}
