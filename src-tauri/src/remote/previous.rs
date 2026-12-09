//! O daemon anterior (protocolo v7) que segue vivo no host (SSH fase 2,
//! decisão 7). Quem acha e quem encerra é o binário conferido de lá
//! (`tyba-ptyd _remote previous` / `end-previous`), só pelo protocolo do
//! daemon antigo: nada aqui manda sinal a processo. A saída do host é dado
//! não confiável, lida sem tolerância.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::locate;
use crate::error::AppError;
use crate::files::remote::sftpwire::sh_quote;

/// Uma linha, sem aspas simples nem barra invertida, como o `ensure`. `$1`
/// é o caminho relativo do binário que o `locate` conferiu.
const PREVIOUS_SCRIPT: &str =
    "case $HOME in /*) ;; *) exit 3;; esac; exec \"$HOME/$1\" _remote previous";
const END_SCRIPT: &str =
    "case $HOME in /*) ;; *) exit 3;; esac; exec \"$HOME/$1\" _remote end-previous --socket \"$2\"";

/// O daemon anterior achado: o socket (só para o "Encerrar") e as vivas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousDaemon {
    pub socket: String,
    /// Vivas sem app ligado: o que o aviso conta e o "Encerrar" encerra.
    pub alive: u32,
    /// Vivas ligadas a outro TYBA: ficam.
    pub held: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    previous: Vec<PreviousDaemon>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ended {
    killed: u32,
    #[serde(rename = "held")]
    _held: u32,
}

fn one_line(raw: &[u8]) -> Option<&str> {
    std::str::from_utf8(raw)
        .ok()?
        .strip_suffix('\n')
        .filter(|l| !l.contains('\n'))
}

/// O socket só vale com caminho de socket remoto seguro e o nome do v7.
fn valid_socket(socket: &str) -> bool {
    crate::ssh::stream_forward::validate_remote_socket(socket).is_ok()
        && std::path::Path::new(socket)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(tyba_ptyd::remote_previous::is_previous_name)
}

/// O primeiro daemon anterior da saída do `_remote previous` com sessão viva.
pub(super) fn parse_found(raw: &[u8]) -> Option<PreviousDaemon> {
    let listed: Listed = serde_json::from_str(one_line(raw)?).ok()?;
    listed
        .previous
        .into_iter()
        .find(|p| valid_socket(&p.socket) && p.alive + p.held > 0)
}

/// Quantas vivas o `_remote end-previous` encerrou.
pub(super) fn parse_ended(raw: &[u8]) -> Option<u32> {
    let ended: Ended = serde_json::from_str(one_line(raw)?).ok()?;
    Some(ended.killed)
}

/// `_remote previous` pelo master, com prazo. Qualquer falha é "nenhum":
/// o aviso é só um aviso, e a conferência não para por ele.
pub(super) fn find(alias: &str, path: &str, deadline: Duration) -> Option<PreviousDaemon> {
    let command = format!(
        "sh -c {} tyba-previous {}",
        sh_quote(PREVIOUS_SCRIPT),
        sh_quote(path)
    );
    let raw = locate::run_in(&crate::ssh::command::std_command, alias, &command, deadline).ok()?;
    parse_found(&raw)
}

/// `_remote end-previous --socket <socket>`: lá, o socket tem de ser um que
/// o `previous` acharia (mesma pasta conferida, mesmo nome).
pub(super) fn end(
    alias: &str,
    path: &str,
    socket: &str,
    deadline: Duration,
) -> Result<u32, AppError> {
    let failed = |detail: String| {
        AppError::new("remote.end_previous_failed").with(
            "detail",
            crate::session::redact::redact(&detail).into_owned(),
        )
    };
    if !valid_socket(socket) {
        return Err(failed("socket fora do formato".into()));
    }
    let command = format!(
        "sh -c {} tyba-end-previous {} {}",
        sh_quote(END_SCRIPT),
        sh_quote(path),
        sh_quote(socket)
    );
    let raw = locate::run_in(&crate::ssh::command::std_command, alias, &command, deadline)
        .map_err(|e| failed(e.to_string()))?;
    parse_ended(&raw).ok_or_else(|| failed("resposta fora do formato".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_previous_line_is_read_without_tolerance() {
        let ok = b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock\",\"alive\":1,\"held\":0}]}\n";
        assert_eq!(
            parse_found(ok),
            Some(PreviousDaemon {
                socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock".into(),
                alive: 1,
                held: 0,
            })
        );
        assert_eq!(parse_found(b"{\"previous\":[]}\n"), None);
        // Nome que não é do v7, caminho relativo, campo a mais, duas linhas.
        for bad in [
            &b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v8-2.1.0.sock\",\"alive\":1,\"held\":0}]}\n"[..],
            b"{\"previous\":[{\"socket\":\"daemon-v7-2.0.1.sock\",\"alive\":1,\"held\":0}]}\n",
            b"{\"previous\":[],\"x\":1}\n",
            b"{\"previous\":[]}\n{\"previous\":[]}\n",
            b"{\"previous\":[]}",
        ] {
            assert_eq!(parse_found(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        assert_eq!(parse_ended(b"{\"killed\":2,\"held\":1}\n"), Some(2));
        assert_eq!(parse_ended(b"{\"killed\":-1,\"held\":1}\n"), None);
    }
}
