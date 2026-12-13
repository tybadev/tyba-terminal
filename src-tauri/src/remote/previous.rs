//! O daemon anterior (protocolo v7) que segue vivo no host (SSH fase 2,
//! decisão 7). Quem acha e quem encerra é o binário conferido de lá
//! (`tyba-ptyd _remote previous` / `end-previous`), só pelo protocolo do
//! daemon antigo: nada aqui manda sinal a processo. A saída do host é dado
//! não confiável, lida sem tolerância.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::locate;
use crate::error::AppError;
use crate::files::remote::sftpwire::sh_quote;

/// Uma linha, sem aspas simples nem barra invertida, como o `ensure`. `$1`
/// é o caminho relativo do binário que o `locate` conferiu.
const PREVIOUS_SCRIPT: &str =
    "case $HOME in /*) ;; *) exit 3;; esac; exec \"$HOME/$1\" _remote previous";
const END_SCRIPT: &str =
    "case $HOME in /*) ;; *) exit 3;; esac; exec \"$HOME/$1\" _remote end-previous --socket \"$2\" --ids \"$3\"";

/// O daemon anterior achado: o socket e os ids (só para o "Encerrar") e as
/// vivas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousDaemon {
    pub socket: String,
    /// Vivas sem app ligado: o que o aviso conta e o "Encerrar" encerra.
    pub alive: u32,
    /// Vivas ligadas a outro TYBA: ficam.
    pub held: u32,
    /// Os ids das `alive`: o "Encerrar" só mata se as vivas forem estas.
    /// Estado salvo antes deste campo lê vazio (o host responde `changed`).
    #[serde(default)]
    pub ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    previous: Vec<PreviousDaemon>,
}

/// O que o `_remote end-previous` fez.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ended {
    pub killed: u32,
    #[serde(rename = "held")]
    _held: u32,
    /// As vivas não eram as confirmadas: nada morreu.
    pub changed: bool,
}

fn one_line(raw: &[u8]) -> Option<&str> {
    std::str::from_utf8(raw)
        .ok()?
        .strip_suffix('\n')
        .filter(|l| !l.contains('\n'))
}

/// O socket só vale com caminho de socket remoto seguro e o nome de um
/// daemon anterior (v7 ou v8).
fn valid_socket(socket: &str) -> bool {
    crate::ssh::stream_forward::validate_remote_socket(socket).is_ok()
        && std::path::Path::new(socket)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(tyba_ptyd::remote_previous::is_previous_name)
}

/// O daemon anterior da saída do `_remote previous`: o primeiro com vivas
/// sem app ligado; sem nenhum, o primeiro só com ligadas. Os `ids` têm de
/// ser tantos quanto as `alive`.
pub(super) fn parse_found(raw: &[u8]) -> Option<PreviousDaemon> {
    let listed: Listed = serde_json::from_str(one_line(raw)?).ok()?;
    let valid: Vec<PreviousDaemon> = listed
        .previous
        .into_iter()
        .filter(|p| valid_socket(&p.socket) && p.ids.len() == p.alive as usize)
        .collect();
    let first = |pick: fn(&PreviousDaemon) -> bool| valid.iter().find(|p| pick(p)).cloned();
    first(|p| p.alive > 0).or_else(|| first(|p| p.held > 0))
}

/// O que o `_remote end-previous` fez.
pub(super) fn parse_ended(raw: &[u8]) -> Option<Ended> {
    serde_json::from_str(one_line(raw)?).ok()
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

/// `_remote end-previous --socket <socket> --ids <ids>`: lá, o socket tem de
/// ser um que o `previous` acharia (mesma pasta conferida, mesmo nome), e só
/// morre algo se as vivas sem app ligado forem as `ids`. Senão nada morre e
/// volta `remote.sessions_changed`, como no "Remover".
pub(super) fn end(
    alias: &str,
    path: &str,
    socket: &str,
    ids: &[Uuid],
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
    let ids = ids
        .iter()
        .map(Uuid::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let command = format!(
        "sh -c {} tyba-end-previous {} {} {}",
        sh_quote(END_SCRIPT),
        sh_quote(path),
        sh_quote(socket),
        sh_quote(&ids)
    );
    let raw = locate::run_in(&crate::ssh::command::std_command, alias, &command, deadline)
        .map_err(|e| failed(e.to_string()))?;
    match parse_ended(&raw) {
        Some(Ended { changed: true, .. }) => Err(AppError::new("remote.sessions_changed")),
        Some(ended) => Ok(ended.killed),
        None => Err(failed("resposta fora do formato".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_previous_line_is_read_without_tolerance() {
        let ok = b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock\",\"alive\":1,\"held\":0,\"ids\":[\"00000000-0000-0000-0000-000000000001\"]}]}\n";
        assert_eq!(
            parse_found(ok),
            Some(PreviousDaemon {
                socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock".into(),
                alive: 1,
                held: 0,
                ids: vec![Uuid::from_u128(1)],
            })
        );
        assert_eq!(parse_found(b"{\"previous\":[]}\n"), None);
        // Nome que não é de um anterior (v7/v8), caminho relativo, ids que não batem com as
        // vivas, id que não é uuid, campo a mais, duas linhas.
        for bad in [
            &b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock\",\"alive\":1,\"held\":0}]}\n"[..],
            b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock\",\"alive\":1,\"held\":0,\"ids\":[\"x\"]}]}\n",
            b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v9-2.1.0.sock\",\"alive\":0,\"held\":1}]}\n",
            b"{\"previous\":[{\"socket\":\"daemon-v7-2.0.1.sock\",\"alive\":0,\"held\":1}]}\n",
            b"{\"previous\":[],\"x\":1}\n",
            b"{\"previous\":[]}\n{\"previous\":[]}\n",
            b"{\"previous\":[]}",
        ] {
            assert_eq!(parse_found(bad), None, "{}", String::from_utf8_lossy(bad));
        }
        let ended = |raw: &[u8]| parse_ended(raw).map(|e| (e.killed, e.changed));
        assert_eq!(
            ended(b"{\"killed\":2,\"held\":1,\"changed\":false}\n"),
            Some((2, false))
        );
        assert_eq!(
            ended(b"{\"killed\":0,\"held\":1,\"changed\":true}\n"),
            Some((0, true))
        );
        assert_eq!(ended(b"{\"killed\":2,\"held\":1}\n"), None);
        assert_eq!(
            ended(b"{\"killed\":-1,\"held\":1,\"changed\":false}\n"),
            None
        );
    }

    /// Decisão 7: o primeiro com vivas sem app ligado vence o primeiro só
    /// com ligadas.
    #[test]
    fn the_found_daemon_prefers_one_with_free_sessions() {
        let raw = b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.0.sock\",\"alive\":0,\"held\":2,\"ids\":[]},{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock\",\"alive\":3,\"held\":0,\"ids\":[\"00000000-0000-0000-0000-000000000001\",\"00000000-0000-0000-0000-000000000002\",\"00000000-0000-0000-0000-000000000003\"]}]}\n";
        let found = parse_found(raw).unwrap();
        assert_eq!(found.socket, "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock");
        assert_eq!(found.alive, 3);

        let held_only = b"{\"previous\":[{\"socket\":\"/tmp/tyba-channel-1000/daemon-v7-2.0.0.sock\",\"alive\":0,\"held\":2,\"ids\":[]}]}\n";
        assert_eq!(parse_found(held_only).unwrap().held, 2);
    }
}
