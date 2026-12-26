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
//!   param pelo protocolo do daemon, por id;
//! - toda gravação de estado avisa o webview ([`Notify`]).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use super::bundle;
use super::hello_list::{self, HelloList, HelloListError, Killed, Reached};
use super::hooks::{self, Element, HooksInstalled, HooksLocated};
use super::install::{self, Installed};
use super::locate::{self, LocateError, Located, Target};
use super::state::{self, Checked, Consent, Daemon, HostDaemon, Offer};
use crate::error::AppError;
use crate::session::store::Store;
use crate::session::{RemoteInstall, SessionId};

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

/// Quem fica sabendo de cada gravação: `(host_id, estado, installed_in)`.
/// Em produção, o [`EVENT_CHANGED`] para o webview.
pub(crate) type Notify<'a> = &'a dyn Fn(&str, &HostDaemon, Option<SessionId>);

/// A fase da instalação do agente no connect (quadro S5), para as abas do
/// host. Em produção, [`crate::session::SessionManager::set_remote_install`].
pub(crate) type Phase<'a> = &'a dyn Fn(Option<RemoteInstall>);

fn webview<R: tauri::Runtime>(
    app: &AppHandle<R>,
) -> impl Fn(&str, &HostDaemon, Option<SessionId>) + '_ {
    move |host_id, daemon, installed_in| {
        let _ = app.emit(
            EVENT_CHANGED,
            ChangedEvent {
                host_id: host_id.to_string(),
                daemon: daemon.clone(),
                installed_in,
            },
        );
    }
}

/// A única porta de gravação: grava e avisa (gate do #512, item 4).
fn save(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    change: impl FnOnce(&mut HostDaemon),
) -> Result<HostDaemon, AppError> {
    let out = state::update(store, host_id, change).map_err(store_err)?;
    notify(host_id, &out, None);
    Ok(out)
}

fn record(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    daemon: Daemon,
) -> Result<HostDaemon, AppError> {
    save(store, notify, host_id, |h| {
        h.checked = Some(Checked {
            at_ms: now_ms(),
            daemon,
        })
    })
}

/// Por que a instalação não aconteceu.
pub(crate) enum InstallFail {
    /// O app não traz o binário (ou o hash) deste alvo.
    NoBundle,
    /// Falhou no host; o texto já redigido.
    Failed(String),
}

/// O que as ações fazem no host. Em produção, [`RealHost`]; nos testes, um
/// host de mentira que diz o que cada passo devolve.
pub(crate) trait Host {
    fn locate(&self) -> Result<Located, LocateError>;
    fn install(&self, target: Target) -> Result<Installed, InstallFail>;
    /// As pastas de hooks do guarda-corpo (`pre-push`) e do agente, só leitura.
    fn locate_hooks(&self) -> Result<HooksLocated, LocateError>;
    /// Põe as pastas de hooks e do agente desta versão, conferidas como o binário.
    fn install_hooks(&self) -> Result<HooksInstalled, InstallFail>;
    fn hello_list(&self) -> Result<HelloList, HelloListError>;
    fn kill_all(&self, confirmed: &[Uuid]) -> Result<Reached<Killed>, HelloListError>;
    fn remove_dir(&self) -> Result<(), AppError>;
    /// O daemon anterior (v7) vivo no host, se há (decisão 7). Só leitura;
    /// falha é "nenhum".
    fn previous(&self) -> Option<super::previous::PreviousDaemon>;
    /// Encerra as sessões `ids` do daemon anterior em `socket` pelo protocolo
    /// dele. Com as vivas diferentes das `ids`, nada morre e volta
    /// `remote.sessions_changed`.
    fn end_previous(&self, socket: &str, ids: &[Uuid]) -> Result<u32, AppError>;
}

pub(crate) struct RealHost<'a> {
    /// O id do registro: o forward local é do host, não só do alias.
    id: &'a str,
    alias: &'a str,
    resource_dir: Option<PathBuf>,
}

impl<'a> RealHost<'a> {
    fn new(app: &AppHandle, id: &'a str, alias: &'a str) -> Self {
        Self {
            id,
            alias,
            resource_dir: app.path().resource_dir().ok(),
        }
    }
}

impl Host for RealHost<'_> {
    fn locate(&self) -> Result<Located, LocateError> {
        locate::locate(self.alias, &bundle::expected)
    }

    fn install(&self, target: Target) -> Result<Installed, InstallFail> {
        // O `locate` só dá `Missing`/`Mismatch` para alvo com hash compilado.
        let (Some(sha), Some(binary)) = (
            bundle::expected(target),
            self.resource_dir
                .as_deref()
                .and_then(|dir| bundle::binary(dir, target)),
        ) else {
            return Err(InstallFail::NoBundle);
        };
        install::install(self.alias, target, &binary, sha)
            .map_err(|e| InstallFail::Failed(redacted(&e.to_string())))
    }

    fn locate_hooks(&self) -> Result<HooksLocated, LocateError> {
        hooks::locate_hooks(self.alias)
    }

    fn install_hooks(&self) -> Result<HooksInstalled, InstallFail> {
        hooks::install_hooks(self.alias).map_err(|e| InstallFail::Failed(redacted(&e.to_string())))
    }

    fn hello_list(&self) -> Result<HelloList, HelloListError> {
        hello_list::hello_list(self.id, self.alias, &bundle::expected)
    }

    fn kill_all(&self, confirmed: &[Uuid]) -> Result<Reached<Killed>, HelloListError> {
        hello_list::kill_all(self.id, self.alias, &bundle::expected, confirmed)
    }

    fn remove_dir(&self) -> Result<(), AppError> {
        locate::run_in(
            &crate::ssh::command::std_command,
            self.alias,
            &remove_command(),
            locate::DEADLINE,
        )
        .map(|_| ())
        .map_err(|e| AppError::new("remote.remove_failed").with("detail", redacted(&e.to_string())))
    }

    fn previous(&self) -> Option<super::previous::PreviousDaemon> {
        let path = locate::candidate_path(tyba_ptyd::VERSION)?;
        super::previous::find(self.alias, &path, locate::DEADLINE)
    }

    fn end_previous(&self, socket: &str, ids: &[Uuid]) -> Result<u32, AppError> {
        // O binário que vai rodar é o que o `locate` acabou de conferir
        // (sha256), como no `kill_all`.
        let failed = |detail: String| {
            AppError::new("remote.end_previous_failed").with("detail", redacted(&detail))
        };
        let path = match locate::locate(self.alias, &bundle::expected) {
            Ok(Located::Ready { path, .. }) => path,
            Ok(_) => return Err(failed("o binário desta versão no host não confere".into())),
            Err(e) => return Err(failed(e.to_string())),
        };
        super::previous::end(self.alias, &path, socket, ids, locate::DEADLINE)
    }
}

/// Erro de caminho, não do daemon: host de senha sem sessão, `ssh` que caiu
/// ou estourou o prazo, encaminhamento que não abriu. Não diz nada sobre o
/// host, então não sobrescreve a última conferência (gate do #512, item 5).
fn transient(e: &HelloListError) -> bool {
    matches!(
        e,
        HelloListError::Locate(
            LocateError::Session(_) | LocateError::Failed { .. } | LocateError::Timeout
        ) | HelloListError::Ensure(
            LocateError::Session(_) | LocateError::Failed { .. } | LocateError::Timeout
        ) | HelloListError::Forward(_)
    )
}

fn conference(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
) -> Result<HostDaemon, AppError> {
    let result = host.hello_list();
    if let Err(e) = &result {
        if transient(e) {
            return Err(e.to_app_error());
        }
    }
    // Com o daemon de pé, a instalação só está completa com a pasta de hooks
    // conferida: sem ela, "Instalar" completa.
    if let Ok(HelloList::Listed { sessions, .. }) = &result {
        let removable = Some(sessions.clone());
        match host.locate_hooks() {
            Ok(HooksLocated::Ready { .. }) => {}
            Ok(other) => {
                return record(
                    store,
                    notify,
                    host_id,
                    with_remove(from_hooks(&other), || removable),
                )
            }
            Err(
                e @ (LocateError::Session(_) | LocateError::Failed { .. } | LocateError::Timeout),
            ) => {
                return Err(
                    AppError::new("remote.locate_failed").with("detail", redacted(&e.to_string()))
                )
            }
            Err(e) => {
                let detail = redacted(&e.to_string());
                let failed = Daemon::Failed {
                    detail,
                    remove: removable,
                };
                return record(store, notify, host_id, failed);
            }
        }
    }
    let mut daemon = Daemon::from_hello(&result);
    // Instalado e conferido: o daemon anterior que segue vivo ao lado.
    if let Daemon::Installed { previous, .. } = &mut daemon {
        *previous = host.previous();
    }
    record(store, notify, host_id, daemon)
}

/// "Encerrar daemon anterior" (decisão 7), depois da confirmação: encerra
/// as sessões do daemon v7 que a última conferência achou, pelo protocolo
/// dele (o binário de lá só aceita um socket que ele mesmo acharia, e só
/// mata se as vivas forem as que a conferência viu), e confere de novo,
/// mesmo quando o encerramento falha. O daemon antigo sai sozinho quando fica sem sessão.
pub fn end_previous(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
) -> Result<HostDaemon, AppError> {
    end_previous_with(
        store,
        &webview(app),
        host_id,
        &RealHost::new(app, host_id, alias),
    )
}

pub(crate) fn end_previous_with(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    let (socket, ids) = match state::load(store)
        .get(host_id)
        .and_then(|h| h.checked.as_ref())
        .map(|c| &c.daemon)
    {
        Some(Daemon::Installed {
            previous: Some(p), ..
        }) => (p.socket.clone(), p.ids.clone()),
        _ => return Err(AppError::new("remote.no_previous")),
    };
    // Falhou ou as sessões mudaram: a conferência roda assim mesmo, para o
    // aviso não ficar velho, e o erro que volta é o do encerramento.
    let ended = host.end_previous(&socket, &ids);
    let conferred = conference(store, notify, host_id, host);
    ended?;
    conferred
}

/// A pasta de hooks que não está pronta, como a tela já sabe mostrar: elo da
/// cadeia comum ao binário vira o mesmo `Unsafe`; a pasta mexida, ou a pasta
/// ou um script inseguro, vira falha com o motivo (nada é tocado).
fn from_hooks(located: &HooksLocated) -> Daemon {
    match located {
        HooksLocated::Ready { .. } | HooksLocated::Missing => Daemon::Missing,
        // Pode estar em uso por uma sessão viva: nada a troca (gate do #516).
        HooksLocated::Mismatch { .. } => Daemon::Failed {
            detail: "a pasta de hooks ou do agente do TYBA no host foi mexida e não confere: nada foi tocado. Remova do servidor e instale de novo".into(),
            remove: None,
        },
        HooksLocated::NoHashTool => Daemon::NoHashTool,
        HooksLocated::Unsafe {
            element: Element::Chain(component),
            reason,
        } => Daemon::Unsafe {
            component: *component,
            reason: *reason,
        },
        HooksLocated::Unsafe { element, reason } => Daemon::Failed {
            detail: format!(
                "a pasta de hooks ou do agente do TYBA no host não se confere ({element:?}, {reason:?}): nada foi tocado"
            ),
            remove: None,
        },
    }
}

/// A falha só dos hooks, com o binário conferido: leva as sessões vivas para
/// o "Remover do servidor" da linha (decisão do gate do #516). Outro estado
/// passa igual.
fn with_remove(
    daemon: Daemon,
    sessions: impl FnOnce() -> Option<Vec<hello_list::RemoteSession>>,
) -> Daemon {
    match daemon {
        Daemon::Failed { detail, .. } => Daemon::Failed {
            detail,
            remove: sessions(),
        },
        other => other,
    }
}

/// As sessões do daemon, para a confirmação do "Remover": só se ele atende.
fn live_sessions(host: &dyn Host) -> Option<Vec<hello_list::RemoteSession>> {
    match host.hello_list() {
        Ok(HelloList::Listed { sessions, .. }) => Some(sessions),
        _ => None,
    }
}

pub(crate) fn check_with(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    conference(store, notify, host_id, host)
}

/// "Conferir de novo": `locate` e, com o binário conferido, `hello`+`list`.
pub fn check(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
) -> Result<HostDaemon, AppError> {
    check_with(
        store,
        &webview(app),
        host_id,
        &RealHost::new(app, host_id, alias),
    )
}

/// Põe o binário desta versão (se falta) e confere. `Unsafe`,
/// `Unsupported` e `NoHashTool` só se registram: nada é tocado.
fn install_and_check(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
) -> Result<HostDaemon, AppError> {
    let located = host.locate().map_err(|e| match e {
        LocateError::Session(err) => err,
        other => AppError::new("remote.locate_failed").with("detail", redacted(&other.to_string())),
    })?;
    let target = match &located {
        Located::Ready { .. } => None,
        Located::Missing { target } | Located::Mismatch { target, .. } => Some(*target),
        _ => return record(store, notify, host_id, Daemon::from_located(&located)),
    };
    if let Some(target) = target {
        match host.install(target) {
            Ok(Installed::Installed { .. } | Installed::AlreadyReady { .. }) => {}
            Ok(Installed::Refused(other)) => {
                return record(store, notify, host_id, Daemon::from_located(&other))
            }
            Err(InstallFail::NoBundle) => return Err(AppError::new("remote.unsupported_target")),
            Err(InstallFail::Failed(detail)) => {
                return install_failed(store, notify, host_id, detail, None)
            }
        }
    }
    // O guarda-corpo vai junto: sem a pasta de hooks conferida, a instalação
    // não terminou.
    // Daqui em diante o binário confere: uma falha dos hooks leva as
    // sessões para o "Remover".
    match host.install_hooks() {
        Ok(HooksInstalled::Installed { .. } | HooksInstalled::AlreadyReady { .. }) => {}
        Ok(HooksInstalled::Refused(other)) => {
            let daemon = with_remove(from_hooks(&other), || live_sessions(host));
            return record(store, notify, host_id, daemon);
        }
        Err(InstallFail::NoBundle) => return Err(AppError::new("remote.unsupported_target")),
        Err(InstallFail::Failed(detail)) => {
            let remove = live_sessions(host);
            return install_failed(store, notify, host_id, detail, remove);
        }
    }
    conference(store, notify, host_id, host)
}

fn install_failed(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    detail: String,
    remove: Option<Vec<hello_list::RemoteSession>>,
) -> Result<HostDaemon, AppError> {
    record(
        store,
        notify,
        host_id,
        Daemon::Failed {
            detail: detail.clone(),
            remove,
        },
    )?;
    Err(AppError::new("remote.install_failed").with("detail", detail))
}

pub(crate) fn install_with(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
    choice: Choice,
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    let consent = match choice {
        Choice::Once => Consent::Version {
            version: tyba_ptyd::VERSION.to_string(),
        },
        Choice::Always => Consent::Always,
    };
    save(store, notify, host_id, |h| h.consent = consent)?;
    install_and_check(store, notify, host_id, host)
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
    let sessions = &app.state::<crate::AppState>().sessions;
    install_then_clear(
        store,
        &webview(app),
        &|install| sessions.set_remote_install(app, host_id, install),
        host_id,
        &RealHost::new(app, host_id, alias),
        choice,
    )
}

/// O "Instalar" que deixa o daemon instalado tira das abas do host o
/// cartão de falha de um connect anterior (S5b).
pub(crate) fn install_then_clear(
    store: &Store,
    notify: Notify<'_>,
    phase: Phase<'_>,
    host_id: &str,
    host: &dyn Host,
    choice: Choice,
) -> Result<HostDaemon, AppError> {
    let out = install_with(store, notify, host_id, host, choice)?;
    if out
        .checked
        .as_ref()
        .is_some_and(|c| matches!(c.daemon, Daemon::Installed { .. }))
    {
        phase(None);
    }
    Ok(out)
}

/// Apaga o que há em `~/.tyba/remote-server` (binários, a pasta de hooks
/// deste build `$1` e a do agente `$2`, temporários), menos as pastas
/// `hooks-*` e `agent-*` de outros ids: o daemon de outra versão pode seguir
/// vivo com sessões que usam as dele (decisão do dono, re-gate do #516); a
/// sobra é inofensiva, e a pasta que
/// fica não vazia por causa dela não é erro. Sem seguir symlink: `~/.tyba`
/// ou a pasta como link recusa (o `locate` já recusou cadeia de outro dono),
/// com o motivo no stderr; uma entrada link é apagada como link. A escrita
/// (pastas 0500) só se abre no que vai ser apagado. Uma linha sem aspas
/// simples nem barra invertida, como os outros scripts do R1.
const REMOVE_SCRIPT: &str = "case $HOME in /*) ;; *) exit 3;; esac; \
t=\"$HOME/.tyba\"; d=\"$t/remote-server\"; \
if [ -L \"$t\" ] || [ -L \"$d\" ]; then echo \"~/.tyba ou ~/.tyba/remote-server é link simbólico: nada apagado\" >&2; exit 4; fi; \
if [ ! -e \"$d\" ]; then exit 0; fi; \
if [ ! -d \"$d\" ]; then echo \"~/.tyba/remote-server não é pasta: nada apagado\" >&2; exit 5; fi; \
r=0; \
for e in \"$d\"/* \"$d\"/.*; do \
n=${e##*/}; \
case $n in .|..) continue;; esac; \
if [ ! -e \"$e\" ] && [ ! -L \"$e\" ]; then continue; fi; \
case $n in hooks-*) if [ \"$n\" != \"$1\" ]; then continue; fi;; agent-*) if [ \"$n\" != \"$2\" ]; then continue; fi;; esac; \
if [ ! -L \"$e\" ] && [ -d \"$e\" ]; then find \"$e\" -type d -exec chmod u+w {} + ; fi; \
rm -rf -- \"$e\" || r=1; \
done; \
rmdir -- \"$d\" 2>/dev/null; \
exit $r";

/// `$1` e `$2` são os nomes das pastas de hooks e do agente deste build, as
/// únicas `hooks-*`/`agent-*` apagadas.
fn remove_command() -> String {
    use crate::files::remote::sftpwire::sh_quote;
    format!(
        "sh -c {} tyba-remove {} {}",
        sh_quote(REMOVE_SCRIPT),
        sh_quote(&own_hooks_dir()),
        sh_quote(&own_agent_dir())
    )
}

fn own_hooks_dir() -> String {
    hooks::HookSet::current().dir_name()
}

fn own_agent_dir() -> String {
    hooks::HookSet::agent().dir_name()
}

/// Esquece o consentimento e marca o host sem daemon (escolha 8).
fn reset(store: &Store, notify: Notify<'_>, host_id: &str) -> Result<HostDaemon, AppError> {
    save(store, notify, host_id, |h| {
        h.consent = Consent::Ask;
        h.checked = Some(Checked {
            at_ms: now_ms(),
            daemon: Daemon::Missing,
        });
    })
}

pub(crate) fn remove_with(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
    host: &dyn Host,
    confirmed: &[Uuid],
) -> Result<HostDaemon, AppError> {
    let _busy = Busy::take(host_id)?;
    let (v, app, socket, via, sessions) = match host.kill_all(confirmed) {
        Ok(Reached::Talked {
            out: Killed::Done(_),
            ..
        }) => {
            host.remove_dir()?;
            return reset(store, notify, host_id);
        }
        // As vivas não são as que a confirmação mostrou: nada parou. O
        // estado novo vai para a tela confirmar de novo.
        Ok(Reached::Talked {
            v,
            app,
            socket,
            via,
            out: Killed::Changed(sessions),
        }) => (v, app, socket, via, sessions),
        // Nada desta versão lá: só o estado volta ao começo.
        Ok(Reached::NotReady(Located::Missing { .. })) => return reset(store, notify, host_id),
        // Sem falar com um daemon conferido, nada é apagado.
        Ok(Reached::NotReady(located)) => {
            let code = match &located {
                Located::Unsafe { .. } => "remote.unsafe",
                _ => "remote.remove_refused",
            };
            record(store, notify, host_id, Daemon::from_located(&located))?;
            return Err(AppError::new(code));
        }
        Err(e) => return Err(e.to_app_error()),
    };
    // Falha dos hooks com o "Remover" na linha: continua falha, com as vivas
    // novas para a confirmação reabrir.
    let saved = state::load(store)
        .get(host_id)
        .and_then(|h| h.checked.clone())
        .map(|c| c.daemon);
    let daemon = match saved {
        Some(Daemon::Failed {
            detail,
            remove: Some(_),
        }) => Daemon::Failed {
            detail,
            remove: Some(sessions),
        },
        saved => {
            let mut daemon = Daemon::from_hello(&Ok(HelloList::Listed {
                v,
                app,
                socket,
                via,
                sessions,
            }));
            // O daemon anterior (v7) que a última conferência achou segue
            // lá: o aviso dele não some até a próxima conferência.
            if let (
                Daemon::Installed { previous, .. },
                Some(Daemon::Installed {
                    previous: was @ Some(_),
                    ..
                }),
            ) = (&mut daemon, saved)
            {
                *previous = was;
            }
            daemon
        }
    };
    record(store, notify, host_id, daemon)?;
    Err(AppError::new("remote.sessions_changed"))
}

/// "Remover do servidor": com as sessões vivas iguais às `confirmed` (as
/// que a confirmação mostrou), encerra todas pelo protocolo, por id, em
/// cada daemon desta versão, apaga a pasta da instalação e zera o
/// consentimento (escolha 8). Sem `Ready` e o kill feito, nada é apagado.
pub fn remove(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    alias: &str,
    confirmed: &[Uuid],
) -> Result<HostDaemon, AppError> {
    remove_in(
        app,
        store,
        host_id,
        &RealHost::new(app, host_id, alias),
        confirmed,
    )
}

/// [`remove`] com o host na mão (o teste passa o dele): o link do host é
/// esquecido antes de tudo.
pub(crate) fn remove_in<R: tauri::Runtime>(
    app: &AppHandle<R>,
    store: &Store,
    host_id: &str,
    host: &dyn Host,
    confirmed: &[Uuid],
) -> Result<HostDaemon, AppError> {
    forget_link(app, host_id);
    remove_with(store, &webview(app), host_id, host, confirmed)
}

/// "Nunca neste host" / "Permitir".
pub fn set_consent(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
    to: SetConsent,
) -> Result<HostDaemon, AppError> {
    save(store, &webview(app), host_id, |h| {
        h.consent = match to {
            SetConsent::Ask => Consent::Ask,
            SetConsent::Never => Consent::Never,
        }
    })
}

/// "Não avisar de novo em <host>".
pub fn quiet_installed(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
) -> Result<HostDaemon, AppError> {
    save(store, &webview(app), host_id, |h| h.quiet_installed = true)
}

pub(crate) fn forget_with(
    store: &Store,
    notify: Notify<'_>,
    host_id: &str,
) -> Result<(), AppError> {
    if state::forget(store, host_id).map_err(store_err)? {
        notify(host_id, &HostDaemon::default(), None);
    }
    Ok(())
}

/// Registro apagado, ou com outro destino: a entrada do host some e a tela
/// volta a "não conferido" (gate do #512, item 3).
pub fn forget<R: tauri::Runtime>(
    app: &AppHandle<R>,
    store: &Store,
    host_id: &str,
) -> Result<(), AppError> {
    forget_link(app, host_id);
    forget_with(store, &webview(app), host_id)
}

/// O link com o daemon do host (bloco 2 do R2) não sobrevive a "Remover do
/// servidor", a destino mudado nem a host apagado (gate do #518): sai do
/// registro, e o próximo `connect` confere binário e hooks de novo.
fn forget_link<R: tauri::Runtime>(app: &AppHandle<R>, host_id: &str) {
    if let Some(links) = app.try_state::<super::link::Links>() {
        links.forget(host_id);
    }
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
        .spawn(move || {
            let Some(alias) = store
                .load_hosts()
                .ok()
                .and_then(|hosts| hosts.into_iter().find(|h| h.id == host_id).map(|h| h.alias))
            else {
                return;
            };
            let emit_offer = |target| {
                let _ = app.emit(
                    EVENT_OFFER,
                    OfferEvent {
                        session_id,
                        host_id: host_id.clone(),
                        target,
                    },
                );
            };
            offer_on_login(
                &store,
                &webview(&app),
                &emit_offer,
                session_id,
                &host_id,
                &RealHost::new(&app, &host_id, &alias),
                offer,
            );
        });
}

pub(crate) fn offer_on_login(
    store: &Store,
    notify: Notify<'_>,
    emit_offer: &dyn Fn(Target),
    session_id: SessionId,
    host_id: &str,
    host: &dyn Host,
    offer: Offer,
) {
    let Ok(_busy) = Busy::take(host_id) else {
        return;
    };
    let Ok(located) = host.locate() else {
        return;
    };
    let target = match &located {
        Located::Missing { target } | Located::Mismatch { target, .. } => *target,
        Located::Ready { target, .. } => match host.locate_hooks() {
            // Binário pronto, pasta de hooks deste build faltando (instalação
            // de antes do R2, ou outro build): o mesmo caminho de
            // oferecer/instalar.
            Ok(HooksLocated::Missing) => *target,
            Ok(HooksLocated::Ready { .. }) => {
                ready_on_login(store, notify, host_id, &located);
                return;
            }
            Ok(other) => {
                let daemon = with_remove(from_hooks(&other), || live_sessions(host));
                let _ = record(store, notify, host_id, daemon);
                return;
            }
            Err(_) => return,
        },
        _ => {
            let _ = record(store, notify, host_id, Daemon::from_located(&located));
            return;
        }
    };
    if record(store, notify, host_id, Daemon::Missing).is_err() {
        return;
    }
    match offer {
        Offer::Ask => emit_offer(target),
        Offer::Install => {
            // A falha já foi gravada e avisada (`Failed`) no caminho.
            if let Ok(out) = install_and_check(store, notify, host_id, host) {
                if !out.quiet_installed {
                    notify(host_id, &out, Some(session_id));
                }
            }
        }
        Offer::Quiet => {}
    }
}

/// O `connect` do link de um host, com a migração da pasta do agente (SSH
/// fase 2, bloco 5): um host que já tinha binário e hooks prontos de antes
/// não tem a `agent-<id>`, e o link a exige (decisão 11).
pub fn connect_link(
    app: &AppHandle,
    store: &Store,
    links: &super::link::Links,
    host_id: &str,
    alias: &str,
) -> Result<Arc<super::link::Link>, super::link::LinkError> {
    let sessions = &app.state::<crate::AppState>().sessions;
    let phase = |install| sessions.set_remote_install(app, host_id, install);
    let link = connect_with(
        store,
        &webview(app),
        &phase,
        host_id,
        &RealHost::new(app, host_id, alias),
        &|| links.connect(host_id, alias),
    )?;
    // Ligou: uma falha de instalação de antes (S5b) não vale mais.
    phase(None);
    // O estado do agente dos PTYs deste host (SSH fase 2, bloco 7): antes de
    // qualquer `attach` pelo link.
    link.client()
        .set_agent_sink(super::agent_events::sink(app.clone(), host_id.to_string()));
    // A CLI remota dos PTYs deste host (fatia 5): também antes de qualquer
    // `attach`, que vai com `relay: true` a partir daqui.
    link.client().set_relay_sink(super::relay::sink(
        crate::relay_backend(app),
        host_id.to_string(),
        Arc::downgrade(link.client()),
    ));
    Ok(link)
}

/// Só a pasta do agente faltando (binário e `pre-push` prontos, que o link
/// confere antes): com o consentimento que já instala sozinho no login
/// (`Always`, ou `Version` desta), o mesmo [`install_and_check`] do login e
/// uma nova tentativa. Sem ele, ou com a pasta mexida, a tela do host passa
/// a mostrar o que falta ("Instalar", ou a falha com "Remover"), sem
/// esperar um "Conferir de novo".
///
/// `phase` (quadro S5) só ouve quando o connect de fato instala: `Installing`
/// antes, `Failed` com o motivo redigido, `None` quando a pasta ficou pronta.
pub(crate) fn connect_with<T>(
    store: &Store,
    notify: Notify<'_>,
    phase: Phase<'_>,
    host_id: &str,
    host: &dyn Host,
    connect: &dyn Fn() -> Result<T, super::link::LinkError>,
) -> Result<T, super::link::LinkError> {
    let err = match connect() {
        Ok(link) => return Ok(link),
        Err(err) => err,
    };
    let super::link::LinkError::AgentNotReady(located) = &err else {
        return Err(err);
    };
    // Outra ação no host (instalar, conferir, remover) já cuida do estado.
    let Ok(busy) = Busy::take(host_id) else {
        return Err(err);
    };
    let offer = state::load(store)
        .get(host_id)
        .map(|h| h.consent.clone())
        .unwrap_or_default()
        .offer(tyba_ptyd::VERSION);
    if *located == HooksLocated::Missing && offer == Offer::Install {
        // Antes de instalar, como no login: uma falha passageira no meio
        // (que não grava nada) não deixa a tela em "pronto".
        if record(store, notify, host_id, Daemon::Missing).is_err() {
            return Err(err);
        }
        // A falha já foi gravada e avisada (`Failed`) no caminho.
        phase(Some(RemoteInstall::Installing));
        let installed = install_and_check(store, notify, host_id, host);
        drop(busy);
        return match installed {
            // `Ok` também volta com a pasta recusada ou a conferência fora
            // de pronto: quem diz se ficou pronta é o connect de novo.
            Ok(_) => match connect() {
                Ok(link) => {
                    phase(None);
                    Ok(link)
                }
                Err(again) => {
                    phase(Some(install_failed_phase(&again.to_app_error())));
                    Err(again)
                }
            },
            Err(e) => {
                phase(Some(install_failed_phase(&e)));
                Err(err)
            }
        };
    }
    // Cada sonda de religação passa aqui: o estado só é gravado (e a tela
    // avisada) quando muda, e uma falha já gravada com as sessões do
    // "Remover" não refaz o `hello_list`.
    let saved = state::load(store)
        .get(host_id)
        .and_then(|h| h.checked.clone())
        .map(|c| c.daemon);
    let daemon = from_hooks(located);
    let known = match (&saved, &daemon) {
        (
            Some(Daemon::Failed {
                detail: was,
                remove: Some(_),
            }),
            Daemon::Failed { detail, .. },
        ) => was == detail,
        (_, Daemon::Failed { .. }) => false,
        (saved, daemon) => saved.as_ref() == Some(daemon),
    };
    if !known {
        let daemon = with_remove(daemon, || live_sessions(host));
        if saved.as_ref() != Some(&daemon) {
            let _ = record(store, notify, host_id, daemon);
        }
    }
    Err(err)
}

/// Teto do motivo da falha no cartão do S5b, em caracteres.
const INSTALL_DETAIL_MAX: usize = 512;

/// A fase de falha com o motivo do erro (já redigido) limpo para a tela:
/// sem caracteres de controle nem de direção/formato, que o host poderia
/// usar para forjar o texto, e cortado em [`INSTALL_DETAIL_MAX`].
fn install_failed_phase(e: &AppError) -> RemoteInstall {
    RemoteInstall::Failed {
        detail: clean_detail(e.params.get("detail").map_or("", String::as_str)),
    }
}

fn clean_detail(text: &str) -> String {
    let shown = |c: &char| {
        !c.is_control()
            && !matches!(
                c,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
            )
    };
    let clean: Vec<char> = text.chars().filter(shown).collect();
    if clean.len() <= INSTALL_DETAIL_MAX {
        return clean.into_iter().collect();
    }
    let mut cut: String = clean[..INSTALL_DETAIL_MAX - 1].iter().collect();
    cut.push('…');
    cut
}

/// Binário e hooks prontos: mantém o detalhe da última conferência; só
/// registra quem não tinha o daemon como instalado.
fn ready_on_login(store: &Store, notify: Notify<'_>, host_id: &str, located: &Located) {
    let had = state::load(store)
        .get(host_id)
        .and_then(|h| h.checked.clone())
        .is_some_and(|c| matches!(c.daemon, Daemon::Installed { .. }));
    if !had {
        let _ = record(store, notify, host_id, Daemon::from_located(located));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::Command;

    fn run_remove(home: &std::path::Path) -> std::process::ExitStatus {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .arg(own_hooks_dir())
            .arg(own_agent_dir())
            .env("HOME", home)
            .status()
            .unwrap()
    }

    #[test]
    fn script_de_remover_atravessa_qualquer_shell_de_login() {
        assert!(!REMOVE_SCRIPT.contains(['\'', '\\', '\n']));
        assert_eq!(
            remove_command(),
            format!(
                "sh -c '{REMOVE_SCRIPT}' tyba-remove '{}' '{}'",
                own_hooks_dir(),
                own_agent_dir()
            )
        );
        assert!(own_hooks_dir().starts_with("hooks-") && own_agent_dir().starts_with("agent-"));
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

    /// A pasta de hooks é 0500 (pasta e scripts): o `rm -rf` sozinho não
    /// apagaria o que há dentro.
    #[test]
    fn remover_apaga_a_pasta_de_hooks_fechada() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(locate::REMOTE_INSTALL_DIR);
        let hooks = dir.join(own_hooks_dir());
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("pre-push"), b"x").unwrap();
        let ro = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(hooks.join("pre-push"), ro.clone()).unwrap();
        std::fs::set_permissions(&hooks, ro).unwrap();
        // Um link para fora não tem a permissão mudada.
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        symlink(elsewhere.path(), dir.join("link")).unwrap();

        assert!(run_remove(home.path()).success());
        assert!(!dir.exists());
        let mode = std::fs::metadata(elsewhere.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o500);
        std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Re-gate do #516: a pasta de hooks de outro id (outra versão, daemon
    /// talvez vivo) fica intacta, 0500; o resto sai, e `remote-server` não
    /// vazio por causa dela não é erro.
    #[test]
    fn remover_deixa_a_pasta_de_hooks_de_outro_id() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(locate::REMOTE_INSTALL_DIR);
        let ro = || std::fs::Permissions::from_mode(0o500);
        let sealed = |name: &str| {
            let p = dir.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("pre-push"), b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(p.join("pre-push"), ro()).unwrap();
            std::fs::set_permissions(&p, ro()).unwrap();
            p
        };
        let other = sealed("hooks-0123456789abcdef");
        // A pasta do agente de outro id (fase 2, bloco 5) fica do mesmo jeito.
        let other_agent = sealed("agent-0123456789abcdef");
        let ours = sealed(&own_hooks_dir());
        let ours_agent = sealed(&own_agent_dir());
        let tmp = sealed(&format!(".{}.{}.tmp", own_hooks_dir(), "a".repeat(32)));
        std::fs::write(dir.join("tyba-ptyd-9.9.9"), b"x").unwrap();
        std::fs::write(dir.join("tyba-ptyd-1.0.0"), b"x").unwrap();
        std::fs::write(dir.join(".escondido"), b"x").unwrap();

        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .arg(own_hooks_dir())
            .arg(own_agent_dir())
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!ours.exists() && !ours_agent.exists() && !tmp.exists());
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![
                "agent-0123456789abcdef".to_string(),
                "hooks-0123456789abcdef".to_string()
            ]
        );
        std::fs::set_permissions(&other_agent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&other), 0o500);
        assert_eq!(mode(&other.join("pre-push")), 0o500);
        assert_eq!(
            std::fs::read(other.join("pre-push")).unwrap(),
            b"#!/bin/sh\n"
        );
        // De novo: só a sobra, nada a fazer.
        assert!(run_remove(home.path()).success());
        assert!(other.join("pre-push").exists());
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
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
    fn remover_recusado_diz_o_motivo_no_stderr() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        symlink(elsewhere.path(), home.path().join(".tyba")).unwrap();
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(4));
        assert!(String::from_utf8_lossy(&out.stderr).contains("link simbólico"));

        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".tyba")).unwrap();
        std::fs::write(home.path().join(locate::REMOTE_INSTALL_DIR), b"x").unwrap();
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(REMOVE_SCRIPT)
            .arg("tyba-remove")
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(5));
        assert!(String::from_utf8_lossy(&out.stderr).contains("não é pasta"));
    }

    // --- As ações sobre um host de mentira (gate do #512) ---

    use std::cell::RefCell;

    const T: Target = Target::LinuxX86_64;

    type KillFn = fn() -> Result<Reached<Killed>, HelloListError>;

    /// Cada passo devolve o que o teste mandou; `calls` registra a ordem.
    #[derive(Default)]
    struct FakeHost {
        located: Option<fn() -> Result<Located, LocateError>>,
        installed: Option<fn() -> Result<Installed, InstallFail>>,
        hooks_located: Option<fn() -> Result<HooksLocated, LocateError>>,
        hooks_installed: Option<fn() -> Result<HooksInstalled, InstallFail>>,
        listed: Option<fn() -> Result<HelloList, HelloListError>>,
        killed: Option<KillFn>,
        previous: Option<fn() -> Option<crate::remote::previous::PreviousDaemon>>,
        ended: Option<fn() -> Result<u32, AppError>>,
        calls: RefCell<Vec<String>>,
        confirmed: RefCell<Vec<Uuid>>,
    }

    impl Host for FakeHost {
        fn locate(&self) -> Result<Located, LocateError> {
            self.calls.borrow_mut().push("locate".into());
            (self.located.expect("locate não esperado"))()
        }
        fn install(&self, _: Target) -> Result<Installed, InstallFail> {
            self.calls.borrow_mut().push("install".into());
            (self.installed.expect("install não esperado"))()
        }
        fn locate_hooks(&self) -> Result<HooksLocated, LocateError> {
            self.calls.borrow_mut().push("locate_hooks".into());
            (self.hooks_located.expect("locate_hooks não esperado"))()
        }
        fn install_hooks(&self) -> Result<HooksInstalled, InstallFail> {
            self.calls.borrow_mut().push("install_hooks".into());
            (self.hooks_installed.expect("install_hooks não esperado"))()
        }
        fn hello_list(&self) -> Result<HelloList, HelloListError> {
            self.calls.borrow_mut().push("hello_list".into());
            (self.listed.expect("hello_list não esperado"))()
        }
        fn kill_all(&self, confirmed: &[Uuid]) -> Result<Reached<Killed>, HelloListError> {
            self.calls.borrow_mut().push("kill_all".into());
            *self.confirmed.borrow_mut() = confirmed.to_vec();
            (self.killed.expect("kill_all não esperado"))()
        }
        fn remove_dir(&self) -> Result<(), AppError> {
            self.calls.borrow_mut().push("rm".into());
            Ok(())
        }
        fn previous(&self) -> Option<crate::remote::previous::PreviousDaemon> {
            self.previous.and_then(|f| f())
        }
        fn end_previous(&self, socket: &str, ids: &[Uuid]) -> Result<u32, AppError> {
            let ids = ids
                .iter()
                .map(Uuid::to_string)
                .collect::<Vec<_>>()
                .join(",");
            self.calls
                .borrow_mut()
                .push(format!("end_previous {socket} {ids}"));
            self.ended.map_or(Ok(1), |f| f())
        }
    }

    impl FakeHost {
        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    /// Guarda cada aviso ao webview.
    #[derive(Default)]
    struct Seen(RefCell<Vec<(String, HostDaemon, Option<SessionId>)>>);

    impl Seen {
        fn notify(&self) -> impl Fn(&str, &HostDaemon, Option<SessionId>) + '_ {
            |id: &str, d: &HostDaemon, pane: Option<SessionId>| {
                self.0.borrow_mut().push((id.into(), d.clone(), pane))
            }
        }
        fn count(&self) -> usize {
            self.0.borrow().len()
        }
        fn last(&self) -> HostDaemon {
            self.0.borrow().last().expect("avisou").1.clone()
        }
    }

    fn daemon_of(store: &Store, host_id: &str) -> Option<Daemon> {
        state::load(store)
            .get(host_id)
            .and_then(|h| h.checked.clone())
            .map(|c| c.daemon)
    }

    fn session(id: Uuid) -> hello_list::RemoteSession {
        hello_list::RemoteSession {
            id,
            cols: 80,
            rows: 24,
            alive: true,
            exit_code: None,
            attached: false,
            label: None,
            orbit: false,
        }
    }

    const ID_A: Uuid = Uuid::from_u128(0xa);
    const ID_B: Uuid = Uuid::from_u128(0xb);

    /// Gate do #512 (1).
    #[test]
    fn remover_com_sessoes_mudadas_nao_apaga_e_grava_as_novas() {
        let store = Store::open_in_memory().unwrap();
        state::update(&store, "h-chg", |h| h.consent = Consent::Always).unwrap();
        let host = FakeHost {
            killed: Some(|| {
                Ok(Reached::Talked {
                    v: 6,
                    app: tyba_ptyd::VERSION.into(),
                    socket: "/tmp/tyba-channel-1000/d.sock".into(),
                    via: hello_list::Via::Forward,
                    out: Killed::Changed(vec![session(ID_A), session(ID_B)]),
                })
            }),
            ..Default::default()
        };
        let seen = Seen::default();
        let err = remove_with(&store, &seen.notify(), "h-chg", &host, &[ID_A]).unwrap_err();

        assert_eq!(err.code, "remote.sessions_changed");
        assert_eq!(*host.confirmed.borrow(), vec![ID_A]);
        assert_eq!(host.calls(), vec!["kill_all"], "nada apagado");
        match daemon_of(&store, "h-chg") {
            Some(Daemon::Installed {
                sessions: Some(s), ..
            }) => assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ID_A, ID_B]),
            other => panic!("{other:?}"),
        }
        assert_eq!(seen.count(), 1, "a tela fica sabendo");
        assert_eq!(state::load(&store)["h-chg"].consent, Consent::Always);
    }

    /// O aviso do daemon anterior (v7) não some quando o "Remover" volta com
    /// as sessões mudadas: o `previous` salvo segue no estado novo.
    #[test]
    fn remover_com_sessoes_mudadas_mantem_o_aviso_do_daemon_anterior() {
        use crate::remote::previous::PreviousDaemon;
        let store = Store::open_in_memory().unwrap();
        let p = PreviousDaemon {
            socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock".into(),
            alive: 1,
            held: 0,
            ids: vec![Uuid::from_u128(1)],
        };
        let mut saved = Daemon::from_hello(&listed());
        if let Daemon::Installed { previous, .. } = &mut saved {
            *previous = Some(p.clone());
        }
        record(&store, &|_, _, _| {}, "h-chg-v7", saved).unwrap();
        let host = FakeHost {
            killed: Some(|| {
                Ok(Reached::Talked {
                    v: 8,
                    app: tyba_ptyd::VERSION.into(),
                    socket: "/tmp/tyba-channel-1000/d.sock".into(),
                    via: hello_list::Via::Forward,
                    out: Killed::Changed(vec![session(ID_A)]),
                })
            }),
            ..Default::default()
        };
        let seen = Seen::default();
        let err = remove_with(&store, &seen.notify(), "h-chg-v7", &host, &[]).unwrap_err();

        assert_eq!(err.code, "remote.sessions_changed");
        match daemon_of(&store, "h-chg-v7") {
            Some(Daemon::Installed {
                sessions: Some(s),
                previous,
                ..
            }) => {
                assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ID_A]);
                assert_eq!(previous, Some(p));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Gate do #512 (6).
    #[test]
    fn remover_so_apaga_depois_do_kill() {
        let store = Store::open_in_memory().unwrap();
        state::update(&store, "h-done", |h| h.consent = Consent::Always).unwrap();
        let host = FakeHost {
            killed: Some(|| {
                Ok(Reached::Talked {
                    v: 6,
                    app: tyba_ptyd::VERSION.into(),
                    socket: "/tmp/tyba-channel-1000/d.sock".into(),
                    via: hello_list::Via::Forward,
                    out: Killed::Done(1),
                })
            }),
            ..Default::default()
        };
        let seen = Seen::default();
        let out = remove_with(&store, &seen.notify(), "h-done", &host, &[ID_A]).unwrap();
        assert_eq!(host.calls(), vec!["kill_all", "rm"]);
        assert_eq!(out.consent, Consent::Ask);
        assert_eq!(daemon_of(&store, "h-done"), Some(Daemon::Missing));
        assert_eq!(seen.count(), 1);
    }

    /// Gate do #512 (6).
    #[test]
    fn remover_sem_daemon_conferido_recusa_ou_so_zera() {
        let refuse: [KillFn; 4] = [
            || {
                Ok(Reached::NotReady(Located::Unsupported {
                    os: "Plan9".into(),
                    arch: "mips".into(),
                }))
            },
            || {
                Ok(Reached::NotReady(Located::NoHashTool {
                    target: T,
                    path: "p".into(),
                }))
            },
            || {
                Ok(Reached::NotReady(Located::Mismatch {
                    target: T,
                    path: "p".into(),
                }))
            },
            || {
                Ok(Reached::NotReady(Located::Unsafe {
                    target: T,
                    path: "p".into(),
                    component: locate::Component::TybaDir,
                    reason: locate::UnsafeReason::Writable,
                }))
            },
        ];
        let store = Store::open_in_memory().unwrap();
        for (n, killed) in refuse.into_iter().enumerate() {
            let id = format!("h-refuse-{n}");
            state::update(&store, &id, |h| h.consent = Consent::Always).unwrap();
            let host = FakeHost {
                killed: Some(killed),
                ..Default::default()
            };
            let seen = Seen::default();
            let err = remove_with(&store, &seen.notify(), &id, &host, &[]).unwrap_err();
            let want = if n == 3 {
                "remote.unsafe"
            } else {
                "remote.remove_refused"
            };
            assert_eq!(err.code, want);
            assert_eq!(host.calls(), vec!["kill_all"], "nada apagado ({n})");
            assert_eq!(seen.count(), 1);
            assert_eq!(state::load(&store)[&id].consent, Consent::Always);
        }

        // Nada desta versão lá: só o estado volta ao começo.
        state::update(&store, "h-missing", |h| h.consent = Consent::Always).unwrap();
        let host = FakeHost {
            killed: Some(|| Ok(Reached::NotReady(Located::Missing { target: T }))),
            ..Default::default()
        };
        let seen = Seen::default();
        let out = remove_with(&store, &seen.notify(), "h-missing", &host, &[]).unwrap();
        assert_eq!(host.calls(), vec!["kill_all"]);
        assert_eq!(out.consent, Consent::Ask);
        assert_eq!(seen.count(), 1);
    }

    /// Gate do #512 (5).
    #[test]
    fn conferir_com_erro_de_caminho_nao_sobrescreve() {
        let store = Store::open_in_memory().unwrap();
        record(&store, &|_, _, _| {}, "h-tr", Daemon::NoHashTool).unwrap();
        let transients: [fn() -> Result<HelloList, HelloListError>; 4] = [
            // O `ssh` caiu entre o `locate` e o `ensure` (re-gate do #512).
            || {
                Err(HelloListError::Ensure(LocateError::Failed {
                    code: Some(255),
                    detail: "Connection reset".into(),
                }))
            },
            || {
                Err(HelloListError::Locate(LocateError::Session(AppError::new(
                    "ssh.session_required",
                ))))
            },
            || Err(HelloListError::Locate(LocateError::Timeout)),
            || {
                Err(HelloListError::Locate(LocateError::Failed {
                    code: Some(255),
                    detail: "Connection refused".into(),
                }))
            },
        ];
        for listed in transients {
            let host = FakeHost {
                listed: Some(listed),
                ..Default::default()
            };
            let seen = Seen::default();
            assert!(check_with(&store, &seen.notify(), "h-tr", &host).is_err());
            assert_eq!(daemon_of(&store, "h-tr"), Some(Daemon::NoHashTool));
            assert_eq!(seen.count(), 0);
        }
        // O daemon que respondeu errado é sobre o host: fica gravado.
        let host = FakeHost {
            listed: Some(|| Err(HelloListError::Daemon("lixo".into()))),
            ..Default::default()
        };
        let seen = Seen::default();
        check_with(&store, &seen.notify(), "h-tr", &host).unwrap();
        assert!(matches!(
            daemon_of(&store, "h-tr"),
            Some(Daemon::Failed { .. })
        ));
        assert_eq!(seen.count(), 1);
    }

    /// Gate do #512 (4).
    #[test]
    fn instalar_que_falha_grava_e_avisa() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            located: Some(|| Ok(Located::Missing { target: T })),
            installed: Some(|| Err(InstallFail::Failed("sftp caiu".into()))),
            ..Default::default()
        };
        let seen = Seen::default();
        let err =
            install_with(&store, &seen.notify(), "h-inst", &host, Choice::Always).unwrap_err();
        assert_eq!(err.code, "remote.install_failed");
        assert!(matches!(
            seen.last().checked.unwrap().daemon,
            Daemon::Failed { .. }
        ));
        assert_eq!(seen.count(), 2, "o consentimento e a falha");
    }

    /// Gate do #512 (4): a falha da instalação automática ("Sempre") chega
    /// à tela.
    #[test]
    fn instalar_no_login_que_falha_avisa_a_tela() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            located: Some(|| Ok(Located::Missing { target: T })),
            installed: Some(|| Err(InstallFail::Failed("sem espaço".into()))),
            ..Default::default()
        };
        let seen = Seen::default();
        let offered = RefCell::new(0);
        offer_on_login(
            &store,
            &seen.notify(),
            &|_| *offered.borrow_mut() += 1,
            SessionId::new_v4(),
            "h-login",
            &host,
            Offer::Install,
        );
        assert_eq!(*offered.borrow(), 0);
        assert_eq!(host.calls(), vec!["locate", "locate", "install"]);
        assert!(matches!(
            seen.last().checked.unwrap().daemon,
            Daemon::Failed { .. }
        ));
        assert!(matches!(
            daemon_of(&store, "h-login"),
            Some(Daemon::Failed { .. })
        ));
    }

    fn listed() -> Result<HelloList, HelloListError> {
        Ok(HelloList::Listed {
            v: 6,
            app: tyba_ptyd::VERSION.into(),
            socket: "/run/user/1000/tyba/d.sock".into(),
            via: hello_list::Via::Forward,
            sessions: vec![],
        })
    }

    fn listed_one() -> Result<HelloList, HelloListError> {
        Ok(HelloList::Listed {
            v: 6,
            app: tyba_ptyd::VERSION.into(),
            socket: "/run/user/1000/tyba/d.sock".into(),
            via: hello_list::Via::Forward,
            sessions: vec![session(ID_A)],
        })
    }

    /// Decisão do gate do #516: hooks em falha com o binário conferido, o
    /// "Remover" é o reparo. Sessões mudadas no clique: continua falha, com
    /// as vivas novas; confirmadas: apaga.
    #[test]
    fn remover_com_hooks_em_falha() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            listed: Some(listed_one),
            hooks_located: Some(|| Ok(HooksLocated::Mismatch { path: "h".into() })),
            killed: Some(|| {
                Ok(Reached::Talked {
                    v: 6,
                    app: tyba_ptyd::VERSION.into(),
                    socket: "/tmp/tyba-channel-1000/d.sock".into(),
                    via: hello_list::Via::Forward,
                    out: Killed::Changed(vec![session(ID_A), session(ID_B)]),
                })
            }),
            ..Default::default()
        };
        let seen = Seen::default();
        check_with(&store, &seen.notify(), "h-rm", &host).unwrap();
        assert!(matches!(
            daemon_of(&store, "h-rm"),
            Some(Daemon::Failed { remove: Some(ref s), .. }) if s.len() == 1
        ));
        let err = remove_with(&store, &seen.notify(), "h-rm", &host, &[ID_A]).unwrap_err();
        assert_eq!(err.code, "remote.sessions_changed");
        match daemon_of(&store, "h-rm") {
            Some(Daemon::Failed {
                remove: Some(s), ..
            }) => assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ID_A, ID_B]),
            other => panic!("{other:?}"),
        }

        let host = FakeHost {
            killed: Some(|| {
                Ok(Reached::Talked {
                    v: 6,
                    app: tyba_ptyd::VERSION.into(),
                    socket: "/tmp/tyba-channel-1000/d.sock".into(),
                    via: hello_list::Via::Forward,
                    out: Killed::Done(2),
                })
            }),
            ..Default::default()
        };
        remove_with(&store, &seen.notify(), "h-rm", &host, &[ID_A, ID_B]).unwrap();
        assert_eq!(host.calls(), vec!["kill_all", "rm"]);
        assert_eq!(daemon_of(&store, "h-rm"), Some(Daemon::Missing));
    }

    /// Decisão 7: a conferência guarda o daemon anterior vivo; o "Encerrar
    /// daemon anterior" manda encerrar o socket que ela guardou e confere
    /// de novo. Sem daemon anterior guardado, nada vai ao host.
    #[test]
    fn encerrar_daemon_anterior_usa_o_socket_da_conferencia() {
        use crate::remote::previous::PreviousDaemon;
        let store = Store::open_in_memory().unwrap();
        let seen = Seen::default();
        let none = FakeHost {
            listed: Some(listed),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            ..Default::default()
        };
        check_with(&store, &seen.notify(), "h-v7", &none).unwrap();
        let err = end_previous_with(&store, &seen.notify(), "h-v7", &none).unwrap_err();
        assert_eq!(err.code, "remote.no_previous");
        assert!(none.calls().iter().all(|c| !c.starts_with("end_previous")));

        let v7 = FakeHost {
            listed: Some(listed),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            previous: Some(|| {
                Some(PreviousDaemon {
                    socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock".into(),
                    alive: 1,
                    held: 0,
                    ids: vec![Uuid::from_u128(1)],
                })
            }),
            ..Default::default()
        };
        check_with(&store, &seen.notify(), "h-v7", &v7).unwrap();
        match daemon_of(&store, "h-v7") {
            Some(Daemon::Installed {
                previous: Some(p), ..
            }) => assert_eq!(p.alive, 1),
            other => panic!("{other:?}"),
        }
        end_previous_with(&store, &seen.notify(), "h-v7", &v7).unwrap();
        assert_eq!(
            v7.calls(),
            vec![
                "hello_list",
                "locate_hooks",
                "end_previous /tmp/tyba-channel-1000/daemon-v7-2.0.1.sock 00000000-0000-0000-0000-000000000001",
                "hello_list",
                "locate_hooks"
            ]
        );
    }

    /// O encerramento que falha (ou volta `changed`) ainda confere de novo,
    /// para o aviso não ficar velho, e devolve o erro do encerramento.
    #[test]
    fn encerrar_que_falha_ainda_reconfere() {
        use crate::remote::previous::PreviousDaemon;
        let store = Store::open_in_memory().unwrap();
        let seen = Seen::default();
        let previous = || {
            Some(PreviousDaemon {
                socket: "/tmp/tyba-channel-1000/daemon-v7-2.0.1.sock".into(),
                alive: 1,
                held: 0,
                ids: vec![Uuid::from_u128(1)],
            })
        };
        for (ended, code) in [
            (
                (|| Err(AppError::new("remote.sessions_changed"))) as fn() -> _,
                "remote.sessions_changed",
            ),
            (
                || Err(AppError::new("remote.end_previous_failed")),
                "remote.end_previous_failed",
            ),
        ] {
            let host = FakeHost {
                listed: Some(listed),
                hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
                previous: Some(previous),
                ended: Some(ended),
                ..Default::default()
            };
            check_with(&store, &seen.notify(), "h-v7f", &host).unwrap();
            let before = seen.count();
            let err = end_previous_with(&store, &seen.notify(), "h-v7f", &host).unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(
                host.calls(),
                vec![
                    "hello_list",
                    "locate_hooks",
                    "end_previous /tmp/tyba-channel-1000/daemon-v7-2.0.1.sock 00000000-0000-0000-0000-000000000001",
                    "hello_list",
                    "locate_hooks"
                ]
            );
            assert_eq!(seen.count(), before + 1, "a conferência foi gravada");
        }
    }

    #[test]
    fn instalar_leva_a_pasta_de_hooks_junto() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            located: Some(|| Ok(Located::Missing { target: T })),
            installed: Some(|| {
                Ok(Installed::Installed {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| Ok(HooksInstalled::Installed { path: "h".into() })),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            listed: Some(listed),
            ..Default::default()
        };
        let seen = Seen::default();
        install_with(&store, &seen.notify(), "h-hk", &host, Choice::Once).unwrap();
        assert_eq!(
            host.calls(),
            vec![
                "locate",
                "install",
                "install_hooks",
                "hello_list",
                "locate_hooks"
            ]
        );
        assert!(matches!(
            daemon_of(&store, "h-hk"),
            Some(Daemon::Installed { .. })
        ));

        // Binário já pronto: os hooks vão mesmo assim.
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| Ok(HooksInstalled::Installed { path: "h".into() })),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            listed: Some(listed),
            ..Default::default()
        };
        install_with(&store, &seen.notify(), "h-hk", &host, Choice::Once).unwrap();
        assert_eq!(
            host.calls(),
            vec!["locate", "install_hooks", "hello_list", "locate_hooks"]
        );
    }

    #[test]
    fn hooks_que_falham_ou_inseguros_nao_terminam_a_instalacao() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| Err(InstallFail::Failed("sftp caiu".into()))),
            listed: Some(listed),
            ..Default::default()
        };
        let seen = Seen::default();
        let err = install_with(&store, &seen.notify(), "h-hf", &host, Choice::Once).unwrap_err();
        assert_eq!(err.code, "remote.install_failed");
        // O binário confere: a falha leva as sessões para o "Remover".
        assert!(matches!(
            daemon_of(&store, "h-hf"),
            Some(Daemon::Failed {
                remove: Some(_),
                ..
            })
        ));

        // Pasta de hooks insegura: nada tocado, a tela vê a falha com o motivo.
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| {
                Ok(HooksInstalled::Refused(HooksLocated::Unsafe {
                    element: Element::HooksDir,
                    reason: locate::UnsafeReason::Writable,
                }))
            }),
            listed: Some(listed_one),
            ..Default::default()
        };
        install_with(&store, &seen.notify(), "h-hf", &host, Choice::Once).unwrap();
        assert_eq!(host.calls(), vec!["locate", "install_hooks", "hello_list"]);
        match daemon_of(&store, "h-hf") {
            Some(Daemon::Failed {
                detail,
                remove: Some(s),
            }) => {
                assert!(detail.contains("hooks"), "{detail}");
                assert_eq!(s.iter().map(|s| s.id).collect::<Vec<_>>(), vec![ID_A]);
            }
            other => panic!("{other:?}"),
        }

        // Daemon que não atende: sem sessões confirmáveis, sem "Remover".
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| {
                Ok(HooksInstalled::Refused(HooksLocated::Mismatch {
                    path: "h".into(),
                }))
            }),
            listed: Some(|| Err(HelloListError::Locate(LocateError::Timeout))),
            ..Default::default()
        };
        install_with(&store, &seen.notify(), "h-hf", &host, Choice::Once).unwrap();
        assert!(matches!(
            daemon_of(&store, "h-hf"),
            Some(Daemon::Failed { remove: None, .. })
        ));

        // Elo comum ao binário: o mesmo `Unsafe` que a tela já mostra.
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| {
                Ok(HooksInstalled::Refused(HooksLocated::Unsafe {
                    element: Element::Chain(locate::Component::TybaDir),
                    reason: locate::UnsafeReason::NotOwned,
                }))
            }),
            ..Default::default()
        };
        install_with(&store, &seen.notify(), "h-hf", &host, Choice::Once).unwrap();
        assert_eq!(
            daemon_of(&store, "h-hf"),
            Some(Daemon::Unsafe {
                component: locate::Component::TybaDir,
                reason: locate::UnsafeReason::NotOwned
            })
        );
    }

    #[test]
    fn conferir_sem_a_pasta_de_hooks_e_sem_daemon() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            listed: Some(listed),
            hooks_located: Some(|| Ok(HooksLocated::Missing)),
            ..Default::default()
        };
        let seen = Seen::default();
        check_with(&store, &seen.notify(), "h-ck", &host).unwrap();
        assert_eq!(daemon_of(&store, "h-ck"), Some(Daemon::Missing));

        // Erro de caminho não sobrescreve.
        let host = FakeHost {
            listed: Some(listed),
            hooks_located: Some(|| Err(LocateError::Timeout)),
            ..Default::default()
        };
        assert!(check_with(&store, &seen.notify(), "h-ck", &host).is_err());
        assert_eq!(daemon_of(&store, "h-ck"), Some(Daemon::Missing));
        assert_eq!(seen.count(), 1);
    }

    /// Gate do #516 (1): pasta mexida pode estar em uso; não se oferece
    /// instalar por cima, a tela vê a falha.
    #[test]
    fn hooks_mexidos_viram_falha_sem_instalar() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            listed: Some(listed),
            hooks_located: Some(|| Ok(HooksLocated::Mismatch { path: "h".into() })),
            ..Default::default()
        };
        let seen = Seen::default();
        check_with(&store, &seen.notify(), "h-mm", &host).unwrap();
        assert!(matches!(
            daemon_of(&store, "h-mm"),
            Some(Daemon::Failed { .. })
        ));

        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_located: Some(|| Ok(HooksLocated::Mismatch { path: "h".into() })),
            listed: Some(listed),
            ..Default::default()
        };
        let offered = RefCell::new(None);
        offer_on_login(
            &store,
            &seen.notify(),
            &|t| *offered.borrow_mut() = Some(t),
            SessionId::new_v4(),
            "h-mm",
            &host,
            Offer::Install,
        );
        assert_eq!(*offered.borrow(), None);
        assert_eq!(
            host.calls(),
            vec!["locate", "locate_hooks", "hello_list"],
            "nada instalado"
        );
        assert!(matches!(
            daemon_of(&store, "h-mm"),
            Some(Daemon::Failed { .. })
        ));
    }

    #[test]
    fn login_com_binario_pronto_e_sem_hooks_oferece() {
        let store = Store::open_in_memory().unwrap();
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_located: Some(|| Ok(HooksLocated::Missing)),
            ..Default::default()
        };
        let seen = Seen::default();
        let offered = RefCell::new(None);
        offer_on_login(
            &store,
            &seen.notify(),
            &|t| *offered.borrow_mut() = Some(t),
            SessionId::new_v4(),
            "h-lg",
            &host,
            Offer::Ask,
        );
        assert_eq!(*offered.borrow(), Some(T));
        assert_eq!(daemon_of(&store, "h-lg"), Some(Daemon::Missing));

        // Com os dois prontos, nada é oferecido.
        let host = FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            ..Default::default()
        };
        let offered = RefCell::new(None);
        offer_on_login(
            &store,
            &seen.notify(),
            &|t| *offered.borrow_mut() = Some(t),
            SessionId::new_v4(),
            "h-lg",
            &host,
            Offer::Ask,
        );
        assert_eq!(*offered.borrow(), None);
        assert!(matches!(
            daemon_of(&store, "h-lg"),
            Some(Daemon::Installed { .. })
        ));
    }

    /// Gate do #512 (3).
    #[test]
    fn esquecer_o_host_avisa_so_se_havia_entrada() {
        let store = Store::open_in_memory().unwrap();
        state::update(&store, "h-fg", |h| h.consent = Consent::Always).unwrap();
        let seen = Seen::default();
        forget_with(&store, &seen.notify(), "h-fg").unwrap();
        assert_eq!(seen.count(), 1);
        assert_eq!(seen.last(), HostDaemon::default());
        assert!(!state::load(&store).contains_key("h-fg"));
        forget_with(&store, &seen.notify(), "h-fg").unwrap();
        assert_eq!(seen.count(), 1);
    }

    /// Gate do #512 (3).
    #[test]
    fn destino_mudado_e_hostname_usuario_porta_ou_salto() {
        let base: crate::ssh::Host = serde_json::from_value(serde_json::json!({
            "id": "h", "alias": "a", "hostname": "build.exemplo",
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let with = |f: &dyn Fn(&mut crate::ssh::Host)| {
            let mut h = base.clone();
            f(&mut h);
            h
        };
        assert!(!crate::destination_changed(&base, &base));
        assert!(!crate::destination_changed(
            &base,
            &with(&|h| h.alias = "b".into())
        ));
        assert!(!crate::destination_changed(
            &base,
            &with(&|h| h.notes = Some("n".into()))
        ));
        assert!(crate::destination_changed(
            &base,
            &with(&|h| h.hostname = "outro.exemplo".into())
        ));
        assert!(crate::destination_changed(
            &base,
            &with(&|h| h.username = Some("u".into()))
        ));
        assert!(crate::destination_changed(
            &base,
            &with(&|h| h.port = Some(2222))
        ));
        assert!(crate::destination_changed(
            &base,
            &with(&|h| h.proxy_jump = Some("j".into()))
        ));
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

    // --- Migração da pasta do agente no connect (fase 2, bloco 5) ---

    use super::super::link::LinkError;
    use std::cell::Cell;

    /// Um `connect` que falha com `first` na primeira vez e dá certo depois.
    fn connect_once(
        first: fn() -> LinkError,
        calls: &Cell<usize>,
    ) -> impl Fn() -> Result<&'static str, LinkError> + '_ {
        move || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(first())
            } else {
                Ok("link")
            }
        }
    }

    fn with_consent(store: &Store, host_id: &str, consent: Consent) {
        save(store, &|_, _, _| {}, host_id, |h| h.consent = consent).unwrap();
    }

    fn ready_host() -> FakeHost {
        FakeHost {
            located: Some(|| {
                Ok(Located::Ready {
                    target: T,
                    path: "p".into(),
                })
            }),
            hooks_installed: Some(|| Ok(HooksInstalled::Installed { path: "h".into() })),
            hooks_located: Some(|| Ok(HooksLocated::Ready { path: "h".into() })),
            listed: Some(listed),
            ..Default::default()
        }
    }

    /// Guarda cada fase da instalação que o connect avisa (quadro S5).
    #[derive(Default)]
    struct Phases(RefCell<Vec<Option<RemoteInstall>>>);

    impl Phases {
        fn phase(&self) -> impl Fn(Option<RemoteInstall>) + '_ {
            |p| self.0.borrow_mut().push(p)
        }
        fn all(&self) -> Vec<Option<RemoteInstall>> {
            self.0.borrow().clone()
        }
    }

    /// S5a: o connect que instala avisa "instalando" antes e limpa depois.
    #[test]
    fn s5_connect_que_instala_avisa_instalando_e_limpa() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-s5-ok", Consent::Always);
        let host = ready_host();
        let phases = Phases::default();
        let calls = Cell::new(0);
        let got = connect_with(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-ok",
            &host,
            &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
        );
        assert_eq!(got.unwrap(), "link");
        assert_eq!(phases.all(), vec![Some(RemoteInstall::Installing), None]);
    }

    /// S5: agente já instalado e íntegro (o link liga de primeira), ou sem
    /// consentimento para instalar: nenhuma fase é avisada.
    #[test]
    fn s5_connect_sem_instalar_nao_avisa_fase() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-s5-pronto", Consent::Always);
        let host = FakeHost::default();
        let phases = Phases::default();
        let got = connect_with(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-pronto",
            &host,
            &|| Ok::<_, LinkError>("link"),
        );
        assert_eq!(got.unwrap(), "link");
        assert!(host.calls().is_empty());

        with_consent(&store, "h-s5-ask", Consent::Ask);
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-ask",
            &host,
            &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
        )
        .unwrap_err();
        assert!(matches!(err, LinkError::AgentNotReady(_)));
        assert!(phases.all().is_empty(), "{:?}", phases.all());
    }

    /// S5b: a instalação que falha deixa a fase em falha, com o motivo
    /// redigido do host, e não tenta ligar de novo.
    #[test]
    fn s5_connect_com_instalacao_que_falha_avisa_falha_com_motivo() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-s5-falha", Consent::Always);
        let host = FakeHost {
            hooks_installed: Some(|| {
                Err(InstallFail::Failed(
                    "sha256 não confere depois do envio".into(),
                ))
            }),
            ..ready_host()
        };
        let phases = Phases::default();
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-falha",
            &host,
            &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
        )
        .unwrap_err();
        assert!(matches!(err, LinkError::AgentNotReady(_)));
        assert_eq!(calls.get(), 1);
        assert_eq!(
            phases.all(),
            vec![
                Some(RemoteInstall::Installing),
                Some(RemoteInstall::Failed {
                    detail: "sha256 não confere depois do envio".into()
                }),
            ]
        );
    }

    /// S5b: a instalação que "termina" com a pasta recusada (`Ok` do
    /// `install_and_check`) não limpa a fase: o connect de novo falha, e o
    /// cartão sai com o motivo desse erro.
    #[test]
    fn s5_instalacao_recusada_avisa_falha_pelo_connect_de_novo() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-s5-rec", Consent::Always);
        let host = FakeHost {
            hooks_installed: Some(|| {
                Ok(HooksInstalled::Refused(HooksLocated::Mismatch {
                    path: "a".into(),
                }))
            }),
            ..ready_host()
        };
        let phases = Phases::default();
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-rec",
            &host,
            &|| {
                calls.set(calls.get() + 1);
                Err::<&str, _>(LinkError::AgentNotReady(HooksLocated::Missing))
            },
        )
        .unwrap_err();
        assert!(matches!(err, LinkError::AgentNotReady(_)));
        assert_eq!(calls.get(), 2, "tentou ligar de novo");
        let all = phases.all();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[0], Some(RemoteInstall::Installing));
        match &all[1] {
            Some(RemoteInstall::Failed { detail }) => {
                assert!(detail.contains("do agente"), "{detail}")
            }
            other => panic!("{other:?}"),
        }
    }

    /// O motivo vindo do host vai à tela sem controle (ESC, C0/C1) nem
    /// caracteres de direção/formato, e cortado em 512 caracteres.
    #[test]
    fn s5_motivo_da_falha_sai_limpo_e_cortado() {
        assert_eq!(
            clean_detail("a\u{1b}[31mb\u{7}c\u{9b}d\n\te\u{202E}f\u{2066}g\u{200F}h\u{061C}i"),
            "a[31mbcdefghi"
        );
        assert_eq!(clean_detail(""), "");
        let curto = "é".repeat(512);
        assert_eq!(clean_detail(&curto), curto);
        let longo = clean_detail(&"é".repeat(600));
        assert_eq!(longo.chars().count(), 512);
        assert!(longo.ends_with('…'));
        assert!(longo.starts_with("éé"));
        let e = AppError::new("remote.install_failed").with("detail", "x\u{1b}y");
        assert_eq!(
            install_failed_phase(&e),
            RemoteInstall::Failed {
                detail: "xy".into()
            }
        );
        assert_eq!(
            install_failed_phase(&AppError::new("remote.busy")),
            RemoteInstall::Failed {
                detail: String::new()
            }
        );
    }

    /// "Instalar" de Configurações que deixa o daemon instalado limpa a fase
    /// das abas do host; o que falha não mexe nela.
    #[test]
    fn s5_instalar_pelas_configuracoes_limpa_o_cartao() {
        let store = Store::open_in_memory().unwrap();
        let host = ready_host();
        let phases = Phases::default();
        install_then_clear(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-cfg",
            &host,
            Choice::Once,
        )
        .unwrap();
        assert_eq!(phases.all(), vec![None]);

        let host = FakeHost {
            hooks_installed: Some(|| Err(InstallFail::Failed("sftp caiu".into()))),
            ..ready_host()
        };
        let phases = Phases::default();
        install_then_clear(
            &store,
            &|_, _, _| {},
            &phases.phase(),
            "h-s5-cfg-f",
            &host,
            Choice::Once,
        )
        .unwrap_err();
        assert!(phases.all().is_empty());
    }

    /// (b) Com "Sempre" ou "Instalar" desta versão, o connect instala a pasta
    /// que falta pelo caminho do login e segue.
    #[test]
    fn connect_sem_a_pasta_do_agente_instala_com_consentimento_e_segue() {
        let consents = [
            Consent::Always,
            Consent::Version {
                version: tyba_ptyd::VERSION.to_string(),
            },
        ];
        for (i, consent) in consents.into_iter().enumerate() {
            let store = Store::open_in_memory().unwrap();
            let host_id = format!("h-ag-{i}");
            with_consent(&store, &host_id, consent);
            let host = ready_host();
            let seen = Seen::default();
            let calls = Cell::new(0);
            let got = connect_with(
                &store,
                &seen.notify(),
                &|_| {},
                &host_id,
                &host,
                &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
            );
            assert_eq!(got.unwrap(), "link");
            assert_eq!(calls.get(), 2, "tentou de novo depois de instalar");
            assert_eq!(
                host.calls(),
                vec!["locate", "install_hooks", "hello_list", "locate_hooks"]
            );
            assert!(matches!(
                daemon_of(&store, &host_id),
                Some(Daemon::Installed { .. })
            ));
        }
    }

    /// (a)+(c) Sem consentimento: nada instalado, o erro é o da pasta do
    /// agente, e a tela do host passa a mostrar "Instalar" (`Missing`).
    #[test]
    fn connect_sem_a_pasta_do_agente_e_sem_consentimento_marca_instalar() {
        for consent in [
            Consent::Ask,
            Consent::Never,
            Consent::Version {
                version: "0.0.1".into(),
            },
        ] {
            let store = Store::open_in_memory().unwrap();
            let host_id = "h-ag-ask";
            with_consent(&store, host_id, consent);
            let host = FakeHost::default();
            let seen = Seen::default();
            let calls = Cell::new(0);
            let err = connect_with(
                &store,
                &seen.notify(),
                &|_| {},
                host_id,
                &host,
                &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
            )
            .unwrap_err();
            assert_eq!(err.to_app_error().code, "remote.agent_not_ready");
            assert_eq!(calls.get(), 1);
            assert!(host.calls().is_empty(), "nada foi ao host");
            assert_eq!(daemon_of(&store, host_id), Some(Daemon::Missing));
            assert_eq!(seen.last().checked.unwrap().daemon, Daemon::Missing);
        }
    }

    /// (c) Pasta mexida: nunca se instala por cima, mesmo com "Sempre"; a
    /// tela mostra a falha com o "Remover" das sessões vivas.
    #[test]
    fn connect_com_a_pasta_do_agente_mexida_marca_falha() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-ag-mm", Consent::Always);
        let host = FakeHost {
            listed: Some(listed),
            ..Default::default()
        };
        let seen = Seen::default();
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &seen.notify(),
            &|_| {},
            "h-ag-mm",
            &host,
            &connect_once(
                || LinkError::AgentNotReady(HooksLocated::Mismatch { path: "a".into() }),
                &calls,
            ),
        )
        .unwrap_err();
        assert!(matches!(err, LinkError::AgentNotReady(_)));
        assert_eq!(calls.get(), 1);
        assert_eq!(host.calls(), vec!["hello_list"], "só as sessões do Remover");
        match daemon_of(&store, "h-ag-mm") {
            Some(Daemon::Failed { detail, remove }) => {
                assert!(detail.contains("do agente"), "{detail}");
                assert_eq!(remove, Some(vec![]));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Sondas de religação repetidas com `Ask`: a pasta mexida só refaz o
    /// `hello_list` e grava na primeira, e a pasta que falta só grava o
    /// `Missing` uma vez. Nada é avisado de novo nem muda de `at_ms`.
    #[test]
    fn sondas_repetidas_com_ask_so_gravam_quando_o_estado_muda() {
        type Case = (&'static str, fn() -> LinkError, usize);
        let cases: [Case; 2] = [
            (
                "h-ag-rep-mm",
                || LinkError::AgentNotReady(HooksLocated::Mismatch { path: "a".into() }),
                1,
            ),
            (
                "h-ag-rep-mi",
                || LinkError::AgentNotReady(HooksLocated::Missing),
                0,
            ),
        ];
        for (host_id, fail, lists) in cases {
            let store = Store::open_in_memory().unwrap();
            with_consent(&store, host_id, Consent::Ask);
            let host = FakeHost {
                listed: Some(listed),
                ..Default::default()
            };
            let seen = Seen::default();
            let probe = || {
                let calls = Cell::new(0);
                let err = connect_with(
                    &store,
                    &seen.notify(),
                    &|_| {},
                    host_id,
                    &host,
                    &connect_once(fail, &calls),
                )
                .unwrap_err();
                assert!(matches!(err, LinkError::AgentNotReady(_)));
            };
            probe();
            let first = state::load(&store)[host_id].checked.clone().unwrap();
            probe();
            probe();
            assert_eq!(host.calls().len(), lists, "{host_id}: {:?}", host.calls());
            assert_eq!(seen.count(), 1, "{host_id}: um aviso só");
            assert_eq!(state::load(&store)[host_id].checked, Some(first));
        }
    }

    /// Com consentimento, a instalação que falha no meio por um erro
    /// passageiro (`locate` do ssh) não grava nada: o estado já é `Missing`
    /// de antes, nunca o "pronto" de uma conferência anterior.
    #[test]
    fn connect_com_instalacao_que_falha_fica_missing() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-ag-tr", Consent::Always);
        record(
            &store,
            &|_, _, _| {},
            "h-ag-tr",
            Daemon::from_located(&Located::Ready {
                target: T,
                path: "p".into(),
            }),
        )
        .unwrap();
        assert!(matches!(
            daemon_of(&store, "h-ag-tr"),
            Some(Daemon::Installed { .. })
        ));
        let host = FakeHost {
            located: Some(|| Err(LocateError::Timeout)),
            ..Default::default()
        };
        let seen = Seen::default();
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &seen.notify(),
            &|_| {},
            "h-ag-tr",
            &host,
            &connect_once(|| LinkError::AgentNotReady(HooksLocated::Missing), &calls),
        )
        .unwrap_err();
        assert!(matches!(err, LinkError::AgentNotReady(_)));
        assert_eq!(calls.get(), 1, "sem nova tentativa");
        assert_eq!(host.calls(), vec!["locate"]);
        assert_eq!(daemon_of(&store, "h-ag-tr"), Some(Daemon::Missing));
    }

    /// Outros erros do link passam sem tocar no estado do host.
    #[test]
    fn connect_com_outro_erro_nao_mexe_no_host() {
        let store = Store::open_in_memory().unwrap();
        with_consent(&store, "h-ag-x", Consent::Always);
        let host = FakeHost::default();
        let seen = Seen::default();
        let calls = Cell::new(0);
        let err = connect_with(
            &store,
            &seen.notify(),
            &|_| {},
            "h-ag-x",
            &host,
            &connect_once(|| LinkError::HooksNotReady(HooksLocated::Missing), &calls),
        )
        .unwrap_err();
        assert_eq!(err.to_app_error().code, "remote.hooks_not_ready");
        assert_eq!(calls.get(), 1);
        assert!(host.calls().is_empty());
        assert_eq!(seen.count(), 0);
        assert_eq!(daemon_of(&store, "h-ag-x"), None);
    }
}
