//! O pedido de uma sessão nova no daemon de um host SSH (R2, bloco 3b).
//!
//! Tudo aqui é montado do lado do servidor: o env local (com o
//! `TYBA_PANE_TOKEN`, o `TYBA_BIN` e os tokens do shell do dono) nunca entra
//! (decisão 9). O env sai de uma allowlist fixa mais o passwd remoto, e passa
//! pelo `core.hooksPath` do guarda-corpo: sem `pre-push`, não há sessão
//! (decisão 10). O `TYBA_BIN` e o `TYBA_WRAPPER_DIR` que a sessão leva são
//! os de lá (SSH fase 2, bloco 5), nunca os daqui.
//!
//! Sem nonce: o nonce da sessão SSH integrada autentica só o marco de login do
//! Cano e o de controle do tmux, e nenhum dos dois existe aqui (o PTY é do
//! daemon). Os marcos OSC 133/7 do rc são os mesmos da sessão SSH integrada.

use crate::daemon::client::RemoteSpawn;
use crate::session::SessionId;
use crate::ssh::remote_rc::{daemon_command, RemoteShell};

/// O PATH da sessão antes de o perfil de login completá-lo.
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// O shim do agente ligado na sessão remota (SSH fase 2). O rc integrado
/// (o mesmo do local) liga o shim pelo env: com `TYBA_BIN`, a função
/// `claude()`/`codex()` chama `"$TYBA_BIN" _jail`/`_codex`, e com
/// `TYBA_WRAPPER_DIR/claude` executável põe a pasta do agente na frente do
/// `PATH` (bloco 6: `tyba-ptyd _jail` e `_codex`). Desligado, a sessão leva
/// `TYBA_AGENT_SHIM=0` (a escotilha do rc): nem a função nem o prefixo do
/// `PATH`, e o `claude` digitado no servidor roda cru.
const AGENT_SHIM: bool = true;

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
    /// O binário ou o socket do daemon de lá fora do formato.
    Daemon,
}

/// O daemon de lá, como o link o conferiu.
#[derive(Debug, Clone, Copy)]
pub struct RemoteDaemon<'a> {
    /// O `tyba-ptyd` em `Ready` no `locate`, relativo ao `hooks_home`
    /// ([`super::link::Link::bin`]).
    pub bin: &'a str,
    /// O socket do daemon do link ([`super::link::Link::ensured`]).
    pub socket: &'a str,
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
///
/// Do mesmo `hooks_home` saem o `TYBA_BIN` (o `tyba-ptyd` conferido) e o
/// `TYBA_WRAPPER_DIR` (a pasta `agent-<id>`, conferida no `connect` com a de
/// hooks); o `TYBA_PTYD_SOCKET` é o socket do daemon do link (SSH fase 2,
/// bloco 5). Com o shim ligado ([`AGENT_SHIM`]), o rc põe o
/// `TYBA_WRAPPER_DIR` na frente do `PATH`; por isso um `hooks_home` com `:`
/// é recusado: viraria uma entrada relativa no `PATH`.
pub fn remote_spawn(
    passwd: &RemotePasswd,
    hooks_home: &str,
    daemon: RemoteDaemon<'_>,
    id: SessionId,
    prompt_mode: bool,
) -> Result<RemoteSpawn, SpawnRefused> {
    spawn_with(
        passwd,
        hooks_home,
        daemon,
        id,
        prompt_mode,
        crate::remote::hooks::with_remote_hooks,
    )
}

fn spawn_with(
    passwd: &RemotePasswd,
    hooks_home: &str,
    daemon: RemoteDaemon<'_>,
    id: SessionId,
    prompt_mode: bool,
    hooks: impl FnOnce(Vec<(String, String)>, &str) -> Option<Vec<(String, String)>>,
) -> Result<RemoteSpawn, SpawnRefused> {
    check(passwd)?;
    if !absolute_clean(hooks_home) || hooks_home.contains(':') {
        return Err(SpawnRefused::Hooks);
    }
    let agent = agent_env(hooks_home, daemon)?;
    let spawn = guarded_spawn(passwd, id, prompt_mode, agent, |base| {
        hooks(base, hooks_home)
    })?;
    // CLI remota (fatia 5): a sessão SSH nasce com o token, e o `tyba` de
    // lá pergunta ao TYBA que a mostra. O portão do tailnet usa o mesmo
    // `guarded_spawn` e põe o `relay` no `Spawn` que ele monta (fatia 7).
    Ok(RemoteSpawn {
        relay: true,
        ..spawn
    })
}

/// O spawn montado do lado de quem serve, sem nada de quem pede: o env
/// mínimo da decisão 9 (a allowlist, o passwd e `extra`), o `core.hooksPath`
/// do guarda-corpo posto por `hooks`, e o script que confere o `pre-push` na
/// pasta do env antes de abrir o shell de login (sem `pre-push`, não há
/// sessão; decisão 10). Do R2 (`extra` = o agente de lá) e do portão do
/// tailnet (T5, `extra` = o agente local e a pasta de hooks deste app).
pub(crate) fn guarded_spawn(
    passwd: &RemotePasswd,
    id: SessionId,
    prompt_mode: bool,
    extra: Vec<(String, String)>,
    hooks: impl FnOnce(Vec<(String, String)>) -> Option<Vec<(String, String)>>,
) -> Result<RemoteSpawn, SpawnRefused> {
    check(passwd)?;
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
    .chain(extra)
    .collect();
    let env = hooks(base).ok_or(SpawnRefused::Hooks)?;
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
        relay: false,
    })
}

/// `TYBA_BIN`, `TYBA_WRAPPER_DIR` e `TYBA_PTYD_SOCKET`, todos de lá; e,
/// com o shim desligado, `TYBA_AGENT_SHIM=0`.
fn agent_env(
    hooks_home: &str,
    daemon: RemoteDaemon<'_>,
) -> Result<Vec<(String, String)>, SpawnRefused> {
    let relative = clean(daemon.bin)
        && !daemon.bin.starts_with('/')
        && daemon.bin.split('/').all(|p| !matches!(p, "" | "." | ".."));
    if !relative || !absolute_clean(daemon.socket) {
        return Err(SpawnRefused::Daemon);
    }
    let home = hooks_home.trim_end_matches('/');
    let wrapper = crate::remote::hooks::remote_agent_dir(hooks_home)
        .filter(|dir| !dir.contains(':'))
        .ok_or(SpawnRefused::Hooks)?;
    Ok(agent_vars(
        &format!("{home}/{}", daemon.bin),
        &wrapper,
        daemon.socket,
    ))
}

/// As envs do agente com caminhos já conferidos: do R2 e do portão do
/// tailnet (T5, paridade com o R2), com o mesmo [`AGENT_SHIM`].
pub(crate) fn agent_vars(bin: &str, wrapper: &str, socket: &str) -> Vec<(String, String)> {
    let mut env = vec![
        ("TYBA_BIN".to_string(), bin.to_string()),
        ("TYBA_WRAPPER_DIR".to_string(), wrapper.to_string()),
        ("TYBA_PTYD_SOCKET".to_string(), socket.to_string()),
    ];
    if !AGENT_SHIM {
        env.push(("TYBA_AGENT_SHIM".to_string(), "0".to_string()));
    }
    env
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

    /// Binário e socket sintéticos, como o link os daria.
    const BIN: &str = ".tyba/remote-server/tyba-ptyd-9.9.9";
    const SOCKET: &str = "/run/user/1000/tyba/tyba-ptyd-v8-9.9.9.sock";

    fn daemon() -> RemoteDaemon<'static> {
        RemoteDaemon {
            bin: BIN,
            socket: SOCKET,
        }
    }

    fn get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn env_e_so_a_allowlist_mais_o_guarda_corpo() {
        let spawn = remote_spawn(&passwd(), HOOKS_HOME, daemon(), id(), true).unwrap();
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
            // O agente de lá (fase 2, bloco 5); o shim ligado (bloco 6)
            // não leva `TYBA_AGENT_SHIM`.
            "TYBA_BIN",
            "TYBA_WRAPPER_DIR",
            "TYBA_PTYD_SOCKET",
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

    /// Bloco 5 da fase 2: as três envs do agente, todas de lá e do mesmo
    /// `$HOME` conferido dos hooks (não o do passwd).
    #[test]
    fn a_sessao_leva_o_binario_a_pasta_do_agente_e_o_socket_de_la() {
        let env = remote_spawn(&passwd(), HOOKS_HOME, daemon(), id(), false)
            .unwrap()
            .env;
        assert_eq!(
            get(&env, "TYBA_BIN"),
            Some("/srv/dev/.tyba/remote-server/tyba-ptyd-9.9.9")
        );
        let agent = format!("/srv/dev/{}", crate::remote::hooks::HookSet::agent().path());
        assert!(agent.starts_with("/srv/dev/.tyba/remote-server/agent-"));
        assert_eq!(get(&env, "TYBA_WRAPPER_DIR"), Some(agent.as_str()));
        assert_eq!(get(&env, "TYBA_PTYD_SOCKET"), Some(SOCKET));
        // `$HOME` com barra no fim não dobra a barra.
        let env = remote_spawn(&passwd(), "/srv/dev/", daemon(), id(), false)
            .unwrap()
            .env;
        assert_eq!(get(&env, "TYBA_WRAPPER_DIR"), Some(agent.as_str()));
    }

    /// Bloco 6: o shim ligado. A sessão não leva a escotilha
    /// (`TYBA_AGENT_SHIM=0`); o `PATH` do env é o de sempre, e quem põe a
    /// pasta do agente na frente é o rc, depois da config do dono.
    #[test]
    fn o_shim_vai_ligado_sem_a_escotilha() {
        const { assert!(AGENT_SHIM, "o bloco 6 liga, junto com o `_jail`") };
        let env = remote_spawn(&passwd(), HOOKS_HOME, daemon(), id(), true)
            .unwrap()
            .env;
        assert_eq!(get(&env, "PATH"), Some(PATH));
        assert_eq!(get(&env, "TYBA_AGENT_SHIM"), None);
    }

    /// O rc integrado de verdade (bash), com o env da sessão: a função
    /// `claude` existe e o `PATH` começa pela pasta do agente. Com a
    /// escotilha (`TYBA_AGENT_SHIM=0`) posta à mão, nenhuma das duas.
    #[test]
    fn o_rc_liga_o_shim_e_poe_a_pasta_do_agente_no_path() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let home_s = home.path().to_str().unwrap().to_string();
        let exe = |p: &std::path::Path, body: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        exe(&home.path().join(BIN), "#!/bin/sh\nexit 0\n");
        let agent = crate::remote::hooks::HookSet::agent();
        for (name, body) in agent.files() {
            exe(&home.path().join(agent.path()).join(name), body);
        }
        let rc = home.path().join("rc.sh");
        std::fs::write(&rc, crate::session::TYBA_BASH_RC).unwrap();
        let env = remote_spawn(&passwd(), &home_s, daemon(), id(), false)
            .unwrap()
            .env;
        let script = format!(
            "source {}\necho \"PATH=$PATH\"\necho \"TYPE=$(type -t claude || echo nenhum)\"\n",
            rc.display()
        );
        // `None`: sem bash nesta máquina, o teste não tem o que provar.
        let run = |shim_off: bool| -> Option<String> {
            let mut cmd = std::process::Command::new("bash");
            cmd.args(["--norc", "--noprofile", "-i"])
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .env("HOME", home.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            if shim_off {
                cmd.env("TYBA_AGENT_SHIM", "0");
            }
            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => panic!("bash: {e}"),
            };
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(script.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let Some(text) = run(false) else {
            eprintln!("sem bash: teste pulado");
            return;
        };
        let wrapper = get(&env, "TYBA_WRAPPER_DIR").unwrap();
        assert!(text.contains(&format!("PATH={wrapper}:{PATH}\n")), "{text}");
        assert!(text.contains("TYPE=function\n"), "{text}");

        // O controle: a escotilha desliga as duas coisas.
        let text = run(true).expect("bash");
        assert!(text.contains(&format!("PATH={PATH}\n")), "{text}");
        assert!(text.contains("TYPE=nenhum\n"), "{text}");
    }

    /// Um `$HOME` com `:` viraria duas entradas no `PATH` (uma relativa)
    /// quando o rc pusesse a pasta do agente na frente: recusado.
    #[test]
    fn hooks_home_com_dois_pontos_e_recusado() {
        for bad in ["/srv/a:b", "/srv/dev:", "/:/x"] {
            assert_eq!(
                remote_spawn(&passwd(), bad, daemon(), id(), true).err(),
                Some(SpawnRefused::Hooks),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn daemon_fora_do_formato_e_recusado() {
        let casos = [
            ("/abs/tyba-ptyd", SOCKET),
            ("", SOCKET),
            ("../tyba-ptyd", SOCKET),
            (".tyba/../x", SOCKET),
            (".tyba//x", SOCKET),
            (".tyba/x\n", SOCKET),
            (BIN, "relativo.sock"),
            (BIN, ""),
            (BIN, "/run/x\0.sock"),
        ];
        for (bin, socket) in casos {
            assert_eq!(
                remote_spawn(
                    &passwd(),
                    HOOKS_HOME,
                    RemoteDaemon { bin, socket },
                    id(),
                    true
                )
                .err(),
                Some(SpawnRefused::Daemon),
                "{bin:?} {socket:?}"
            );
        }
    }

    /// O env do processo do app nunca vaza: nem uma variável marcada posta
    /// nele, nem as do contrato local do pane.
    #[test]
    fn env_local_nunca_vai_ao_servidor() {
        std::env::set_var("TYBA_SPAWN_TESTE_VAZAMENTO", "valor-sintetico");
        let spawn = remote_spawn(&passwd(), HOOKS_HOME, daemon(), id(), false).unwrap();
        for (k, v) in &spawn.env {
            assert!(
                !matches!(
                    k.as_str(),
                    "TYBA_PANE_TOKEN"
                        | "TYBA_PANE"
                        | "TYBA_SESSION"
                        | "TYBA_REAL_CLAUDE"
                        | "TYBA_RELAY_TOKEN"
                        | "TYBA_SPAWN_TESTE_VAZAMENTO"
                ),
                "{k} não pode ir ao servidor"
            );
            assert!(!v.contains("valor-sintetico"));
            // `TYBA_BIN` e `TYBA_WRAPPER_DIR` vão, mas os de lá (bloco 5).
            if matches!(k.as_str(), "TYBA_BIN" | "TYBA_WRAPPER_DIR") {
                assert!(v.starts_with("/srv/dev/.tyba/remote-server/"), "{k}={v}");
            }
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
                remote_spawn(&p, HOOKS_HOME, daemon(), id(), true).err(),
                Some(SpawnRefused::Passwd(campo)),
                "{campo}"
            );
        }
    }

    #[test]
    fn hooks_home_fora_do_formato_e_recusado() {
        for bad in ["", "srv/dev", "/srv/dev\0", "/srv/\ndev"] {
            assert_eq!(
                remote_spawn(&passwd(), bad, daemon(), id(), true).err(),
                Some(SpawnRefused::Hooks),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn sem_guarda_corpo_nao_ha_sessao() {
        let refused = spawn_with(&passwd(), HOOKS_HOME, daemon(), id(), true, |_, _| None).err();
        assert_eq!(refused, Some(SpawnRefused::Hooks));
    }

    #[test]
    fn argv_e_o_script_do_daemon_por_sh_c() {
        let argv = |shell: &str, prompt: bool| {
            let p = RemotePasswd {
                shell: shell.into(),
                ..passwd()
            };
            let argv = remote_spawn(&p, HOOKS_HOME, daemon(), id(), prompt)
                .unwrap()
                .argv;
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
