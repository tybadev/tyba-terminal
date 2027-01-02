//! Ponte por stdio até o daemon remoto (plano B do R1, decisão 6): o
//! servidor recusa encaminhar socket Unix (`AllowStreamLocalForwarding no`),
//! então o `hello_list` fala com o daemon pelo stdin/stdout de um exec do
//! `ssh` que roda `<binário conferido> _remote bridge --socket <socket>`.
//!
//! Para quem chama, a ponte parece o socket encaminhado: o stdin e o stdout
//! do `ssh` são uma ponta de um `socketpair`, e a outra ponta é um
//! [`UnixStream`] comum (com timeout de leitura e escrita). Nenhuma thread
//! de cópia deste lado.
//!
//! O binário é o mesmo que o `locate` conferiu (`$HOME/<caminho>`, como no
//! `ensure`); o socket é o que o `ensure` disse, já conferido por
//! [`crate::ssh::stream_forward::validate_remote_socket`]. Lá, o `tyba-ptyd`
//! só repassa se a pasta for privada do usuário e a entrada um socket.
//! O `ssh` sai com o grupo inteiro (`killpg`) no `Drop`.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::locate::{capped, kill_group};

/// Uma linha, sem aspas simples nem barra invertida, como o do `ensure`.
/// `$1` é o caminho relativo que o `locate` conferiu; `$2`, o socket.
const BRIDGE_SCRIPT: &str = "case $HOME in /*) ;; *) exit 3;; esac; \
     exec \"$HOME/$1\" _remote bridge --socket \"$2\"";

/// Quanto esperar o `ssh` sair sozinho depois do EOF, para o stderr dele
/// (o motivo da ponte recusada) chegar inteiro antes do `killpg`.
const EXIT_GRACE: Duration = Duration::from_secs(2);

pub(super) fn bridge_command(path: &str, socket: &str) -> String {
    use crate::files::remote::sftpwire::sh_quote;
    format!(
        "sh -c {} tyba-bridge {} {}",
        sh_quote(BRIDGE_SCRIPT),
        sh_quote(path),
        sh_quote(socket)
    )
}

/// O `ssh` da ponte, de pé até o `Drop`.
pub(super) struct Bridge {
    child: Child,
    stream: UnixStream,
    stderr: Option<JoinHandle<Vec<u8>>>,
    reaped: bool,
}

impl Bridge {
    /// Sobe `ssh -- alias '<binário> _remote bridge --socket <socket>'` pelo
    /// construtor único, no grupo próprio, com o stdin/stdout numa ponta do
    /// `socketpair` e o stderr capado.
    pub(super) fn open(
        make: &dyn Fn() -> Command,
        alias: &str,
        path: &str,
        socket: &str,
    ) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt;

        crate::ssh::stream_forward::validate_remote_socket(socket)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let (ours, theirs) = UnixStream::pair()?;
        let theirs_out = theirs.try_clone()?;
        let mut child = {
            // O `Command` guarda as cópias da ponta do `ssh`: sai de cena
            // logo depois do spawn, senão o EOF nunca chega a este lado.
            let mut cmd = make();
            cmd.args(crate::files::remote::sftpwire::SSH_LIVENESS_OPTS)
                .arg("--")
                .arg(alias)
                .arg(bridge_command(path, socket))
                .stdin(Stdio::from(OwnedFd::from(theirs)))
                .stdout(Stdio::from(OwnedFd::from(theirs_out)))
                .stderr(Stdio::piped())
                .process_group(0);
            cmd.spawn()?
        };
        let stderr = child.stderr.take().map(capped);
        Ok(Self {
            child,
            stream: ours,
            stderr,
            reaped: false,
        })
    }

    /// O `ssh` da ponte segue de pé? O stderr dele só acaba quando ele sai
    /// (ou é colhido): conta no teto do `RemoteLink` só a ponte viva.
    pub(super) fn alive(&self) -> bool {
        !self.reaped && self.stderr.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// A ponta que fala com o daemon, como o socket encaminhado.
    pub(super) fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// Espera o `ssh` sair (até [`EXIT_GRACE`]), derruba o grupo e devolve a
    /// última linha do stderr: o motivo da ponte ter fechado. Texto do host
    /// (e do `ssh`), capado aqui e redigido por quem leva ao webview.
    pub(super) fn finish(mut self) -> String {
        let until = Instant::now() + EXIT_GRACE;
        while Instant::now() < until {
            match self.child.try_wait() {
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                // Colhido: o pid pode ser reusado, então nada de `killpg`.
                Ok(Some(_)) => {
                    self.reaped = true;
                    break;
                }
                Err(_) => break,
            }
        }
        self.reap();
        let err = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        String::from_utf8_lossy(&err)
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("a ponte fechou sem mensagem")
            .to_string()
    }

    /// `killpg` e `wait`, uma vez só: depois de colhido, o pid do grupo pode
    /// ser de outro processo.
    fn reap(&mut self) {
        if !self.reaped {
            kill_group(&mut self.child);
            let _ = self.child.wait();
            self.reaped = true;
        }
    }

    #[cfg(test)]
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }
}

/// A ponte como conector do [`crate::daemon::client::DaemonClient`] (R2,
/// bloco 1): cada conexão (controle, dados de cada PTY, reabertura) é um
/// `ssh` exec novo até o mesmo socket. O `ssh` vive com a conexão e sai
/// com o grupo quando ela é largada. `socket` é o do `_remote ensure`,
/// conferido de novo pelo [`Bridge::open`] a cada conexão; `path`, o
/// binário que o `locate` conferiu. Quem monta é o `RemoteLink` (bloco 2).
pub(crate) struct BridgeDial {
    pub make: std::sync::Arc<dyn Fn() -> Command + Send + Sync>,
    pub alias: String,
    pub path: String,
    pub socket: String,
}

impl BridgeDial {
    /// Uma ponte nova, para quem quer acompanhar a vida dela (o teto do
    /// `RemoteLink`).
    pub(super) fn open(&self) -> Result<std::sync::Arc<Bridge>, String> {
        Bridge::open(&*self.make, &self.alias, &self.path, &self.socket)
            .map(std::sync::Arc::new)
            .map_err(|e| e.to_string())
    }
}

impl crate::daemon::client::Dial for BridgeDial {
    fn dial(&self) -> Result<(UnixStream, crate::daemon::client::Keep), String> {
        let bridge = self.open()?;
        // O `shutdown` do `Drop` vale para o socket, não só para esta cópia:
        // largar a ponte fecha a conexão que o cliente usa.
        let stream = bridge.stream().try_clone().map_err(|e| e.to_string())?;
        Ok((stream, bridge))
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        self.reap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_da_ponte_atravessa_qualquer_shell_de_login() {
        assert!(!BRIDGE_SCRIPT.contains(['\'', '\\', '\n']));
        assert_eq!(
            bridge_command(".tyba/remote-server/tyba-ptyd-1", "/tmp/c/d.sock"),
            format!(
                "sh -c '{BRIDGE_SCRIPT}' tyba-bridge '.tyba/remote-server/tyba-ptyd-1' \
                 '/tmp/c/d.sock'"
            )
        );
    }

    /// A linha inteira (script + argumentos entre aspas) rodada como o
    /// `sshd` roda: `<shell de login> -c <linha>`. Em todo shell presente o
    /// binário recebe exatamente `_remote bridge --socket <socket>`. `sh` é
    /// obrigatório; os outros entram se existirem.
    #[test]
    fn linha_da_ponte_chega_igual_em_cada_shell_de_login() {
        let home = tempfile::tempdir().unwrap();
        let out = home.path().join("argv");
        let rel = ".tyba/remote-server/tyba-ptyd-9.9.9";
        let bin = home.path().join(rel);
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        crate::remote::hello_list::tests::write_script(
            &bin,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", out.display()),
        );
        let socket = "/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock";
        let line = bridge_command(rel, socket);

        let path = std::env::var_os("PATH").unwrap_or_default();
        let find = |name: &str| {
            std::env::split_paths(&path)
                .map(|d| d.join(name))
                .find(|p| p.is_file())
        };
        let mut ran = Vec::new();
        for shell in ["sh", "bash", "zsh", "dash", "fish", "tcsh"] {
            let Some(exe) = find(shell) else {
                assert_ne!(shell, "sh", "sem sh no PATH");
                continue;
            };
            let _ = std::fs::remove_file(&out);
            let status = Command::new(&exe)
                .arg("-c")
                .arg(&line)
                // Env limpo: rodando de um pane do TYBA o `ZDOTDIR` herdado
                // aponta para a pasta real do dono, e o zsh leria o `.zshenv`
                // dele em vez do HOME do teste.
                .env_clear()
                .env("PATH", &path)
                .env("HOME", home.path())
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{shell}: {status}");
            assert_eq!(
                std::fs::read_to_string(&out).unwrap(),
                format!("_remote\nbridge\n--socket\n{socket}\n"),
                "{shell}"
            );
            ran.push(shell);
        }
        assert!(ran.contains(&"sh"), "{ran:?}");
    }

    #[test]
    fn socket_fora_do_formato_nao_sobe_ssh() {
        let called = std::cell::Cell::new(false);
        let make = || {
            called.set(true);
            Command::new("/nonexistent")
        };
        for bad in [
            "relativo.sock",
            "/tmp/a:b",
            "/tmp/a b",
            "/tmp/$x",
            "/tmp/a\\'; touch x; '",
        ] {
            assert!(Bridge::open(&make, "h", ".tyba/x", bad).is_err(), "{bad}");
        }
        assert!(!called.get());
    }
}
