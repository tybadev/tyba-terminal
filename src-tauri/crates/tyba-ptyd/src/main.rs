//! `tyba-ptyd`: o daemon de PTY sem interface, para servidor remoto.
//!
//! - `tyba-ptyd _daemon [--socket <caminho>]` — o mesmo daemon do
//!   `tyba _daemon` do app.
//! - `tyba-ptyd _remote ensure [--socket <caminho>]` — acha ou sobe o daemon
//!   e imprime `{"socket", "v", "app", "pid"}` numa linha.
//!
//! Sem `--socket`, o endereço é o do remoto ([`tyba_ptyd::paths::remote_daemon_socket`]).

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
    let (mode, rest) = match words.as_slice() {
        [Some("_daemon"), ..] => ("daemon", &args[1..]),
        [Some("_remote"), Some("ensure"), ..] => ("ensure", &args[2..]),
        _ => return usage(),
    };
    let socket = match rest {
        [] => tyba_ptyd::paths::remote_daemon_socket(TAG),
        [flag, path] if flag == "--socket" => PathBuf::from(path),
        _ => return usage(),
    };
    if mode == "daemon" {
        return tyba_ptyd::run::run(&socket);
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("tyba-ptyd: {e}");
            return 1;
        }
    };
    match tyba_ptyd::remote::ensure(&socket, &exe) {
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn usage() -> i32 {
    eprintln!("uso: tyba-ptyd _daemon [--socket <caminho>] | _remote ensure [--socket <caminho>]");
    2
}
