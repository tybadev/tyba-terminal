//! O pedido de uma sessão nova no daemon de um host SSH (R2, bloco 3b).
//!
//! Tudo aqui é montado do lado do servidor: o env local (com o
//! `TYBA_PANE_TOKEN`, o `TYBA_BIN` e os tokens do shell do dono) nunca entra
//! (decisão 9). O env sai de uma allowlist fixa mais o passwd remoto, e passa
//! pelo `core.hooksPath` do guarda-corpo: sem `pre-push`, não há sessão
//! (decisão 10).
//!
//! Sem nonce: o nonce da sessão SSH integrada autentica só o marco de login do
//! Cano e o de controle do tmux, e nenhum dos dois existe aqui (o PTY é do
//! daemon). Os marcos OSC 133/7 do rc são os mesmos da sessão SSH integrada.

use crate::daemon::client::RemoteSpawn;
use crate::session::SessionId;
use crate::ssh::remote_rc::{daemon_command, RemoteShell};

/// O PATH da sessão antes de o perfil de login completá-lo.
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// A conta de lá, como o `_remote ensure` a relata (3b-1). Dado do
/// servidor: conferida de novo em [`remote_spawn`].
pub use super::hello_list::RemoteAccount as RemotePasswd;

/// Por que a sessão não nasce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnRefused {
    /// O passwd que o servidor mandou está fora do formato (qual campo).
    Passwd(&'static str),
    /// Não deu para pôr o `core.hooksPath` do guarda-corpo no env (inclui o
    /// `hooks_home` fora do formato).
    Hooks,
}

/// O `RemoteSpawn` de uma sessão nova: login no shell do passwd remoto, na
/// `$HOME` de lá, com o rc integrado quando o shell é bash ou zsh.
///
/// `hooks_home` é o `$HOME` remoto em que o `locate_hooks`/`install_hooks`
/// conferiram a pasta `hooks-<id>` em `Ready` — e não o `home` do passwd,
/// que pode ser outro (`$HOME` da sessão ssh ≠ `pw_dir`). O `core.hooksPath`
/// é montado a partir dele: apontar para uma pasta que não existe faz o git
/// não rodar hook nenhum, e o push para main passa. Condição para o chamador
/// (3b-3): passar exatamente o `$HOME` da instalação conferida.
pub fn remote_spawn(
    passwd: &RemotePasswd,
    hooks_home: &str,
    id: SessionId,
    prompt_mode: bool,
) -> Result<RemoteSpawn, SpawnRefused> {
    spawn_with(
        passwd,
        hooks_home,
        id,
        prompt_mode,
        crate::remote::hooks::with_remote_hooks,
    )
}

fn spawn_with(
    passwd: &RemotePasswd,
    hooks_home: &str,
    id: SessionId,
    prompt_mode: bool,
    hooks: impl FnOnce(Vec<(String, String)>, &str) -> Option<Vec<(String, String)>>,
) -> Result<RemoteSpawn, SpawnRefused> {
    check(passwd)?;
    if !absolute_clean(hooks_home) {
        return Err(SpawnRefused::Hooks);
    }
    let base = [
        ("HOME", passwd.home.as_str()),
        ("USER", passwd.user.as_str()),
        ("LOGNAME", passwd.user.as_str()),
        ("SHELL", passwd.shell.as_str()),
        ("PATH", PATH),
        // Os mesmos do `prepare_env` local: o xterm.js do outro lado é o mesmo.
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("LANG", "C.UTF-8"),
        ("TYBA", "1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .chain([("TYBA_SESSION_ID".to_string(), id.to_string())])
    .collect();
    let env = hooks(base, hooks_home).ok_or(SpawnRefused::Hooks)?;
    // Qual `GIT_CONFIG_VALUE_<n>` é o `core.hooksPath` que acabou de entrar.
    let slot = env
        .iter()
        .find_map(|(k, v)| {
            (v == "core.hooksPath")
                .then(|| k.strip_prefix("GIT_CONFIG_KEY_"))
                .flatten()
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .ok_or(SpawnRefused::Hooks)?
        .to_string();
    // A pasta de hooks foi conferida no `connect` do link, não agora: um link
    // reusado depois de outro TYBA remover a pasta, ou um `$HOME` de login
    // diferente do conferido, deixaria o `core.hooksPath` numa pasta que não
    // existe — e aí o git não roda hook e o push para main passa (#516). Lá
    // mesmo, antes do shell, a sessão confere o `pre-push` e não abre sem ele
    // (gate do 3b-3). O caminho vai pelo env, nunca interpolado no script.
    let script = format!(
        "[ -f \"$GIT_CONFIG_VALUE_{slot}/pre-push\" ] || {{ \
         echo 'tyba: o guarda-corpo (pre-push) do TYBA não está neste servidor; a sessão não abre.' >&2; \
         exit 1; }}; {}",
        daemon_command(&RemoteShell::from_path(&passwd.shell), prompt_mode)
    );
    Ok(RemoteSpawn {
        argv: vec!["/bin/sh".into(), "-c".into(), script],
        env,
        cwd: Some(passwd.home.clone()),
        // O nome da aba é de quem cria a sessão (`create_remote_session`).
        label: None,
    })
}

/// Recusa o passwd que não dá para pôr no env nem num caminho com segurança.
fn check(passwd: &RemotePasswd) -> Result<(), SpawnRefused> {
    if !clean(&passwd.user) {
        return Err(SpawnRefused::Passwd("user"));
    }
    if !absolute_clean(&passwd.home) {
        return Err(SpawnRefused::Passwd("home"));
    }
    if !absolute_clean(&passwd.shell) {
        return Err(SpawnRefused::Passwd("shell"));
    }
    Ok(())
}

fn clean(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
}

fn absolute_clean(s: &str) -> bool {
    clean(s) && s.starts_with('/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn passwd() -> RemotePasswd {
        RemotePasswd {
            user: "dev".into(),
            home: "/home/dev".into(),
            shell: "/bin/bash".into(),
        }
    }

    /// De propósito diferente do `home` do passwd: o hooksPath sai daqui.
    const HOOKS_HOME: &str = "/srv/dev";

    fn id() -> SessionId {
        uuid::Uuid::parse_str("7f3a91c2-0000-4000-8000-000000000001").unwrap()
    }

    fn get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn env_e_so_a_allowlist_mais_o_guarda_corpo() {
        let spawn = remote_spawn(&passwd(), HOOKS_HOME, id(), true).unwrap();
        let keys: BTreeSet<&str> = spawn.env.iter().map(|(k, _)| k.as_str()).collect();
        let expected: BTreeSet<&str> = [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "PATH",
            "TERM",
            "COLORTERM",
            "LANG",
            "TYBA",
            "TYBA_SESSION_ID",
            // O que o `with_remote_hooks` acrescenta.
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            crate::agent::git_hooks::BASE_ENV,
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);

        let env = &spawn.env;
        assert_eq!(get(env, "HOME"), Some("/home/dev"));
        assert_eq!(get(env, "USER"), Some("dev"));
        assert_eq!(get(env, "LOGNAME"), Some("dev"));
        assert_eq!(get(env, "SHELL"), Some("/bin/bash"));
        assert_eq!(get(env, "PATH"), Some("/usr/local/bin:/usr/bin:/bin"));
        assert_eq!(get(env, "TERM"), Some("xterm-256color"));
        assert_eq!(get(env, "COLORTERM"), Some("truecolor"));
        assert_eq!(get(env, "LANG"), Some("C.UTF-8"));
        assert_eq!(get(env, "TYBA"), Some("1"));
        assert_eq!(get(env, "TYBA_SESSION_ID"), Some(id().to_string().as_str()));
        assert_eq!(get(env, "GIT_CONFIG_KEY_0"), Some("core.hooksPath"));
        let hooks = format!(
            "/srv/dev/{}",
            crate::remote::hooks::HookSet::current().path()
        );
        assert_eq!(get(env, "GIT_CONFIG_VALUE_0"), Some(hooks.as_str()));
        assert_eq!(spawn.cwd.as_deref(), Some("/home/dev"));
    }

    /// O env do processo do app nunca vaza: nem uma variável marcada posta
    /// nele, nem as do contrato local do pane.
    #[test]
    fn env_local_nunca_vai_ao_servidor() {
        std::env::set_var("TYBA_SPAWN_TESTE_VAZAMENTO", "valor-sintetico");
        let spawn = remote_spawn(&passwd(), HOOKS_HOME, id(), false).unwrap();
        for (k, v) in &spawn.env {
            assert!(
                !matches!(
                    k.as_str(),
                    "TYBA_PANE_TOKEN"
                        | "TYBA_PANE"
                        | "TYBA_SESSION"
                        | "TYBA_BIN"
                        | "TYBA_REAL_CLAUDE"
                        | "TYBA_WRAPPER_DIR"
                        | "TYBA_SPAWN_TESTE_VAZAMENTO"
                ),
                "{k} não pode ir ao servidor"
            );
            assert!(!v.contains("valor-sintetico"));
        }
        assert!(spawn.argv.iter().all(|a| !a.contains("valor-sintetico")));
    }

    #[test]
    fn passwd_hostil_e_recusado() {
        type Mexe = fn(&mut RemotePasswd);
        let casos: [(Mexe, &str); 9] = [
            (|p| p.user = String::new(), "user"),
            (|p| p.user = "dev\nPATH=/tmp".into(), "user"),
            (|p| p.user = "dev\0".into(), "user"),
            (|p| p.home = "home/dev".into(), "home"),
            (|p| p.home = "/home/dev\0/x".into(), "home"),
            (|p| p.home = "/home/\x1b]0;x\x07".into(), "home"),
            (|p| p.shell = "bash".into(), "shell"),
            (|p| p.shell = "/bin/bash\n".into(), "shell"),
            (|p| p.shell = String::new(), "shell"),
        ];
        for (mexe, campo) in casos {
            let mut p = passwd();
            mexe(&mut p);
            assert_eq!(
                remote_spawn(&p, HOOKS_HOME, id(), true).err(),
                Some(SpawnRefused::Passwd(campo)),
                "{campo}"
            );
        }
    }

    #[test]
    fn hooks_home_fora_do_formato_e_recusado() {
        for bad in ["", "srv/dev", "/srv/dev\0", "/srv/\ndev"] {
            assert_eq!(
                remote_spawn(&passwd(), bad, id(), true).err(),
                Some(SpawnRefused::Hooks),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn sem_guarda_corpo_nao_ha_sessao() {
        let refused = spawn_with(&passwd(), HOOKS_HOME, id(), true, |_, _| None).err();
        assert_eq!(refused, Some(SpawnRefused::Hooks));
    }

    #[test]
    fn argv_e_o_script_do_daemon_por_sh_c() {
        let argv = |shell: &str, prompt: bool| {
            let p = RemotePasswd {
                shell: shell.into(),
                ..passwd()
            };
            let argv = remote_spawn(&p, HOOKS_HOME, id(), prompt).unwrap().argv;
            assert_eq!(argv.len(), 3);
            assert_eq!(argv[..2], ["/bin/sh", "-c"]);
            argv[2].clone()
        };

        let bash = argv("/bin/bash", true);
        // O shell sobe pelo caminho do passwd (`$SHELL`), não pelo nome.
        assert!(bash.contains("\"$SHELL\" --rcfile") && bash.contains("TYBA_PROMPT_MODE=1"));
        let zsh = argv("/usr/bin/zsh", false);
        assert!(zsh.contains("\"$SHELL\" -l -i") && !zsh.contains("TYBA_PROMPT_MODE"));
        for script in [&bash, &zsh] {
            assert!(script.ends_with("exec \"${SHELL:-/bin/sh}\" -l"));
            assert!(!script.contains("tmux") && !script.contains("tyba-ssh-login="));
        }
        let fish = argv("/usr/bin/fish", true);
        assert!(fish.ends_with("}; exec \"${SHELL:-/bin/sh}\" -l"), "{fish}");
        // Antes de qualquer shell, o `pre-push` lá (gate do 3b-3).
        for script in [&bash, &zsh, &fish] {
            assert!(script.starts_with("[ -f \"$GIT_CONFIG_VALUE_0/pre-push\" ] || {"));
        }
    }
}
