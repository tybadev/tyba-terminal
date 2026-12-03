//! As ações da tela do R1 (quadro RemotoR1): conferir, instalar com
//! consentimento, remover do servidor, e a oferta no login de uma sessão
//! integrada. Tudo grava em [`super::state`] e avisa o webview por
//! [`EVENT_CHANGED`]; a tela só mostra.
//!
//! Regras que valem aqui (changelog de `features/remoto`):
//! - o sha256 esperado é só o compilado no app ([`super::bundle::expected`]);
//! - `Unsafe` para e avisa, nunca sobrescreve nem apaga;
//! - texto do host em erro passa pela redação antes da tela;
//! - nada que o host diz (pid) aciona algo local: as sessões do "Remover"
//!   param pelo protocolo do daemon, por id.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use super::bundle;
use super::hello_list::{self, Reached};
use super::install::{self, Installed};
use super::locate::{self, Located, Target};
use super::state::{self, Checked, Consent, Daemon, HostDaemon, Offer};
use crate::error::AppError;
use crate::session::store::Store;
use crate::session::SessionId;

/// Uma sessão integrada logou num host sem o daemon desta versão, e o dono
/// ainda não respondeu: o cartão de consentimento no pane.
pub const EVENT_OFFER: &str = "remote-daemon://offer";
/// O estado de um host mudou (conferência, instalação, remoção, escolha).
pub const EVENT_CHANGED: &str = "remote-daemon://changed";

#[derive(Debug, Clone, Serialize)]
pub struct OfferEvent {
    pub session_id: SessionId,
    pub host_id: String,
    pub target: Target,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangedEvent {
    pub host_id: String,
    pub daemon: HostDaemon,
    /// A sessão em cujo pane a instalação automática ("Sempre") aconteceu:
    /// o cartão de resultado (quadro 3) aparece nela.
    pub installed_in: Option<SessionId>,
}

/// "Instalar" (esta versão) ou "Sempre neste host".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Once,
    Always,
}

/// "Agora não" não grava nada; estas são as escolhas que ficam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetConsent {
    /// "Permitir" (desfaz o "Nunca").
    Ask,
    /// "Nunca neste host".
    Never,
}

/// Uma ação por host de cada vez: dois cliques não instalam duas vezes.
#[derive(Debug)]
struct Busy(String);

static BUSY: parking_lot::Mutex<Option<HashSet<String>>> = parking_lot::Mutex::new(None);

impl Busy {
    fn take(host_id: &str) -> Result<Self, AppError> {
        let mut busy = BUSY.lock();
        if !busy
            .get_or_insert_with(HashSet::new)
            .insert(host_id.to_string())
        {
            return Err(AppError::new("remote.busy"));
        }
        Ok(Self(host_id.to_string()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Some(set) = BUSY.lock().as_mut() {
            set.remove(&self.0);
        }
    }
}

fn store_err(e: String) -> AppError {
    AppError::new("remote.state_failed").with("detail", e)
}

fn redacted(text: &str) -> String {
    crate::session::redact::redact(text).into_owned()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn changed(app: &AppHandle, host_id: &str, daemon: &HostDaemon, installed_in: Option<SessionId>) {
    let _ = app.emit(
        EVENT_CHANGED,
        ChangedEvent {
            host_id: host_id.to_string(),
            daemon: daemon.clone(),
            installed_in,
        },
    );
}

fn record(store: &Store, host_id: &str, daemon: Daemon) -> Result<HostDaemon, AppError> {
    state::update(store, host_id, |h| {
        h.checked = Some(Checked {
            at_ms: now_ms(),
            daemon,
        })
    })
    .map_err(store_err)
}

fn conference(store: &Store, host_id: &str, alias: &str) -> Result<HostDaemon, AppError> {
    let result = hello_list::hello_list(alias, &bundle::expected);
    record(store, host_id, Daemon::from_hello(&result))
}

/// "Conferir de novo": `locate` e, com o binário conferido, `hello`+`list`.
pub fn check(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    let out = conference(store, host_id, alias)?;
    changed(app, host_id, &out, None);
    Ok(out)
}

/// Põe o binário desta versão (se falta) e confere. `Unsafe`,
/// `Unsupported` e `NoHashTool` só se registram: nada é tocado.
fn install_and_check(
    store: &Store,
    host_id: &str,
    alias: &str,
    resource_dir: &Path,
) -> Result<HostDaemon, AppError> {
    let located = locate::locate(alias, &bundle::expected).map_err(|e| match e {
        locate::LocateError::Session(err) => err,
        other => AppError::new("remote.locate_failed").with("detail", redacted(&other.to_string())),
    })?;
    let target = match &located {
        Located::Ready { .. } => None,
        Located::Missing { target } | Located::Mismatch { target, .. } => Some(*target),
        _ => return record(store, host_id, Daemon::from_located(&located)),
    };
    if let Some(target) = target {
        // O `locate` só dá `Missing`/`Mismatch` para alvo com hash compilado.
        let (Some(sha), Some(binary)) = (
            bundle::expected(target),
            bundle::binary(resource_dir, target),
        ) else {
            return Err(AppError::new("remote.unsupported_target"));
        };
        match install::install(alias, target, &binary, sha) {
            Ok(Installed::Installed { .. } | Installed::AlreadyReady { .. }) => {}
            Ok(Installed::Refused(other)) => {
                return record(store, host_id, Daemon::from_located(&other))
            }
            Err(e) => {
                let detail = redacted(&e.to_string());
                record(
                    store,
                    host_id,
                    Daemon::Failed {
                        detail: detail.clone(),
                    },
                )?;
                return Err(AppError::new("remote.install_failed").with("detail", detail));
            }
        }
    }
    conference(store, host_id, alias)
}

/// "Instalar" / "Sempre neste host" (cartão do pane ou linha do host): o
/// clique é o consentimento, gravado antes de qualquer coisa ir ao host.
pub fn install(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
    choice: Choice,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    let consent = match choice {
        Choice::Once => Consent::Version {
            version: tyba_ptyd::VERSION.to_string(),
        },
        Choice::Always => Consent::Always,
    };
    state::update(store, host_id, |h| h.consent = consent).map_err(store_err)?;
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| AppError::new("remote.install_failed").with("detail", e.to_string()))?;
    let out = install_and_check(store, host_id, alias, &resource_dir);
    if let Ok(daemon) = &out {
        changed(app, host_id, daemon, None);
    }
    out
}

/// Apaga `~/.tyba/remote-server` sem seguir symlink: `~/.tyba` ou a pasta
/// como link recusa (o `locate` já recusou cadeia de outro dono). Uma linha
/// sem aspas simples nem barra invertida, como os outros scripts do R1.
const REMOVE_SCRIPT: &str = "case $HOME in /*) ;; *) exit 3;; esac; \
t=\"$HOME/.tyba\"; d=\"$t/remote-server\"; \
if [ -L \"$t\" ] || [ -L \"$d\" ]; then exit 4; fi; \
if [ ! -e \"$d\" ]; then exit 0; fi; \
if [ ! -d \"$d\" ]; then exit 5; fi; \
exec rm -rf -- \"$d\"";

fn remove_command() -> String {
    format!(
        "sh -c {} tyba-remove",
        crate::files::remote::sftpwire::sh_quote(REMOVE_SCRIPT)
    )
}

/// "Remover do servidor": encerra as sessões do daemon (pelo protocolo, por
/// id), apaga a pasta da instalação e zera o consentimento (escolha 8). Sem
/// conseguir falar com o daemon que está lá, nada é apagado.
pub fn remove(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    match hello_list::kill_all(alias, &bundle::expected) {
        Ok(Reached::NotReady(located @ Located::Unsafe { .. })) => {
            let out = record(store, host_id, Daemon::from_located(&located))?;
            changed(app, host_id, &out, None);
            return Err(AppError::new("remote.unsafe"));
        }
        Ok(_) => {}
        Err(e) => return Err(e.to_app_error()),
    }
    locate::run_in(
        &crate::ssh::command::std_command,
        alias,
        &remove_command(),
        locate::DEADLINE,
    )
    .map_err(|e| AppError::new("remote.remove_failed").with("detail", redacted(&e.to_string())))?;
    let out = state::update(store, host_id, |h| {
        h.consent = Consent::Ask;
        h.checked = Some(Checked {
            at_ms: now_ms(),
            daemon: Daemon::Missing,
        });
    })
    .map_err(store_err)?;
    changed(app, host_id, &out, None);
    Ok(out)
}

/// "Nunca neste host" / "Permitir".
pub fn set_consent(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    to: SetConsent,
) -> Result<HostDaemon, AppError> {
    let out = state::update(store, host_id, |h| {
        h.consent = match to {
            SetConsent::Ask => Consent::Ask,
            SetConsent::Never => Consent::Never,
        }
    })
    .map_err(store_err)?;
    changed(app, host_id, &out, None);
    Ok(out)
}

/// "Não avisar de novo em <host>".
pub fn quiet_installed(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
) -> Result<HostDaemon, AppError> {
    let out = state::update(store, host_id, |h| h.quiet_installed = true).map_err(store_err)?;
    changed(app, host_id, &out, None);
    Ok(out)
}

/// As sessões cujo primeiro login já passou por aqui: religar (queda e volta
/// do Cano) não pergunta de novo; "Agora não" pergunta na próxima sessão.
static SEEN: parking_lot::Mutex<Option<HashSet<SessionId>>> = parking_lot::Mutex::new(None);

fn first_login(id: SessionId) -> bool {
    SEEN.lock().get_or_insert_with(HashSet::new).insert(id)
}

/// O login de uma sessão integrada (`SessionKind::Ssh`): com "Nunca", nada;
/// senão `locate` em segundo plano e, faltando o daemon desta versão, o
/// cartão de consentimento (ou a instalação, com "Sempre"/"Instalar" desta
/// versão). Nunca bloqueia nem escreve no PTY.
pub fn on_login(app: &AppHandle, store: &Arc<Store>, session_id: SessionId, host_id: &str) {
    if !first_login(session_id) {
        return;
    }
    let consent = state::load(store)
        .get(host_id)
        .map(|h| h.consent.clone())
        .unwrap_or_default();
    let offer = consent.offer(tyba_ptyd::VERSION);
    if offer == Offer::Quiet {
        return;
    }
    let app = app.clone();
    let store = Arc::clone(store);
    let host_id = host_id.to_string();
    let _ = std::thread::Builder::new()
        .name("remote-daemon-offer".into())
        .spawn(move || offer_on_login(&app, &store, session_id, &host_id, offer));
}

fn offer_on_login(
    app: &AppHandle,
    store: &Store,
    session_id: SessionId,
    host_id: &str,
    offer: Offer,
) {
    let Some(alias) = store
        .load_hosts()
        .ok()
        .and_then(|hosts| hosts.into_iter().find(|h| h.id == host_id).map(|h| h.alias))
    else {
        return;
    };
    let Ok(_busy) = Busy::take(host_id) else {
        return;
    };
    let Ok(located) = locate::locate(&alias, &bundle::expected) else {
        return;
    };
    let target = match &located {
        Located::Missing { target } | Located::Mismatch { target, .. } => *target,
        Located::Ready { .. } => {
            // Mantém o detalhe da última conferência; só registra quem não
            // tinha o daemon como instalado.
            let had = state::load(store)
                .get(host_id)
                .and_then(|h| h.checked.clone())
                .is_some_and(|c| matches!(c.daemon, Daemon::Installed { .. }));
            if !had {
                if let Ok(out) = record(store, host_id, Daemon::from_located(&located)) {
                    changed(app, host_id, &out, None);
                }
            }
            return;
        }
        _ => {
            if let Ok(out) = record(store, host_id, Daemon::from_located(&located)) {
                changed(app, host_id, &out, None);
            }
            return;
        }
    };
    let Ok(out) = record(store, host_id, Daemon::Missing) else {
        return;
    };
    changed(app, host_id, &out, None);
    match offer {
        Offer::Ask => {
            let _ = app.emit(
                EVENT_OFFER,
                OfferEvent {
                    session_id,
                    host_id: host_id.to_string(),
                    target,
                },
            );
        }
        Offer::Install => {
            let Ok(resource_dir) = app.path().resource_dir() else {
                return;
            };
            if let Ok(out) = install_and_check(store, host_id, &alias, &resource_dir) {
                let pane = (!out.quiet_installed).then_some(session_id);
                changed(app, host_id, &out, pane);
            }
        }
        Offer::Quiet => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::Command;

    fn run_remove(home: &Path) -> std::process::ExitStatus {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .env("HOME", home)
            .status()
            .unwrap()
    }

    #[test]
    fn script_de_remover_atravessa_qualquer_shell_de_login() {
        assert!(!REMOVE_SCRIPT.contains(['\'', '\\', '\n']));
        assert_eq!(
            remove_command(),
            format!("sh -c '{REMOVE_SCRIPT}' tyba-remove")
        );
        // A pasta que o script apaga é a da instalação.
        assert!(REMOVE_SCRIPT.contains("$HOME/.tyba\"; d=\"$t/remote-server\""));
        assert_eq!(locate::REMOTE_INSTALL_DIR, ".tyba/remote-server");
    }

    #[test]
    fn remover_apaga_so_a_pasta_da_instalacao() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(locate::REMOTE_INSTALL_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tyba-ptyd-9.9.9"), b"x").unwrap();
        std::fs::write(dir.join("tyba-ptyd-9.9.8"), b"x").unwrap();
        std::fs::write(home.path().join(".tyba/outra-coisa"), b"fica").unwrap();

        assert!(run_remove(home.path()).success());
        assert!(!dir.exists());
        assert!(home.path().join(".tyba/outra-coisa").exists());
        // Já removido: sucesso, nada a fazer.
        assert!(run_remove(home.path()).success());
    }

    #[test]
    fn remover_nao_segue_symlink() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let victim = elsewhere.path().join("remote-server");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("importante"), b"x").unwrap();

        symlink(elsewhere.path(), home.path().join(".tyba")).unwrap();
        assert_eq!(run_remove(home.path()).code(), Some(4));
        assert!(victim.join("importante").exists());

        std::fs::remove_file(home.path().join(".tyba")).unwrap();
        std::fs::create_dir(home.path().join(".tyba")).unwrap();
        std::fs::set_permissions(
            home.path().join(".tyba"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        symlink(&victim, home.path().join(locate::REMOTE_INSTALL_DIR)).unwrap();
        assert_eq!(run_remove(home.path()).code(), Some(4));
        assert!(victim.join("importante").exists());
    }

    #[test]
    fn home_relativo_recusa() {
        let status = Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .env("HOME", "relativo")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(3));
    }

    #[test]
    fn uma_acao_por_host_de_cada_vez() {
        let first = Busy::take("host-busy").unwrap();
        assert_eq!(Busy::take("host-busy").unwrap_err().code, "remote.busy");
        assert!(Busy::take("outro-host").is_ok());
        drop(first);
        assert!(Busy::take("host-busy").is_ok());
    }

    #[test]
    fn so_o_primeiro_login_da_sessao_oferece() {
        let id = SessionId::new_v4();
        assert!(first_login(id));
        assert!(!first_login(id));
        assert!(first_login(SessionId::new_v4()));
    }
}
