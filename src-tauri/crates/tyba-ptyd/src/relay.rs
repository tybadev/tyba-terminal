//! CLI remota (v9 + relay): o `tyba` rodando dentro de um PTY do daemon age
//! no TYBA que mostra esse PTY. Aqui ficam o token (256 bits, só em memória
//! no daemon e no env do filho) e o cliente `tyba-ptyd _cli`, que manda o
//! `Relay` ao daemon de `TYBA_PTYD_SOCKET` e devolve o que o TYBA respondeu.
//!
//! Nada aqui loga o `argv`, o stdout nem o token (princípio 10).

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::protocol::{
    check_relay_argv, read_frame_within, write_frame, Frame, RelayToken, Reply, Request,
    MAX_RELAY_HEADER_BYTES, MAX_RELAY_STDERR_BYTES, MAX_RELAY_STDOUT_BYTES, PROTOCOL_VERSION,
};

/// O tamanho do cabeçalho do `Relay` com este `argv` e um token válido.
fn relay_header_len(argv: &[String]) -> usize {
    let request = Request::Relay {
        v: PROTOCOL_VERSION,
        token: RelayToken("0".repeat(TOKEN_BYTES * 2)),
        argv: argv.to_vec(),
    };
    serde_json::to_vec(&request).map_or(usize::MAX, |h| h.len())
}

/// A variável com o token, no env do filho de um `Spawn { relay: true }`.
pub const TOKEN_ENV: &str = "TYBA_RELAY_TOKEN";
/// Bytes do token.
pub const TOKEN_BYTES: usize = 32;
/// Quanto o TYBA tem para responder; o `_cli` espera um pouco mais.
pub const RELAY_DEADLINE: Duration = Duration::from_secs(30);
const CLI_DEADLINE: Duration = Duration::from_secs(35);

/// Sem token ou sem socket no env: a sessão nasceu sem relay.
pub const NOT_LINKED: &str = "this session is not linked to a TYBA (reopen it)";
/// O daemon fechou sem responder: anterior à CLI remota.
pub const UNSUPPORTED: &str =
    "this session's daemon is too old for the remote CLI (reopen the session)";
/// O `argv` não cabe no cabeçalho do `Relay`.
pub const TOO_BIG: &str = "command too large for the remote CLI";
/// Código de saída de toda recusa (sem ligação, sem TYBA, ocupado).
pub const EXIT_UNLINKED: i32 = 4;

/// Um token novo, aleatório (`/dev/urandom`: Linux e macOS, sem dependência
/// nova, e o mesmo no build musl).
pub fn new_token() -> std::io::Result<[u8; TOKEN_BYTES]> {
    use std::io::Read;
    let mut token = [0u8; TOKEN_BYTES];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
    Ok(token)
}

/// `rid` de um `RelayAsk`: 128 bits aleatórios em hex.
pub fn new_rid() -> std::io::Result<String> {
    use std::io::Read;
    let mut rid = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut rid)?;
    Ok(hex(&rid))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// O token em hex (64 dígitos minúsculos ou maiúsculos) como bytes.
pub fn parse_token(text: &str) -> Option<[u8; TOKEN_BYTES]> {
    let text = text.as_bytes();
    if text.len() != TOKEN_BYTES * 2 {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; TOKEN_BYTES];
    for (i, pair) in text.chunks(2).enumerate() {
        out[i] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}

/// Comparação em tempo constante (não para no primeiro byte diferente).
pub fn ct_eq(a: &[u8; TOKEN_BYTES], b: &[u8; TOKEN_BYTES]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// `tyba-ptyd _cli [--] args…`: devolve o código de saída. `env` é o
/// `std::env::var_os` (o teste passa outro).
pub fn run_cli(
    args: &[std::ffi::OsString],
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let args = match args.first() {
        Some(first) if first == "--" => &args[1..],
        _ => args,
    };
    let Some(argv) = args
        .iter()
        .map(|a| a.to_str().map(str::to_string))
        .collect::<Option<Vec<String>>>()
    else {
        let _ = writeln!(stderr, "tyba: argument is not valid UTF-8");
        return 2;
    };
    if let Err(e) = check_relay_argv(&argv) {
        let _ = writeln!(stderr, "tyba: {e}");
        return 2;
    }
    // O daemon lê o `Relay` com teto de cabeçalho e fecha sem responder
    // acima dele: conferir antes, com um token do tamanho certo, para não
    // confundir com um daemon antigo.
    if relay_header_len(&argv) > MAX_RELAY_HEADER_BYTES as usize {
        let _ = writeln!(stderr, "tyba: {TOO_BIG}");
        return 2;
    }
    let present = |k: &str| env(k).filter(|v| !v.is_empty());
    let (Some(socket), Some(token)) = (present(crate::hook::SOCKET_ENV), present(TOKEN_ENV)) else {
        let _ = writeln!(stderr, "tyba: {NOT_LINKED}");
        return EXIT_UNLINKED;
    };
    let Some(token) = token.to_str().map(str::to_string) else {
        let _ = writeln!(stderr, "tyba: {NOT_LINKED}");
        return EXIT_UNLINKED;
    };
    match ask(Path::new(&socket), token, argv) {
        Ok(Frame {
            header: Reply::Relayed { code, stderr: err },
            body,
        }) => {
            let _ = stdout.write_all(&body);
            let _ = stdout.flush();
            let _ = stderr.write_all(err.as_bytes());
            let _ = stderr.flush();
            code
        }
        Ok(Frame {
            header: Reply::Error { message, .. },
            ..
        }) => {
            let _ = writeln!(stderr, "tyba: {message}");
            EXIT_UNLINKED
        }
        Ok(_) | Err(Asked::Closed) => {
            let _ = writeln!(stderr, "tyba: {UNSUPPORTED}");
            EXIT_UNLINKED
        }
        Err(Asked::Failed(e)) => {
            let _ = writeln!(stderr, "tyba: {NOT_LINKED} ({e})");
            EXIT_UNLINKED
        }
    }
}

enum Asked {
    /// O daemon fechou sem responder (não decodificou o `Relay`).
    Closed,
    Failed(String),
}

fn ask(socket: &Path, token: String, argv: Vec<String>) -> Result<Frame<Reply>, Asked> {
    let failed = |e: String| Asked::Failed(e);
    if !socket.is_absolute() {
        return Err(failed("socket path is not absolute".into()));
    }
    let dir = socket
        .parent()
        .ok_or_else(|| failed("socket has no parent directory".into()))?;
    crate::private_dir::check_private_dir(dir).map_err(|e| failed(e.to_string()))?;
    let mut stream =
        std::os::unix::net::UnixStream::connect(socket).map_err(|e| failed(e.to_string()))?;
    let own = unsafe { libc::getuid() };
    if !crate::peercred::peer_cred(&stream)
        .is_some_and(|cred| crate::peercred::is_trusted_peer(&cred, own))
    {
        return Err(failed("socket is owned by another user".into()));
    }
    stream
        .set_write_timeout(Some(CLI_DEADLINE))
        .and_then(|()| stream.set_read_timeout(Some(CLI_DEADLINE)))
        .map_err(|e| failed(e.to_string()))?;
    let request = Request::Relay {
        v: PROTOCOL_VERSION,
        token: RelayToken(token),
        argv,
    };
    write_frame(&mut stream, &Frame::new(request)).map_err(|e| failed(e.to_string()))?;
    let frame = match read_frame_within::<Reply>(
        &mut stream,
        // O cabeçalho do `Relayed` (o stderr com folga para o JSON).
        (MAX_RELAY_STDERR_BYTES * 8 + 1024) as u32,
        MAX_RELAY_STDOUT_BYTES as u32,
    ) {
        Ok(Some(frame)) => frame,
        Ok(None) => return Err(Asked::Closed),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Asked::Closed),
        Err(e) => return Err(failed(e.to_string())),
    };
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_round_trips_through_hex_and_compares_in_full() {
        let token = new_token().unwrap();
        let text = hex(&token);
        assert_eq!(text.len(), 64);
        assert_eq!(parse_token(&text), Some(token));
        assert_eq!(parse_token(&text.to_uppercase()), Some(token));
        assert!(ct_eq(&token, &token));
        let mut other = token;
        other[31] ^= 1;
        assert!(!ct_eq(&token, &other));
        assert_eq!(parse_token(&text[1..]), None);
        assert_eq!(parse_token(&format!("{}zz", &text[2..])), None);
        assert_ne!(new_token().unwrap(), token, "aleatório");
    }

    #[test]
    fn rids_are_128_bit_hex_and_unique() {
        let (a, b) = (new_rid().unwrap(), new_rid().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    fn run(args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(
            &args,
            |k| env.iter().find(|(e, _)| e == k).map(|(_, v)| v.into()),
            &mut out,
            &mut err,
        );
        (code, String::from_utf8(err).unwrap())
    }

    #[test]
    fn without_the_env_it_exits_4_and_asks_to_reopen() {
        for env in [
            &[][..],
            &[("TYBA_PTYD_SOCKET", "/tmp/x/d.sock")][..],
            &[(TOKEN_ENV, "ab")][..],
            &[("TYBA_PTYD_SOCKET", ""), (TOKEN_ENV, "")][..],
        ] {
            let (code, err) = run(&["--", "pane", "ls"], env);
            assert_eq!(code, EXIT_UNLINKED, "{env:?}");
            assert!(err.contains(NOT_LINKED), "{err}");
        }
    }

    /// Dentro dos tetos por argumento, mas acima do cabeçalho de 16 KiB:
    /// sai 2 com a mensagem própria, sem conectar (sem env: não é o 4).
    #[test]
    fn an_argv_above_the_header_cap_is_refused_with_its_own_message() {
        let arg = "x".repeat(crate::protocol::MAX_RELAY_ARG_BYTES);
        let (code, err) = run(&["--", "send", &arg, &arg], &[]);
        assert_eq!(code, 2);
        assert!(err.contains(TOO_BIG), "{err}");
        assert!(!err.contains(UNSUPPORTED));
        let fits = "x".repeat(7 * 1024);
        let (code, _) = run(&["--", "send", &fits, &fits], &[]);
        assert_eq!(code, EXIT_UNLINKED, "cabe: segue até faltar o env");
    }

    #[test]
    fn oversized_or_nul_args_are_refused_before_connecting() {
        let big = "x".repeat(crate::protocol::MAX_RELAY_ARG_BYTES + 1);
        let (code, err) = run(&["pane", &big], &[]);
        assert_eq!(code, 2);
        assert!(!err.contains(&big), "nunca ecoa o argumento");
        let (code, _) = run(&["a\0b"], &[]);
        assert_eq!(code, 2);
    }
}
