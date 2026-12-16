//! O env que o perfil põe no spawn.
//!
//! - **set:** as pastas de config (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
//!   `GH_CONFIG_DIR`), o `gitconfig` do perfil (`GIT_CONFIG_GLOBAL`),
//!   `TYBA_PROFILE=<id>` e as variáveis do perfil.
//! - **unset:** os tokens que venceriam a pasta de config ([`UNSET`]), menos
//!   os que o próprio perfil define.
//!
//! O guarda-corpo (`GIT_CONFIG_COUNT`/`KEY_n`/`VALUE_n` com `core.hooksPath`)
//! é aplicado depois e não é tocado aqui: nenhum nome dele é aceito em `vars`.

use std::collections::HashMap;

use super::AccountProfile;

pub const PROFILE_VAR: &str = "TYBA_PROFILE";
/// Lista de nomes (por espaço) que o rc do TYBA reexporta no fim.
pub const RC_SET_VAR: &str = "TYBA_PROFILE_SET";
/// Lista de nomes que o rc do TYBA tira no fim.
pub const RC_UNSET_VAR: &str = "TYBA_PROFILE_UNSET";
/// Prefixo da cópia de cada valor, que o rc do usuário não conhece.
pub const RC_COPY_PREFIX: &str = "TYBA_PROFILE__";

/// As quatro que o perfil sempre define.
pub const SET_NAMES: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GH_CONFIG_DIR",
    "GIT_CONFIG_GLOBAL",
];

/// Herdadas do shell, passariam por cima da conta do perfil. As duas
/// últimas venceriam o `core.sshCommand` do `gitconfig` do perfil.
pub const UNSET: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "GIT_SSH_COMMAND",
    "GIT_SSH",
];

const RESERVED: &[&str] = &[
    "PATH",
    "HOME",
    "ZDOTDIR",
    // O shell lê estes como código ou como regra de parse: um valor do perfil
    // aqui rodaria no prompt (`PS1='$(…)'`, `PROMPT_COMMAND`), no início de
    // outro shell (`BASH_ENV`, `ENV`) ou mudaria como ele lê tudo (`IFS`,
    // `SHELLOPTS`). Vale no spawn e no gancho que segue o `cd`.
    "IFS",
    "PS0",
    "PS1",
    "PS2",
    "PS3",
    "PS4",
    "PROMPT_COMMAND",
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "BASHOPTS",
    "CDPATH",
    "FPATH",
    // Os mesmos vetores no zsh: o prompt (com `prompt_subst` roda `$(…)`),
    // o comando de `> arq`, o caminho de módulos e o array do `psvar`.
    "PROMPT",
    "PROMPT2",
    "PROMPT3",
    "PROMPT4",
    "RPROMPT",
    "RPROMPT2",
    "RPS1",
    "RPS2",
    "NULLCMD",
    "READNULLCMD",
    "MODULE_PATH",
    "MAILPATH",
    "PSVAR",
    "_",
];
/// Variáveis que o zsh ou o bash tratam como especiais: atribuir muda o
/// shell (o `TMOUT` o fecha sozinho, o `UID`/`USERNAME` do zsh tenta trocar de
/// usuário, o `BASH_XTRACEFD` manda o xtrace para outro lugar, o `HISTFILE`
/// grava o histórico noutro arquivo) ou é lixo (`SECONDS`, `RANDOM`). Nem o
/// perfil nem o gancho que segue o `cd` as tocam. O rc repete a lista no
/// `case` e, no zsh, ainda recusa todo parâmetro marcado `special`.
pub const SHELL_SPECIAL: &[&str] = &[
    "PROMPT_EOL_MARK",
    "SPROMPT",
    "POSTEDIT",
    "SECONDS",
    "COLUMNS",
    "LINES",
    "HISTSIZE",
    "SAVEHIST",
    "HISTFILE",
    "HISTCMD",
    "HISTCHARS",
    "HISTCONTROL",
    "HISTIGNORE",
    "HISTFILESIZE",
    "HISTTIMEFORMAT",
    "RANDOM",
    "SRANDOM",
    "SHLVL",
    "LINENO",
    "EPOCHREALTIME",
    "EPOCHSECONDS",
    "TMOUT",
    "KEYTIMEOUT",
    "OPTIND",
    "OPTARG",
    "REPLY",
    "UID",
    "EUID",
    "GID",
    "EGID",
    "USERNAME",
    "PPID",
    "PWD",
    "OLDPWD",
    "TTYIDLE",
    "ERRNO",
    "WORDCHARS",
    "ZSH_SUBSHELL",
    "ZBEEP",
    "TMPPREFIX",
    "BASH_XTRACEFD",
    "BASH_COMPAT",
    "BASH_LOADABLES_PATH",
    "BASH_COMMAND",
    "BASH_SUBSHELL",
    "BASHPID",
    "GLOBIGNORE",
    "EXECIGNORE",
    "INPUTRC",
    "IGNOREEOF",
    "TIMEFORMAT",
    "FUNCNEST",
    "PROMPT_DIRTRIM",
    "COMP_WORDBREAKS",
    "MAILCHECK",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_MESSAGES",
    "LC_NUMERIC",
    "LC_TIME",
    "TERM",
    "TERMINFO",
    "TERMCAP",
    "MANPATH",
    "FIGNORE",
    "ARGC",
    "ARGV",
    "KEYBOARD_HACK",
    "TRY_BLOCK_ERROR",
    "TRY_BLOCK_INTERRUPT",
    "WATCH",
    "LOGCHECK",
    "LISTMAX",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SCHEDULED_EVENTS",
    // Os especiais do zsh em minúsculas (a comparação aqui é sem caixa).
    "ALIASES",
    "BUILTINS",
    "COMMANDS",
    "DIRSTACK",
    "FUNCTIONS",
    "FUNCSTACK",
    "HISTORY",
    "HISTORYWORDS",
    "JOBDIRS",
    "JOBSTATES",
    "JOBTEXTS",
    "KEYMAPS",
    "MODULES",
    "NAMEDDIRS",
    "OPTIONS",
    "PARAMETERS",
    "PATCHARS",
    "PIPESTATUS",
    "RESWORDS",
    "STATUS",
    "USERDIRS",
    "USERGROUPS",
    "WIDGETS",
];

const RESERVED_PREFIXES: &[&str] = &["GIT_CONFIG", "TYBA", "LD_", "DYLD_", "__TYBA"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarNameProblem {
    Invalid,
    Reserved,
}

/// Nome de variável do perfil: válido como env (o mesmo teste das variáveis
/// do Orbit) e fora dos reservados, sem caixa (no Windows o env não tem).
/// A lista do Orbit não serve inteira: ela recusa `GIT_*` e `SSH_*`, e o
/// perfil pode querer o próprio `GIT_SSH_COMMAND`.
pub fn var_name_problem(name: &str) -> Option<VarNameProblem> {
    if crate::orbit::env::env_name_problem(name) == Some(crate::orbit::env::EnvNameProblem::Invalid)
    {
        return Some(VarNameProblem::Invalid);
    }
    let upper = name.to_ascii_uppercase();
    let reserved = RESERVED.contains(&upper.as_str())
        || SHELL_SPECIAL.contains(&upper.as_str())
        || SET_NAMES.contains(&upper.as_str())
        // Desligariam os hooks do claude, e com eles o guarda-corpo.
        || crate::agent::claude_cli::HOOK_DISABLING_ENV.contains(&upper.as_str())
        || RESERVED_PREFIXES.iter().any(|p| upper.starts_with(p));
    reserved.then_some(VarNameProblem::Reserved)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

/// O env do perfil. `base` é o env de onde o spawn parte: dele sai só a
/// `HOME`, para a pasta do perfil.
pub fn profile_env(profile: &AccountProfile, base: &dyn Fn(&str) -> Option<String>) -> ProfileEnv {
    let home = base("HOME")
        .map(std::path::PathBuf::from)
        .or_else(crate::session::cwd::home)
        .unwrap_or_default();
    let dir = profile.dir(&home);
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let mut set = vec![
        ("CLAUDE_CONFIG_DIR".to_string(), path("claude")),
        ("CODEX_HOME".to_string(), path("codex")),
        ("GH_CONFIG_DIR".to_string(), path("gh")),
        ("GIT_CONFIG_GLOBAL".to_string(), path("gitconfig")),
        (PROFILE_VAR.to_string(), profile.id.clone()),
    ];
    // Nome reservado já foi recusado na gravação; o filtro aqui é a segunda
    // linha, para um banco editado à mão não trocar o PATH do shell.
    set.extend(
        profile
            .vars
            .iter()
            .filter(|(name, _)| var_name_problem(name).is_none())
            .cloned(),
    );
    let unset = UNSET
        .iter()
        .filter(|name| !profile.vars.iter().any(|(n, _)| n == *name))
        .map(|s| s.to_string())
        .collect();
    ProfileEnv { set, unset }
}

/// O que o rc do TYBA precisa para reaplicar o perfil depois do rc do
/// usuário: as duas listas e uma cópia de cada valor. Só para shell com a
/// integração do TYBA (zsh e bash); sem ela ninguém limpa as cópias.
pub fn rc_env(env: &ProfileEnv) -> Vec<(String, String)> {
    let names = |it: &mut dyn Iterator<Item = &String>| {
        it.map(String::as_str).collect::<Vec<_>>().join(" ")
    };
    let mut out = vec![
        (
            RC_SET_VAR.to_string(),
            names(&mut env.set.iter().map(|(k, _)| k)),
        ),
        (RC_UNSET_VAR.to_string(), names(&mut env.unset.iter())),
    ];
    out.extend(
        env.set
            .iter()
            .map(|(k, v)| (format!("{RC_COPY_PREFIX}{k}"), v.clone())),
    );
    out
}

/// O perfil num env em mapa (o do agente aberto pelo TYBA).
pub fn apply_to_map(env: &mut HashMap<String, String>, profile: &ProfileEnv) {
    for name in &profile.unset {
        env.remove(name);
    }
    for (k, v) in &profile.set {
        env.insert(k.clone(), v.clone());
    }
}

/// O perfil no comando do PTY (o shell).
pub fn apply_to_cmd(cmd: &mut portable_pty::CommandBuilder, profile: &ProfileEnv) {
    for name in &profile.unset {
        cmd.env_remove(name);
    }
    for (k, v) in &profile.set {
        cmd.env(k, v);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{GitAccess, ProfileColor};
    use super::*;

    fn acme(vars: &[(&str, &str)]) -> AccountProfile {
        AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: ProfileColor::Green,
            folders: vec!["~/acme/*".into()],
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn base(key: &str) -> Option<String> {
        (key == "HOME").then(|| "/home/fixture".to_string())
    }

    fn get<'a>(env: &'a ProfileEnv, key: &str) -> Option<&'a str> {
        env.set
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn sets_the_config_dirs_and_unsets_the_tokens() {
        let env = profile_env(&acme(&[]), &base);
        let dir = "/home/fixture/.tyba/profiles/acme";
        assert_eq!(
            get(&env, "CLAUDE_CONFIG_DIR"),
            Some(format!("{dir}/claude").as_str())
        );
        assert_eq!(
            get(&env, "CODEX_HOME"),
            Some(format!("{dir}/codex").as_str())
        );
        assert_eq!(
            get(&env, "GH_CONFIG_DIR"),
            Some(format!("{dir}/gh").as_str())
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_GLOBAL"),
            Some(format!("{dir}/gitconfig").as_str())
        );
        assert_eq!(get(&env, "TYBA_PROFILE"), Some("acme"));
        let unset: Vec<&str> = env.unset.iter().map(String::as_str).collect();
        assert_eq!(unset, UNSET);
        // Nada do guarda-corpo.
        assert!(env
            .set
            .iter()
            .all(|(k, _)| !k.starts_with("GIT_CONFIG_COUNT")
                && !k.starts_with("GIT_CONFIG_KEY")
                && !k.starts_with("GIT_CONFIG_VALUE")));
    }

    #[test]
    fn vars_win_over_the_unset() {
        let env = profile_env(
            &acme(&[("GH_TOKEN", "fixture-gh"), ("AWS_PROFILE", "acme")]),
            &base,
        );
        assert_eq!(get(&env, "GH_TOKEN"), Some("fixture-gh"));
        assert_eq!(get(&env, "AWS_PROFILE"), Some("acme"));
        assert!(!env.unset.iter().any(|n| n == "GH_TOKEN"));
        assert!(env.unset.iter().any(|n| n == "GITHUB_TOKEN"));
    }

    #[test]
    fn reserved_names_are_refused() {
        for name in [
            "PATH",
            "path",
            "HOME",
            "ZDOTDIR",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_GLOBAL",
            "git_config_parameters",
            "TYBA",
            "TYBA_PROFILE",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "GH_CONFIG_DIR",
            "CLAUDE_CODE_SIMPLE",
            "claude_code_safe_mode",
            "IFS",
            "PS0",
            "PS1",
            "PS4",
            "PROMPT_COMMAND",
            "BASH_ENV",
            "ENV",
            "SHELLOPTS",
            "BASHOPTS",
            "CDPATH",
            "cdpath",
            "FPATH",
            "fpath",
            "prompt",
            "RPROMPT",
            "NULLCMD",
            "MODULE_PATH",
            "_",
            "__tyba_pbin",
        ] {
            assert_eq!(
                var_name_problem(name),
                Some(VarNameProblem::Reserved),
                "{name}"
            );
        }
        for ok in [
            "GH_TOKEN",
            "GIT_SSH_COMMAND",
            "AWS_PROFILE",
            "ANTHROPIC_API_KEY",
        ] {
            assert_eq!(var_name_problem(ok), None, "{ok}");
        }
        assert_eq!(var_name_problem("A-B"), Some(VarNameProblem::Invalid));
        // Banco editado à mão: o reservado não chega ao env.
        let env = profile_env(&acme(&[("PATH", "/tmp/evil")]), &base);
        assert!(get(&env, "PATH").is_none());
    }

    #[test]
    fn rc_env_carries_the_lists_and_a_copy_of_each_value() {
        let env = profile_env(&acme(&[("GH_TOKEN", "fixture-gh")]), &base);
        let rc = rc_env(&env);
        let find = |k: &str| rc.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let set = find(RC_SET_VAR).unwrap();
        assert!(set.split(' ').any(|n| n == "CLAUDE_CONFIG_DIR"));
        assert!(set.split(' ').any(|n| n == "GH_TOKEN"));
        let unset = find(RC_UNSET_VAR).unwrap();
        assert!(unset.split(' ').any(|n| n == "GITHUB_TOKEN"));
        assert!(!unset.split(' ').any(|n| n == "GH_TOKEN"));
        assert_eq!(
            find("TYBA_PROFILE__GH_TOKEN").as_deref(),
            Some("fixture-gh")
        );
    }

    #[test]
    fn apply_to_map_removes_and_sets() {
        let env = profile_env(&acme(&[]), &base);
        let mut map: HashMap<String, String> = [
            ("GH_TOKEN".to_string(), "fixture-inherited".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), "/errado".to_string()),
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        ]
        .into_iter()
        .collect();
        apply_to_map(&mut map, &env);
        assert!(!map.contains_key("GH_TOKEN"));
        assert_eq!(
            map["CLAUDE_CONFIG_DIR"],
            "/home/fixture/.tyba/profiles/acme/claude"
        );
        assert_eq!(map["GIT_CONFIG_COUNT"], "1");
    }

    /// Roda o shell com o env do perfil por cima de um env limpo (nada da
    /// máquina: HOME e ZDOTDIR sintéticos) e devolve o que ele imprimiu.
    #[cfg(unix)]
    fn shell_after_rc(shell: &str, login: bool) -> Option<String> {
        if std::process::Command::new(shell)
            .arg("--version")
            .output()
            .is_err()
        {
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        // Fixture sintética: o rc do "usuário" reexporta o que o perfil tirou.
        let user_rc = "export GH_TOKEN=fake\nexport CLAUDE_CONFIG_DIR=/errado\n";
        std::fs::write(home.join(".zshrc"), user_rc).unwrap();
        std::fs::write(home.join(".bashrc"), user_rc).unwrap();
        // O `.zlogin` roda depois do `.zshrc` no shell de login.
        std::fs::write(
            home.join(".zlogin"),
            "export GH_TOKEN=fake-login\nexport CLAUDE_CONFIG_DIR=/errado-login\n",
        )
        .unwrap();

        let fixture_home = |k: &str| (k == "HOME").then(|| home.to_string_lossy().into_owned());
        let penv = profile_env(&acme(&[]), &fixture_home);
        let mut cmd = std::process::Command::new(shell);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("TERM", "dumb");
        if shell == "zsh" {
            let zdot = tmp.path().join("zdot");
            crate::session::create_private_dir(&zdot).unwrap();
            crate::session::write_zsh_integration_in(&zdot).unwrap();
            if login {
                cmd.arg("-l");
            }
            cmd.arg("-i")
                .env("ZDOTDIR", &zdot)
                .env("TYBA_USER_ZDOTDIR", &home);
        } else {
            let rc = tmp.path().join("tyba-bash-rc.sh");
            std::fs::write(&rc, crate::session::TYBA_BASH_RC).unwrap();
            cmd.arg("--rcfile").arg(&rc).arg("-i");
        }
        // O env do spawn: o perfil já aplicado, como no `create_shell_session_as`.
        for (k, v) in penv.set.iter().cloned().chain(rc_env(&penv)) {
            cmd.env(k, v);
        }
        cmd.env("GH_TOKEN", "herdado")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = cmd.spawn().ok()?;
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(
                    b"echo \"<<GH=[${GH_TOKEN-}] CC=[$CLAUDE_CONFIG_DIR] P=[$TYBA_PROFILE] \
                      COPY=[${TYBA_PROFILE__CLAUDE_CONFIG_DIR-}] SET=[${TYBA_PROFILE_SET-}]>>\"\nexit\n",
                )
                .unwrap();
        }
        let out = child.wait_with_output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let start = text.find("<<")?;
        let end = text[start..].find(">>")?;
        Some(text[start + 2..start + end].to_string())
    }

    #[cfg(unix)]
    #[test]
    fn tyba_rc_reapplies_the_profile_after_the_user_rc() {
        for (shell, login) in [("zsh", false), ("zsh", true), ("bash", false)] {
            // Shell ausente na máquina pula; presente, a saída tem de vir.
            if std::process::Command::new(shell)
                .arg("--version")
                .output()
                .is_err()
            {
                continue;
            }
            let line = shell_after_rc(shell, login)
                .unwrap_or_else(|| panic!("{shell} (login: {login}): sem saída"));
            assert!(line.contains("GH=[]"), "{shell}: {line}");
            assert!(
                line.contains("CC=[") && line.contains("/.tyba/profiles/acme/claude]"),
                "{shell}: {line}"
            );
            assert!(line.contains("P=[acme]"), "{shell}: {line}");
            assert!(line.contains("COPY=[]"), "{shell}: {line}");
            assert!(line.contains("SET=[]"), "{shell}: {line}");
        }
    }

    /// O daemon (`tyba-ptyd`) recebe o env por `iter_full_env_as_str`: o que
    /// o perfil tirou não pode voltar por ali.
    #[test]
    fn apply_to_cmd_survives_the_daemon_env_copy() {
        let env = profile_env(&acme(&[]), &base);
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.env("GH_TOKEN", "fixture-inherited");
        cmd.env("CLAUDE_CONFIG_DIR", "/errado");
        apply_to_cmd(&mut cmd, &env);
        let full: HashMap<String, String> = cmd
            .iter_full_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert!(!full.contains_key("GH_TOKEN"));
        assert_eq!(
            full["CLAUDE_CONFIG_DIR"],
            "/home/fixture/.tyba/profiles/acme/claude"
        );
    }
}
