//! `tyba-ptyd`: o daemon de PTY sem interface, para servidor remoto.
//!
//! - `tyba-ptyd _daemon [--socket <caminho>]` — o mesmo daemon do
//!   `tyba _daemon` do app.
//! - `tyba-ptyd _remote ensure [--socket <caminho>]` — acha ou sobe o daemon
//!   e imprime `{"socket", "v", "app", "pid"}` numa linha (mais `"also"`
//!   quando o daemon do remoto está vivo ao lado do de mesa).
//! - `tyba-ptyd _remote bridge --socket <caminho>` — repassa stdin/stdout
//!   para o socket do daemon (plano B do servidor sem StreamLocal); o
//!   `--socket` é obrigatório.
//! - `tyba-ptyd _hook --observe` — o hook do claude no servidor: lê o
//!   payload no stdin e imprime o `deny` do guarda-corpo, ou nada; depois
//!   manda o estado do agente ao daemon de `TYBA_PTYD_SOCKET`, se houver;
//!   sai sempre com 0 ([`tyba_ptyd::hook`]).
//! - `tyba-ptyd _hook --guard-only` — o mesmo, sem mandar nada ao daemon:
//!   o hook do claude aninhado.
//! - `tyba-ptyd _jail -- <args>` / `_codex -- <args>` — o `claude`/`codex`
//!   digitado numa sessão remota ([`tyba_ptyd::jail`]).
//! - `tyba-ptyd _cli [--] <args>` — o `tyba` dentro de uma sessão remota:
//!   pede ao TYBA que mostra a sessão ([`tyba_ptyd::relay`]).
//!
//! Sem `--socket`, o endereço é o do remoto ([`tyba_ptyd::paths::remote_daemon_sockets`]).
//! Com `--socket`, o caminho é absoluto e a pasta já é privada.

/// O perfil, como o do app (`profile::CHANNEL_TAG`): o build de dev tem a
/// pasta dele.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const TAG: &str = if cfg!(debug_assertions) {
    "tyba-dev"
} else {
    "tyba"
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(dispatch(&args));
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("tyba-ptyd: só roda no Linux e no macOS");
    std::process::exit(1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn dispatch(args: &[std::ffi::OsString]) -> i32 {
    use std::path::PathBuf;

    let words: Vec<Option<&str>> = args.iter().map(|a| a.to_str()).collect();
    match words.first() {
        Some(Some("_jail")) => return tyba_ptyd::jail::run_jail(&args[1..]),
        Some(Some("_codex")) => return tyba_ptyd::jail::run_codex(&args[1..]),
        Some(Some("_cli")) => {
            return tyba_ptyd::relay::run_cli(
                &args[1..],
                |k| std::env::var_os(k),
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            )
        }
        _ => {}
    }
    if let [Some("_hook"), Some("--guard-only")] = words.as_slice() {
        return tyba_ptyd::hook::run_observe(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            None,
        );
    }
    if let [Some("_hook"), Some("--observe")] = words.as_slice() {
        let socket = std::env::var_os(tyba_ptyd::hook::SOCKET_ENV).map(PathBuf::from);
        return tyba_ptyd::hook::run_observe(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            socket.as_deref(),
        );
    }
    if let [Some("_remote"), Some("previous" | "end-previous"), ..] = words.as_slice() {
        return previous(&args[1..]);
    }
    let (mode, rest) = match words.as_slice() {
        [Some("_daemon"), ..] => ("daemon", &args[1..]),
        [Some("_remote"), Some("ensure"), ..] => ("ensure", &args[2..]),
        [Some("_remote"), Some("bridge"), ..] => ("bridge", &args[2..]),
        _ => return usage(),
    };
    let (socket, desktop, create_dir) = match rest {
        [] if mode == "bridge" => return usage(),
        [] => {
            let sockets = tyba_ptyd::paths::remote_daemon_sockets(TAG);
            (sockets.socket, sockets.desktop, true)
        }
        [flag, path] if flag == "--socket" => {
            let socket = PathBuf::from(path);
            if let Err(e) = explicit_socket(&socket) {
                eprintln!("tyba-ptyd: {e}");
                return 2;
            }
            (socket, None, false)
        }
        _ => return usage(),
    };
    if mode == "daemon" {
        // O registro de sessões no remoto entra com o Tailscale (S6).
        return tyba_ptyd::run::run(&socket, None);
    }
    if mode == "bridge" {
        return match tyba_ptyd::remote::bridge(&socket, std::io::stdin(), std::io::stdout()) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("tyba-ptyd: {e}");
                1
            }
        };
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("tyba-ptyd: {e}");
            return 1;
        }
    };
    match tyba_ptyd::remote::ensure(&socket, desktop.as_deref(), create_dir, &exe) {
        Ok(ensured) => {
            println!(
                "{}",
                serde_json::to_string(&ensured).expect("só texto e números")
            );
            0
        }
        Err(e) => {
            eprintln!("tyba-ptyd: {e}");
            1
        }
    }
}

/// O `--socket` de quem chama: absoluto (o daemon roda com cwd `/`) e numa
/// pasta que JÁ é privada do usuário. Nunca se cria nem se faz `chmod` numa
/// pasta qualquer; só a pasta padrão é criada ou apertada.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn explicit_socket(socket: &std::path::Path) -> Result<(), String> {
    if !socket.is_absolute() {
        return Err(format!(
            "--socket precisa de caminho absoluto (o daemon roda em /): {}",
            socket.display()
        ));
    }
    let dir = socket.parent().ok_or("--socket sem pasta")?;
    tyba_ptyd::private_dir::check_private_dir(dir)
        .map_err(|e| format!("--socket precisa de uma pasta já privada (do usuário, 0700): {e}"))
}

/// `_remote previous` e `_remote end-previous --socket <s> --ids <a,b,...>`
/// (SSH fase 2, decisão 7): o daemon v7 que segue vivo nas pastas de sempre do remoto.
/// Só as pastas padrão (a do remoto com e sem linger e a do TYBA de mesa):
/// nunca um caminho de quem chama.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn previous(args: &[std::ffi::OsString]) -> i32 {
    let owned = tyba_ptyd::paths::remote_daemon_dirs(TAG);
    let dirs: Vec<&std::path::Path> = owned.iter().map(std::path::PathBuf::as_path).collect();
    let words: Vec<Option<&str>> = args.iter().map(|a| a.to_str()).collect();
    let line = match words.as_slice() {
        [Some("previous")] => serde_json::json!({
            "previous": tyba_ptyd::remote_previous::find(&dirs)
        }),
        [Some("end-previous"), Some("--socket"), Some(socket), Some("--ids"), Some(ids)] => {
            let Some(ids) = tyba_ptyd::remote_previous::parse_ids(ids) else {
                eprintln!("tyba-ptyd: --ids precisa de uuids separados por vírgula");
                return 2;
            };
            match tyba_ptyd::remote_previous::end(&dirs, std::path::Path::new(socket), &ids) {
                Ok(ended) => serde_json::json!(ended),
                Err(e) => {
                    eprintln!("tyba-ptyd: {e}");
                    return 1;
                }
            }
        }
        _ => return usage(),
    };
    println!("{line}");
    0
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn usage() -> i32 {
    eprintln!(
        "uso: tyba-ptyd _daemon [--socket <caminho>] | _remote ensure [--socket <caminho>] \
         | _remote bridge --socket <caminho> | _remote previous \
         | _remote end-previous --socket <caminho> --ids <uuid,...> | _hook --observe | _hook --guard-only \
         | _jail -- <args> | _codex -- <args> | _cli [--] <args>"
    );
    2
}
