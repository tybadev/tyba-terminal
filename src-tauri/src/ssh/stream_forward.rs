//! Encaminhamento do socket Unix do daemon remoto para um socket local
//! (bloco R1.3 do remoto): `ssh -O forward -L local.sock:remoto.sock` sobre o
//! ControlMaster que já está de pé, e o `-O cancel` que desfaz. Mesmo padrão
//! dos túneis TCP ([`super::tunnel`]), pelo construtor único do `ssh`.
//!
//! O socket local mora na pasta privada do daemon local (0700, do dono), com
//! nome fixo por host e socket remoto: um arquivo que sobrou de uma execução
//! anterior é achado e apagado antes de encaminhar de novo. Dentro do
//! processo, quem pede o mesmo encaminhamento divide o que já está de pé
//! (contagem por socket local): só o último a cancelar desfaz.
//!
//! Servidor com `AllowStreamLocalForwarding no` não aparece aqui: o
//! `-O forward` só liga o lado local e sai 0. A recusa só se vê no primeiro
//! uso (EOF antes do `hello`), e é lá que se detecta.
//!
//! Só Linux e macOS: o cliente Windows não tem ControlMaster (fora do 2.0).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::error::AppError;

/// Um encaminhamento de pé: quem o abriu guarda para cancelar. Cada valor é
/// uma referência na contagem; por isso não é `Clone`.
#[derive(Debug, PartialEq, Eq)]
pub struct StreamForward {
    pub alias: String,
    pub local: PathBuf,
    pub remote: String,
    /// Qual registro deste socket local o valor conta: depois de um
    /// [`invalidate`], o cancel de um valor velho não mexe no forward novo.
    generation: u64,
}

#[derive(Debug)]
pub enum StreamForwardError {
    /// O caminho que veio do `_remote ensure` não é seguro na `-L`.
    InvalidRemoteSocket { path: String },
    /// O socket local não pode ser criado: pasta, tamanho ou arquivo no lugar.
    LocalSocket { reason: String },
    /// O `ssh` recusou o encaminhamento.
    Failed { detail: String },
    /// Host de senha sem sessão aberta (regra 27), ou `ssh` que não roda.
    Session(AppError),
}

impl std::fmt::Display for StreamForwardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRemoteSocket { path } => write!(
                f,
                "o socket remoto {path:?} não é um caminho absoluto sem ':', '%', '$' nem espaços"
            ),
            Self::LocalSocket { reason } => write!(f, "socket local do remoto: {reason}"),
            Self::Failed { detail } => write!(f, "o ssh recusou o encaminhamento: {detail}"),
            Self::Session(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StreamForwardError {}

/// `sun_path` do `sockaddr_un` (104 bytes no macOS, 108 no Linux), com o NUL.
fn sun_path_max() -> usize {
    // SAFETY: `sockaddr_un` é POD; só se lê o tamanho do campo.
    let addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    std::mem::size_of_val(&addr.sun_path)
}

/// Caminho de socket que a `-L local:remoto` lê sem ambiguidade: absoluto,
/// sem `:` (o separador), sem `%` e `$` (o `ssh` expande `%u` e `${VAR}`, e
/// o caminho criado deixaria de ser o que se guarda), sem espaço, controle
/// ou quebra de linha, e sem `\` e `'`: o caminho vai entre aspas simples
/// na linha de comando remota da ponte, e no fish `\'` dentro de aspas
/// simples é aspa escapada (sairia do `sh_quote`).
fn safe_socket_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains([':', '%', '$', '\\', '\''])
        && !path.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn validate_remote_socket(path: &str) -> Result<(), StreamForwardError> {
    if safe_socket_path(path) {
        Ok(())
    } else {
        Err(StreamForwardError::InvalidRemoteSocket {
            path: path.to_string(),
        })
    }
}

/// Nome fixo por host (id do registro e alias) e socket remoto: o mesmo
/// encaminhamento cai sempre no mesmo arquivo, e o que sobrou de antes é
/// achado. O id entra porque o alias muda de dono: renomear o host A e criar
/// B com o alias antigo não pode dar a B o forward de A (re-gate do #518).
fn local_name(host: &str, alias: &str, remote: &str) -> String {
    let digest = Sha256::digest(format!("{host}\0{alias}\0{remote}").as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("remote-{hex}.sock")
}

/// O socket local em `dir`, conferido: cabe no `sun_path` e é seguro na `-L`.
pub fn local_socket_path(
    dir: &Path,
    host: &str,
    alias: &str,
    remote: &str,
) -> Result<PathBuf, StreamForwardError> {
    let path = dir.join(local_name(host, alias, remote));
    let text = path
        .to_str()
        .ok_or_else(|| StreamForwardError::LocalSocket {
            reason: format!("o caminho {} não é UTF-8", path.display()),
        })?;
    let max = sun_path_max();
    if text.len() >= max {
        return Err(StreamForwardError::LocalSocket {
            reason: format!(
                "o caminho {text} tem {} bytes e o sistema aceita no máximo {} \
                 num socket Unix",
                text.len(),
                max - 1
            ),
        });
    }
    if !safe_socket_path(text) {
        return Err(StreamForwardError::LocalSocket {
            reason: format!("o caminho {text:?} tem ':', '%', '$' ou espaço e quebraria a -L"),
        });
    }
    Ok(path)
}

/// Apaga o socket que sobrou em `path`, por `lstat` e só se `path` é filho
/// direto de `dir`. Symlink ou arquivo de outro tipo no lugar: recusa, sem
/// seguir nem apagar.
fn remove_stale_socket(dir: &Path, path: &Path) -> Result<(), StreamForwardError> {
    use std::os::unix::fs::FileTypeExt;

    if path.parent() != Some(dir) {
        return Err(StreamForwardError::LocalSocket {
            reason: format!("{} fora da pasta privada", path.display()),
        });
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(StreamForwardError::LocalSocket {
                reason: format!("{}: {err}", path.display()),
            })
        }
    };
    if !meta.file_type().is_socket() {
        return Err(StreamForwardError::LocalSocket {
            reason: format!("{} existe e não é um socket", path.display()),
        });
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(StreamForwardError::LocalSocket {
            reason: format!("{}: {err}", path.display()),
        }),
    }
}

/// `-O <op> -L local:remoto -- alias`.
pub fn control_args(op: &str, alias: &str, local: &Path, remote: &str) -> Vec<String> {
    vec![
        "-O".into(),
        op.into(),
        "-L".into(),
        format!("{}:{remote}", local.display()),
        "--".into(),
        alias.into(),
    ]
}

fn control(
    make: &dyn Fn() -> Command,
    op: &str,
    fwd: &StreamForward,
) -> Result<Output, StreamForwardError> {
    make()
        .args(control_args(op, &fwd.alias, &fwd.local, &fwd.remote))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            StreamForwardError::Session(
                AppError::new("ssh.tunnel_control_failed").with("detail", e.to_string()),
            )
        })
}

/// Por que o `ssh` recusou, pelo stderr.
pub fn classify_failure(stderr: &[u8]) -> StreamForwardError {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let detail = lines
        .iter()
        .find(|l| l.contains("failed"))
        .or(lines.last())
        .map(|l| l.to_string())
        .unwrap_or_else(|| "o ssh recusou o encaminhamento".to_string());
    StreamForwardError::Failed { detail }
}

fn private_dir(dir: &Path) -> Result<(), StreamForwardError> {
    crate::session::create_private_dir(dir)
        .and_then(|_| crate::session::verify_private_dir(dir))
        .map_err(|e| StreamForwardError::LocalSocket {
            reason: format!("pasta privada {}: {e}", dir.display()),
        })
}

/// Quantos valores [`StreamForward`] seguram cada socket local. O lock fica
/// preso durante as chamadas ao `ssh`: um pedido não desfaz o do outro.
/// Junto da contagem, a geração do registro ([`invalidate`]).
fn registry() -> &'static parking_lot::Mutex<HashMap<PathBuf, (usize, u64)>> {
    static REGISTRY: OnceLock<parking_lot::Mutex<HashMap<PathBuf, (usize, u64)>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// O destino do host mudou ou o daemon foi removido (R2, gate do #518): o
/// próximo [`forward_in`] deste socket local não herda o forward de pé, e
/// refaz `cancel` + `forward`. Os valores velhos seguem válidos para o
/// próprio cancel, que não toca no registro novo.
pub(crate) fn invalidate(local: &Path) {
    registry().lock().remove(local);
}

fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

pub(crate) fn forward_in(
    make: &dyn Fn() -> Command,
    dir: &Path,
    host: &str,
    alias: &str,
    remote: &str,
) -> Result<StreamForward, StreamForwardError> {
    validate_remote_socket(remote)?;
    private_dir(dir)?;
    let mut fwd = StreamForward {
        alias: alias.to_string(),
        local: local_socket_path(dir, host, alias, remote)?,
        remote: remote.to_string(),
        generation: 0,
    };
    let mut registry = registry().lock();
    if let Some((count, generation)) = registry.get_mut(&fwd.local) {
        if *count > 0 && is_socket(&fwd.local) {
            *count += 1;
            fwd.generation = *generation;
            return Ok(fwd);
        }
    }
    // Um master que sobreviveu ao app ainda tem este forward registrado, e
    // aceitaria o novo como repetido sem religar o arquivo apagado abaixo.
    let _ = control(make, "cancel", &fwd);
    remove_stale_socket(dir, &fwd.local)?;
    let out = control(make, "forward", &fwd)?;
    if out.status.success() {
        // Arquivo sumido com referências vivas: elas voltam a valer com o
        // forward refeito, e continuam contadas.
        let entry = registry
            .entry(fwd.local.clone())
            .or_insert((0, next_generation()));
        entry.0 += 1;
        fwd.generation = entry.1;
        Ok(fwd)
    } else {
        Err(classify_failure(&out.stderr))
    }
}

pub(crate) fn cancel_in(
    make: &dyn Fn() -> Command,
    dir: &Path,
    fwd: StreamForward,
) -> Result<(), StreamForwardError> {
    let mut registry = registry().lock();
    match registry.get_mut(&fwd.local) {
        // Um registro mais novo (depois do `invalidate`): não é deste valor.
        Some((_, generation)) if *generation != fwd.generation => return Ok(()),
        Some((count, _)) if *count > 1 => {
            *count -= 1;
            return Ok(());
        }
        _ => {
            registry.remove(&fwd.local);
        }
    }
    // Master que já caiu levou o forward junto: o arquivo é o que resta.
    control(make, "cancel", &fwd)?;
    remove_stale_socket(dir, &fwd.local)
}

/// A pasta privada do daemon local, onde o socket encaminhado mora.
pub(crate) fn daemon_dir() -> Result<PathBuf, StreamForwardError> {
    crate::daemon::resolve_daemon_socket_path()
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| StreamForwardError::LocalSocket {
            reason: "socket do daemon sem pasta".into(),
        })
}

/// Encaminha `remote` (o `socket` do `_remote ensure`) no master de `alias`
/// (do host `host`, o id do registro) para um socket local na pasta privada
/// do daemon.
pub fn stream_forward(
    host: &str,
    alias: &str,
    remote: &str,
) -> Result<StreamForward, StreamForwardError> {
    crate::ssh::command::require_session_if_password(alias).map_err(StreamForwardError::Session)?;
    forward_in(
        &crate::ssh::command::std_command,
        &daemon_dir()?,
        host,
        alias,
        remote,
    )
}

/// Solta esta referência; a última desfaz o encaminhamento e apaga o socket
/// local.
pub fn cancel_stream_forward(fwd: StreamForward) -> Result<(), StreamForwardError> {
    cancel_in(&crate::ssh::command::std_command, &daemon_dir()?, fwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Pasta privada curta: o `TMPDIR` do macOS sozinho já come metade do
    /// `sun_path`.
    fn short_dir() -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix("tsf")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn argv_e_o_dos_tuneis_com_socket_dos_dois_lados() {
        assert_eq!(
            control_args(
                "forward",
                "vps",
                Path::new("/tmp/tyba/remote-00.sock"),
                "/run/user/1000/tyba/daemon-v6-2.0.0.sock"
            ),
            vec![
                "-O",
                "forward",
                "-L",
                "/tmp/tyba/remote-00.sock:/run/user/1000/tyba/daemon-v6-2.0.0.sock",
                "--",
                "vps"
            ]
        );
    }

    #[test]
    fn socket_remoto_so_absoluto_e_sem_separador_nem_espaco() {
        assert!(validate_remote_socket("/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock").is_ok());
        for evil in [
            "",
            "relativo/daemon.sock",
            "/tmp/a:b.sock",
            "/tmp/a b.sock",
            "/tmp/a\tb.sock",
            "/tmp/a\nb.sock",
            "/tmp/a.sock\n",
            "/tmp/a\0b",
            "localhost:22",
            "/tmp/%u/daemon.sock",
            "/tmp/${HOME}/daemon.sock",
            "/tmp/$USER.sock",
            "/tmp/a\\'; touch x; '.sock",
            "/tmp/a'b.sock",
            "/tmp/a\\b.sock",
        ] {
            assert!(
                matches!(
                    validate_remote_socket(evil),
                    Err(StreamForwardError::InvalidRemoteSocket { .. })
                ),
                "{evil:?} quebraria a -L"
            );
        }
    }

    #[test]
    fn nome_local_e_fixo_por_host_e_socket() {
        let a = local_name("h1", "vps", "/tmp/x.sock");
        assert_eq!(a, local_name("h1", "vps", "/tmp/x.sock"));
        assert_ne!(a, local_name("h1", "outro", "/tmp/x.sock"));
        assert_ne!(a, local_name("h1", "vps", "/tmp/y.sock"));
        // Outro host com o mesmo alias (o A renomeado, o B com o alias antigo).
        assert_ne!(a, local_name("h2", "vps", "/tmp/x.sock"));
        assert_eq!(a.len(), "remote-".len() + 16 + ".sock".len());
    }

    #[test]
    fn caminho_que_nao_cabe_no_sun_path_falha_com_motivo() {
        let max = sun_path_max();
        assert!(max == 104 || max == 108, "{max}");
        let name_len = local_name("h1", "vps", "/r.sock").len() + 1;
        let fits = PathBuf::from(format!("/{}", "a".repeat(max - 2 - name_len)));
        let path = local_socket_path(&fits, "h1", "vps", "/r.sock").unwrap();
        assert_eq!(path.as_os_str().len(), max - 1, "o último byte é o NUL");

        let long = PathBuf::from(format!("/{}", "a".repeat(max - 1 - name_len)));
        let err = local_socket_path(&long, "h1", "vps", "/r.sock").unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, StreamForwardError::LocalSocket { .. }));
        assert!(msg.contains("no máximo"), "{msg}");
    }

    #[test]
    fn pasta_local_com_separador_e_recusada() {
        assert!(matches!(
            local_socket_path(Path::new("/tmp/a:b"), "h1", "vps", "/r.sock"),
            Err(StreamForwardError::LocalSocket { .. })
        ));
    }

    #[test]
    fn pasta_local_com_expansao_do_ssh_e_recusada() {
        for dir in ["/tmp/%u", "/tmp/$HOME", "/tmp/${X}"] {
            assert!(
                matches!(
                    local_socket_path(Path::new(dir), "h1", "vps", "/r.sock"),
                    Err(StreamForwardError::LocalSocket { .. })
                ),
                "{dir}: o ssh expandiria e criaria outro caminho"
            );
        }
    }

    #[test]
    fn falha_do_ssh_vira_failed_com_motivo() {
        let other = b"mux_client_forward: forwarding request failed: Port forwarding failed\n\
                      muxclient: master forward request failed\n";
        match classify_failure(other) {
            StreamForwardError::Failed { detail } => {
                assert!(detail.contains("Port forwarding failed"), "{detail}")
            }
            e => panic!("{e:?}"),
        }
        match classify_failure(b"") {
            StreamForwardError::Failed { detail } => assert!(!detail.is_empty()),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn socket_velho_e_apagado_e_o_resto_fica() {
        let dir = short_dir();
        let path = dir.path().join("remote-x.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        remove_stale_socket(dir.path(), &path).unwrap();
        assert!(std::fs::symlink_metadata(&path).is_err());
        remove_stale_socket(dir.path(), &path).unwrap();

        let target = dir.path().join("alvo");
        std::fs::write(&target, "fica").unwrap();
        let link = dir.path().join("remote-l.sock");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(remove_stale_socket(dir.path(), &link).is_err());
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "symlink não se apaga"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "fica");

        assert!(remove_stale_socket(dir.path(), &target).is_err());
        assert!(target.exists(), "arquivo comum não se apaga");

        let outside = std::os::unix::net::UnixListener::bind(dir.path().join("fora.sock")).unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(remove_stale_socket(&sub, &dir.path().join("fora.sock")).is_err());
        assert!(
            dir.path().join("fora.sock").exists(),
            "fora da pasta não se toca"
        );
        drop(outside);
    }

    /// `ssh` falso: grava cada argv numa linha e responde `forward` com o
    /// corpo dado.
    struct FakeSsh {
        bin: tempfile::TempDir,
        script: PathBuf,
    }

    impl FakeSsh {
        fn new(on_forward: &str) -> Self {
            let bin = tempfile::tempdir().unwrap();
            let script = bin.path().join("ssh");
            let log = bin.path().join("argv");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\n\
                     echo \"$@\" >> {log}\n\
                     [ \"$2\" = forward ] || exit 0\n\
                     {on_forward}\n",
                    log = log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { bin, script }
        }

        fn make(&self) -> impl Fn() -> Command + '_ {
            move || Command::new(&self.script)
        }

        fn argv(&self) -> Vec<String> {
            std::fs::read_to_string(self.bin.path().join("argv"))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect()
        }
    }

    const REMOTE: &str = "/tmp/tyba-channel-1000/daemon-v6-2.0.0.sock";

    #[test]
    fn forward_limpa_o_velho_encaminha_e_cancel_apaga() {
        let ssh = FakeSsh::new("exit 0");
        let dir = short_dir();
        let stale = local_socket_path(dir.path(), "h1", "vps", REMOTE).unwrap();
        let _old = std::os::unix::net::UnixListener::bind(&stale).unwrap();

        let fwd = forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap();
        assert_eq!(fwd.local, stale);
        assert!(std::fs::symlink_metadata(&stale).is_err(), "o velho saiu");
        let spec = format!("-L {}:{REMOTE} -- vps", stale.display());
        assert_eq!(
            ssh.argv(),
            vec![format!("-O cancel {spec}"), format!("-O forward {spec}")]
        );

        let _new = std::os::unix::net::UnixListener::bind(&fwd.local).unwrap();
        let local = fwd.local.clone();
        cancel_in(&ssh.make(), dir.path(), fwd).unwrap();
        assert!(std::fs::symlink_metadata(&local).is_err());
        assert_eq!(ssh.argv().last().unwrap(), &format!("-O cancel {spec}"));
    }

    #[test]
    fn forward_recusado_nao_entra_na_contagem() {
        let ssh = FakeSsh::new("echo 'muxclient: master forward request failed' >&2\nexit 255");
        let dir = short_dir();
        let err = forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap_err();
        assert!(matches!(err, StreamForwardError::Failed { .. }), "{err:?}");
        let local = local_socket_path(dir.path(), "h1", "vps", REMOTE).unwrap();
        assert!(!registry().lock().contains_key(&local));
    }

    /// O `-O forward` falso faz o que o master faz: liga o socket local.
    const BIND_LOCAL: &str = "python3 -c 'import socket,sys; \
        socket.socket(socket.AF_UNIX).bind(sys.argv[1])' \"${4%%:*}\"";

    #[test]
    fn dois_pedidos_dividem_o_forward_e_so_o_ultimo_desfaz() {
        let ssh = FakeSsh::new(BIND_LOCAL);
        let dir = short_dir();
        let a = forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap();
        let b = forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap();
        let local = a.local.clone();
        assert_eq!(a, b);
        assert_eq!(
            ssh.argv()
                .iter()
                .filter(|l| l.starts_with("-O forward"))
                .count(),
            1,
            "o segundo reusa o que está de pé"
        );

        cancel_in(&ssh.make(), dir.path(), a).unwrap();
        assert!(
            is_socket(&local),
            "o primeiro cancel não derruba o do outro"
        );
        assert_eq!(ssh.argv().len(), 2, "nem chama o ssh");

        cancel_in(&ssh.make(), dir.path(), b).unwrap();
        assert!(std::fs::symlink_metadata(&local).is_err());
        assert!(ssh.argv().last().unwrap().starts_with("-O cancel"));
        assert!(!registry().lock().contains_key(&local));
    }

    /// Depois do `invalidate` (host esquecido), o próximo pedido não herda o
    /// forward de pé: refaz `cancel` + `forward`. O cancel do valor velho não
    /// derruba o novo.
    #[test]
    fn invalidado_nao_e_herdado_e_o_cancel_velho_nao_derruba_o_novo() {
        let ssh = FakeSsh::new(BIND_LOCAL);
        let dir = short_dir();
        let old = forward_in(&ssh.make(), dir.path(), "h1", "vps2", REMOTE).unwrap();
        let local = old.local.clone();
        invalidate(&local);

        let new = forward_in(&ssh.make(), dir.path(), "h1", "vps2", REMOTE).unwrap();
        assert_eq!(
            ssh.argv()
                .iter()
                .filter(|l| l.starts_with("-O forward"))
                .count(),
            2,
            "o novo encaminhou de novo"
        );
        let calls = ssh.argv().len();
        cancel_in(&ssh.make(), dir.path(), old).unwrap();
        assert_eq!(ssh.argv().len(), calls, "o cancel velho nem chama o ssh");
        assert!(is_socket(&local), "o forward novo segue de pé");

        cancel_in(&ssh.make(), dir.path(), new).unwrap();
        assert!(std::fs::symlink_metadata(&local).is_err());
        assert!(!registry().lock().contains_key(&local));
    }

    /// A cancela, B cancela, A apaga, A encaminha, B apaga, B encaminha: sem
    /// a contagem, os dois recebiam Ok sem arquivo. Com ela, todo Ok tem o
    /// socket de pé até o cancel do próprio dono.
    #[test]
    fn pedidos_concorrentes_nunca_recebem_ok_sem_socket() {
        let ssh = FakeSsh::new(BIND_LOCAL);
        let dir = short_dir();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..5 {
                        let fwd = forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap();
                        assert!(is_socket(&fwd.local), "Ok sem socket");
                        std::thread::yield_now();
                        assert!(is_socket(&fwd.local), "o outro desfez o meu");
                        cancel_in(&ssh.make(), dir.path(), fwd).unwrap();
                    }
                });
            }
        });
        let local = local_socket_path(dir.path(), "h1", "vps", REMOTE).unwrap();
        assert!(std::fs::symlink_metadata(&local).is_err());
        assert!(!registry().lock().contains_key(&local));
    }

    #[test]
    fn socket_remoto_invalido_nem_chama_o_ssh() {
        let ssh = FakeSsh::new("exit 0");
        let dir = short_dir();
        assert!(forward_in(&ssh.make(), dir.path(), "h1", "vps", "/tmp/a:b").is_err());
        assert!(ssh.argv().is_empty());
    }

    #[test]
    fn pasta_aberta_a_outros_e_apertada_antes_de_encaminhar() {
        let ssh = FakeSsh::new("exit 0");
        let dir = short_dir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        forward_in(&ssh.make(), dir.path(), "h1", "vps", REMOTE).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
