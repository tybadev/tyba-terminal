//! A CLI pelo tailnet (S6), do lado do app que pergunta: `tyba hosts` (os
//! aparelhos pareados) e `tyba session|tab|pane ls -S <aparelho>` (a lista
//! de sessões do outro aparelho, lida do registro dele pelo portão de lá).
//! Na S6b, também `capture`, `wait` e `events` com `-S`, só com o que o
//! portão de lá já atende ao par pareado (`List`, a visão do registro,
//! `Attach`/`Detach` de ids listados): nenhum pedido novo no portão.
//!
//! Só leitura, e só pelo app aberto: a chave do aparelho e o nó do tailnet
//! vivem aqui. Cada `-S` abre uma conexão própria com o portão do outro lado
//! (não o link das abas remotas: nada aparece como aba nem fica de pé) e a
//! larga ao responder. O que vem de lá é entrada de fora: o layout passa
//! pelas regras do registro (tetos, ids repetidos, profundidade) e a lista é
//! montada pela mesma regra do app fechado ([`listing_from_registry`]), que
//! redige de novo rótulos e títulos com a redação deste app.

use std::sync::Arc;
use std::time::Duration;

use tauri::AppHandle;

use super::gate::registry::{peer_layout, visible_ptys};
use super::pairing::Direction;
use super::service::{DeviceView, Service};
use crate::cli::events::{self, Pending, Snapshot};
use crate::cli::from_daemon::listing_from_registry;
use crate::cli::{
    CaptureResult, ControlRequest, ControlResponse, HostEntry, HostListing, HostRef, Listing,
    WaitResult, EXIT_FAILURE, EXIT_TARGET, EXIT_TIMEOUT, EXIT_USAGE, SERVER_ONLY,
};
use crate::daemon::client::foreign_label;
use crate::daemon::client::{Connector, DaemonClient, Seen};
use crate::pty::ScreenRow;
use crate::session::redact::redact;
use crate::status::{OscParser, ShellEvent};
use tyba_ptyd::protocol::PtyInfo;

/// O prazo de spawn do cliente de uma conexão só de leitura (não abre nada).
const READ_ONLY_SPAWN_TIMEOUT: Duration = Duration::from_secs(20);

/// O prazo total do `-S`, do dial ao fim da lista: abaixo do teto de 10 s
/// com que a CLI espera o app (gate de correção da S6a). Os prazos do link
/// das abas remotas não mudam; só este atendimento desiste antes.
pub const LISTING_DEADLINE: Duration = Duration::from_secs(8);

/// Por que a lista de um aparelho não veio.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// O portão de lá não atendeu (ou não no prazo).
    Unreachable(String),
    /// Atendeu, mas a lista não serviu (recusa, layout inválido).
    Refused(String),
}

/// Conecta por `connector` e lê a lista, tudo dentro de `deadline`. Passado
/// o prazo, responde sem esperar: a tentativa segue numa thread até os
/// prazos dela e é largada (a conexão fecha quando ela acaba).
pub fn read_within(connector: Connector, deadline: Duration) -> Result<Listing, ReadFailure> {
    within(connector, deadline, |client| remote_listing(&client))
}

/// Conecta por `connector` e roda `read` com o cliente, tudo dentro de
/// `deadline` (ver [`read_within`]). O erro de `read` é uma recusa do
/// outro lado; o da conexão, "não alcançou".
pub fn within<T: Send + 'static>(
    connector: Connector,
    deadline: Duration,
    read: impl FnOnce(Arc<DaemonClient>) -> Result<T, String> + Send + 'static,
) -> Result<T, ReadFailure> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("tyba-cli-tailnet".into())
        .spawn(move || {
            let r = match DaemonClient::connect_via(connector, READ_ONLY_SPAWN_TIMEOUT) {
                Ok(client) => read(client).map_err(ReadFailure::Refused),
                Err(e) => Err(ReadFailure::Unreachable(e.to_string())),
            };
            let _ = tx.send(r);
        });
    if spawned.is_err() {
        return Err(ReadFailure::Unreachable("no thread".into()));
    }
    match rx.recv_timeout(deadline) {
        Ok(r) => r,
        Err(_) => Err(ReadFailure::Unreachable(format!(
            "no answer in {} s",
            deadline.as_secs()
        ))),
    }
}

const TAILNET_OFF: &str =
    "the tailnet is off in this TYBA (turn on [experimental] tailnet in ~/.tyba/config.toml)";

/// Os aparelhos pareados como a CLI os mostra.
pub fn host_entries(devices: &[DeviceView]) -> Vec<HostEntry> {
    devices
        .iter()
        .map(|d| HostEntry {
            id: d.id.clone(),
            name: foreign_label(d.name.clone()),
            needs_repair: d.needs_repair,
            connected_here: d.connected_here,
            last_used_at: d.last_used_at,
        })
        .collect()
}

/// O id (`tailnet:<chave>`) do aparelho que o dono digitou em `-S`: o id
/// inteiro ou o nome no tailnet, exato, **como o `tyba hosts` o mostra**
/// (limpo e redigido, [`host_entries`]): o nome que a redação mudou se acha
/// pelo texto mostrado, nunca pelo cru (S6b). Nome repetido não escolhe
/// sozinho.
pub fn resolve_device(devices: &[DeviceView], wanted: &str) -> Result<String, ControlResponse> {
    let wanted = wanted.trim();
    let by_id: Vec<_> = devices.iter().filter(|d| d.id == wanted).collect();
    let found = if by_id.is_empty() {
        devices
            .iter()
            .filter(|d| foreign_label(d.name.clone()).as_deref() == Some(wanted))
            .collect()
    } else {
        by_id
    };
    match found.as_slice() {
        [d] if d.needs_repair => Err(ControlResponse::error(
            EXIT_FAILURE,
            format!("{wanted} must be paired again before it can be reached"),
        )),
        // Mão única: este só deixou o outro acessar (o cliente nem disca).
        [d] if !d.access.allows(Direction::Out) => Err(ControlResponse::error(
            EXIT_FAILURE,
            format!("{wanted} can reach this TYBA, but this TYBA cannot reach it (pair from here to reach it)"),
        )),
        [d] => Ok(d.id.clone()),
        [] => Err(ControlResponse::error(
            EXIT_TARGET,
            format!("no paired device '{wanted}' (see `tyba hosts`)"),
        )),
        _ => Err(ControlResponse::error(
            EXIT_TARGET,
            format!(
                "more than one paired device is named '{wanted}'; use its id from `tyba hosts`"
            ),
        )),
    }
}

/// A lista de sessões do daemon do outro lado, pelo `client` já conectado
/// ao portão de lá. O layout que chega é conferido como entrada de fora e
/// limpo como o portão limpa.
pub fn remote_listing(client: &DaemonClient) -> Result<Listing, String> {
    remote_view(client).map(|(listing, _)| listing)
}

/// [`remote_listing`] e os PTYs da grade de lá (o tamanho de cada um, para
/// o `capture -S`).
fn remote_view(client: &DaemonClient) -> Result<(Listing, Vec<PtyInfo>), String> {
    let (_, layout) = client.registry_get()?;
    layout.validate().map_err(|e| {
        format!(
            "the other device sent an invalid list: {}",
            e.public_message()
        )
    })?;
    if layout.max_pane_depth() > tyba_registry::tree::MAX_PANE_DEPTH {
        return Err("the other device sent an invalid list: panes too deep".into());
    }
    let ptys = client.list()?;
    // O mesmo recorte e a mesma limpeza do portão de lá
    // ([`peer_layout`]): um par forjado (ou de outra versão) não põe
    // controle, bidi nem invisível nos rótulos e títulos deste terminal.
    let layout = peer_layout(layout, &visible_ptys(&ptys));
    let listing = listing_from_registry(&layout, &ptys);
    Ok((listing, ptys))
}

/// Texto que pode ter vindo do outro aparelho (erro do cliente): redigido e
/// sem caractere de controle, antes de ir ao terminal de quem chamou.
fn clean(text: &str) -> String {
    redact(text)
        .chars()
        .map(|c| {
            if c.is_control() || (tyba_redact::invisible(c) && !tyba_redact::composes(c)) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

fn service(app: &AppHandle) -> Result<Arc<Service>, ControlResponse> {
    super::commands::service(app).map_err(|_| ControlResponse::error(EXIT_FAILURE, TAILNET_OFF))
}

/// O código do serviço como mensagem da CLI.
fn failed(code: String) -> ControlResponse {
    let message = match code.as_str() {
        "disabled" => TAILNET_OFF.to_string(),
        "not_running" => "the tailnet node is not running in this TYBA".to_string(),
        other => format!("tailnet: {}", clean(other)),
    };
    ControlResponse::error(EXIT_FAILURE, message)
}

fn to_response<T: serde::Serialize>(value: &T) -> ControlResponse {
    match serde_json::to_value(value) {
        Ok(v) => ControlResponse::ok(v),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// `tyba hosts`.
pub fn hosts(app: &AppHandle) -> ControlResponse {
    let s = match service(app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match s.devices() {
        Ok(devices) => to_response(&host_entries(&devices)),
        Err(code) => failed(code),
    }
}

/// O aparelho que o dono digitou em `-S`, resolvido e pronto para discar:
/// a forma única dele (para a resposta) e o conector.
fn reach(app: &AppHandle, server: &str) -> Result<(HostRef, Connector), ControlResponse> {
    let s = service(app)?;
    let devices = s.devices().map_err(failed)?;
    let id = resolve_device(&devices, server)?;
    let (dial, name) = s.dial_for(&id).map_err(failed)?;
    let host = HostRef {
        id,
        name: foreign_label(name),
    };
    Ok((host, Connector::Tailnet(Arc::new(dial))))
}

/// Como o aparelho aparece nas mensagens.
fn shown(host: &HostRef) -> String {
    host.name.clone().unwrap_or_else(|| host.id.clone())
}

/// A recusa passageira do portão de lá (taxa ou leituras demais em curso,
/// [`super::gate::registry::REGISTRY_BUSY`]): repete-se, não é aparelho
/// perdido (gate do T8b).
pub fn is_busy(error: &str) -> bool {
    error.contains(super::gate::registry::REGISTRY_BUSY)
}

const BUSY: &str = "is busy answering list requests; try again in a moment";

/// A falha de leitura como resposta da CLI.
fn read_failure(host: &HostRef, failure: ReadFailure) -> ControlResponse {
    let shown = shown(host);
    match failure {
        ReadFailure::Refused(e) if is_busy(&e) => {
            ControlResponse::error(EXIT_FAILURE, format!("{shown} {BUSY}"))
        }
        ReadFailure::Unreachable(e) => ControlResponse::error(
            EXIT_FAILURE,
            format!("could not reach {shown}: {}", clean(&e)),
        ),
        ReadFailure::Refused(e) => {
            ControlResponse::error(EXIT_FAILURE, format!("{shown}: {}", clean(&e)))
        }
    }
}

/// Um pedido com `server` (`-S`). Só leitura: `ls`, `capture` e `wait`
/// (o `events` é um fluxo, ver [`events`]). Qualquer outro é recusado sem
/// agir aqui nem lá (a CLI já não o manda).
pub fn serve(
    app: &AppHandle,
    request: &ControlRequest,
    server: &str,
    connected: &dyn Fn() -> bool,
) -> ControlResponse {
    if !matches!(request.op.as_str(), "ls" | "capture" | "wait") {
        return ControlResponse::error(EXIT_USAGE, SERVER_ONLY);
    }
    let (host, connector) = match reach(app, server) {
        Ok(x) => x,
        Err(r) => return r,
    };
    match request.op.as_str() {
        "ls" => match read_within(connector, LISTING_DEADLINE) {
            // A resposta leva o aparelho resolvido: é o que a CLI exige para
            // dizer que a lista é dele ([`HostListing`]).
            Ok(listing) => to_response(&HostListing { host, listing }),
            Err(f) => read_failure(&host, f),
        },
        "capture" => capture_on(connector, host, request),
        _ => wait_on(connector, host, request, connected),
    }
}

/// Um pane do outro aparelho, achado na lista de lá pelo mesmo contrato do
/// alvo local (`-s`/`-t`, id, rótulo, posição, fim do id).
struct Found {
    client: Arc<DaemonClient>,
    pane: String,
    id: uuid::Uuid,
    rows: u16,
    cols: u16,
    /// O processo do pane já saiu lá (o PTY segue listado até o kill).
    exited: bool,
}

/// Conecta, lê a lista de lá e acha o pane, tudo no prazo do `-S`. A dica
/// das mensagens de alvo aponta para o `ls` do aparelho, não o daqui.
fn find_pane(
    connector: Connector,
    host: &HostRef,
    request: &ControlRequest,
) -> Result<Found, ControlResponse> {
    let wanted = request.clone();
    let found = within(connector, LISTING_DEADLINE, move |client| {
        let (listing, ptys) = remote_view(&client)?;
        let target = wanted.target.as_deref().unwrap_or("");
        let pane = match crate::cli::resolve_pane(&listing, &wanted, target) {
            Ok(pane) => pane,
            // O alvo não está lá: não é falha do aparelho.
            Err(r) => return Ok(Err(r)),
        };
        let pty = uuid::Uuid::parse_str(&pane)
            .ok()
            .and_then(|id| ptys.iter().find(|p| p.id == id))
            .ok_or("the pane has no live terminal")?;
        Ok(Ok(Found {
            exited: pty.exited.is_some(),
            id: pty.id,
            rows: pty.rows,
            cols: pty.cols,
            client,
            pane,
        }))
    });
    match found {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(mut r)) => {
            r.error = r.error.map(|e| remote_hint(&e, &shown(host)));
            Err(r)
        }
        Err(f) => Err(read_failure(host, f)),
    }
}

/// A recusa de alvo com as dicas (`see \`tyba … ls\``) apontando para o
/// aparelho.
fn remote_hint(message: &str, host: &str) -> String {
    let with = |cmd: &str| format!("`{cmd} -S {host}");
    message
        .replace("`tyba pane ls", &with("tyba pane ls"))
        .replace("`tyba tab ls", &with("tyba tab ls"))
        .replace("`tyba session ls", &with("tyba session ls"))
        .replace("`tyba ls`", &format!("{}`", with("tyba pane ls")))
}

/// As linhas do pane de lá, sem controle nem invisível ANTES da redação:
/// um segredo partido por um invisível volta inteiro e é redigido (a mesma
/// ordem do [`super::gate::registry::peer_text`]).
fn peer_rows(rows: Vec<ScreenRow>) -> Vec<ScreenRow> {
    rows.into_iter()
        .map(|row| ScreenRow {
            text: row
                .text
                .chars()
                .filter(|c| {
                    !c.is_control() && (tyba_redact::composes(*c) || !tyba_redact::invisible(*c))
                })
                .collect(),
            wrapped: row.wrapped,
        })
        .collect()
}

/// `tyba capture <pane> -S <aparelho>`: o anel do PTY de lá, lido por um
/// `Attach` só de leitura ([`DaemonClient::observe`]), interpretado num
/// terminal do tamanho dele e redigido aqui como o `capture` local
/// ([`crate::cli::capture_lines`]). Tudo no prazo do `-S`.
pub fn capture_on(
    connector: Connector,
    host: HostRef,
    request: &ControlRequest,
) -> ControlResponse {
    let started = std::time::Instant::now();
    let found = match find_pane(connector, &host, request) {
        Ok(f) => f,
        Err(r) => return r,
    };
    let left = LISTING_DEADLINE.saturating_sub(started.elapsed());
    let Found {
        client,
        pane,
        id,
        rows,
        cols,
        // O anel de um pane que já saiu ainda se lê (a tela que ficou).
        exited: _,
    } = found;
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("tyba-cli-tailnet-capture".into())
        .spawn(move || {
            let mut ring = Vec::new();
            let r = client.observe(id, &mut |seen| {
                if let Seen::Ring { bytes, .. } = seen {
                    ring = bytes.to_vec();
                }
                false
            });
            let _ = tx.send(r.map(|()| ring));
        });
    if spawned.is_err() {
        return read_failure(&host, ReadFailure::Unreachable("no thread".into()));
    }
    let ring = match rx.recv_timeout(left) {
        Ok(Ok(ring)) => ring,
        Ok(Err(e)) => return read_failure(&host, ReadFailure::Refused(e)),
        Err(_) => {
            return read_failure(
                &host,
                ReadFailure::Unreachable(format!("no answer in {} s", LISTING_DEADLINE.as_secs())),
            )
        }
    };
    let rows = peer_rows(crate::pty::rows_of_output(&ring, rows, cols));
    to_response(&CaptureResult {
        pane,
        lines: crate::cli::capture_lines(rows, request),
        host: Some(host),
    })
}

/// O ciclo de comando que os marcadores OSC 133 da saída de lá contam:
/// `A`/`B` prompt, `C` comando rodando, `D` fim (com código).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// Algum marcador passou: o shell tem a integração do TYBA.
    pub seen: bool,
    /// O último marcador foi o `C`.
    pub running: bool,
    /// O código do último `D`.
    pub last_exit: Option<i32>,
    /// Um comando que rodava fechou (o `D` depois de um `C`).
    pub ended: Option<i32>,
}

impl Marks {
    pub fn feed(&mut self, parser: &mut OscParser, bytes: &[u8]) {
        for event in parser.feed(bytes) {
            match event {
                ShellEvent::PromptStart | ShellEvent::InputStart => {
                    self.seen = true;
                    self.running = false;
                }
                ShellEvent::CommandStart => {
                    self.seen = true;
                    self.running = true;
                }
                ShellEvent::CommandEnd(code) => {
                    self.seen = true;
                    if self.running {
                        self.ended = Some(code);
                    }
                    self.running = false;
                    self.last_exit = Some(code);
                }
                _ => {}
            }
        }
    }
}

/// `tyba wait <pane> -S <aparelho>`: o mesmo `Attach` só de leitura do
/// `capture -S`, aberto até o comando de lá fechar. Quem diz o ciclo são os
/// marcadores OSC 133 do anel e da saída ao vivo ([`Marks`]); sem nenhum no
/// anel, não há como saber (shell sem integração, ou o comando empurrou os
/// marcadores para fora do anel) e o pedido é recusado, como o local. Pane
/// cujo shell já saiu também, como o local.
pub fn wait_on(
    connector: Connector,
    host: HostRef,
    request: &ControlRequest,
    connected: &dyn Fn() -> bool,
) -> ControlResponse {
    let Found {
        client,
        pane,
        id,
        exited,
        ..
    } = match find_pane(connector, &host, request) {
        Ok(f) => f,
        Err(r) => return r,
    };
    if exited {
        return ControlResponse::error(EXIT_FAILURE, NO_TERMINAL);
    }
    let deadline = request
        .timeout_ms
        .map(|ms| std::time::Instant::now() + Duration::from_millis(ms));
    match wait_for(client, id, deadline, connected) {
        Ok((exit_code, waited)) => to_response(&WaitResult {
            pane,
            exit_code,
            waited,
            host: Some(host),
        }),
        Err(WaitEnd::Timeout) => ControlResponse::error(
            EXIT_TIMEOUT,
            format!("the command in pane {pane} is still running; --for timed out"),
        ),
        Err(WaitEnd::Fail(message)) => ControlResponse::error(EXIT_FAILURE, message),
        Err(WaitEnd::Lost(e)) => read_failure(&host, ReadFailure::Unreachable(e)),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum WaitEnd {
    Timeout,
    /// A mensagem da CLI (fixa, nada do outro lado).
    Fail(&'static str),
    /// A conexão com o aparelho falhou (ou não respondeu no prazo).
    Lost(String),
}

/// De quanto em quanto tempo o [`wait_for`] confere quem chamou e o prazo,
/// venha saída ou não.
const WAIT_TICK: Duration = Duration::from_millis(250);

/// O ciclo do [`wait_on`]: `(exit_code, waited)` como o `WaitResult`.
///
/// O `observe` roda numa thread; esta confere a cada [`WAIT_TICK`] o
/// `--for` e se quem chamou ainda está lá, chegue saída ou não (gate da
/// S6b: um pane que imprime sem parar nunca deixava o prazo vencer). O
/// anel tem de chegar em [`LISTING_DEADLINE`] (ou no `--for`, se antes):
/// senão é "não alcançou". Quem desiste daqui manda a thread parar no
/// próximo pedaço; a conexão fecha quando ela acaba.
pub fn wait_for(
    client: Arc<DaemonClient>,
    id: uuid::Uuid,
    deadline: Option<std::time::Instant>,
    connected: &dyn Fn() -> bool,
) -> Result<(Option<i32>, bool), WaitEnd> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    let stop = Arc::new(AtomicBool::new(false));
    let attached = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let (worker_stop, worker_attached) = (Arc::clone(&stop), Arc::clone(&attached));
    let spawned = std::thread::Builder::new()
        .name("tyba-cli-tailnet-wait".into())
        .spawn(move || {
            let mut parser = OscParser::new();
            let mut marks = Marks::default();
            let mut outcome: Option<Result<(Option<i32>, bool), WaitEnd>> = None;
            let observed = client.observe(id, &mut |seen| {
                match seen {
                    Seen::Ring { exited: true, .. } => {
                        outcome = Some(Err(WaitEnd::Fail(NO_TERMINAL)));
                    }
                    Seen::Ring { bytes, .. } => {
                        worker_attached.store(true, Ordering::SeqCst);
                        marks.feed(&mut parser, bytes);
                        // O que fechou no anel é passado.
                        marks.ended = None;
                        if !marks.seen {
                            outcome = Some(Err(WaitEnd::Fail(NO_MARKS)));
                        } else if !marks.running {
                            outcome = Some(Ok((marks.last_exit, false)));
                        }
                    }
                    Seen::Output(bytes) => {
                        marks.feed(&mut parser, bytes);
                        if let Some(code) = marks.ended {
                            outcome = Some(Ok((Some(code), true)));
                        }
                    }
                    Seen::Exit(_) => outcome = Some(Err(WaitEnd::Fail(CLOSED_FIRST))),
                    Seen::Tick => {}
                }
                outcome.is_none() && !worker_stop.load(Ordering::SeqCst)
            });
            let r = match (outcome, observed) {
                (Some(r), _) => r,
                (None, Err(e)) => Err(WaitEnd::Lost(e)),
                (None, Ok(())) => Err(WaitEnd::Fail(CLOSED_FIRST)),
            };
            let _ = tx.send(r);
        });
    if spawned.is_err() {
        return Err(WaitEnd::Lost("no thread".into()));
    }
    let attach_by = std::time::Instant::now() + LISTING_DEADLINE;
    let give_up = |end: WaitEnd| {
        stop.store(true, Ordering::SeqCst);
        Err(end)
    };
    loop {
        match rx.recv_timeout(WAIT_TICK) {
            Ok(r) => return r,
            Err(RecvTimeoutError::Disconnected) => return give_up(WaitEnd::Fail(CLOSED_FIRST)),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = std::time::Instant::now();
        if !connected() {
            return give_up(WaitEnd::Fail("the caller stopped waiting"));
        }
        if deadline.is_some_and(|d| now >= d) {
            return give_up(WaitEnd::Timeout);
        }
        if !attached.load(Ordering::SeqCst) && now >= attach_by {
            return give_up(WaitEnd::Lost(format!(
                "no answer in {} s",
                LISTING_DEADLINE.as_secs()
            )));
        }
    }
}

const NO_TERMINAL: &str = "the pane has no live terminal";
const NO_MARKS: &str = "cannot tell when the command ends: the pane shows no TYBA shell integration in its recent output (bash and zsh only)";
const CLOSED_FIRST: &str = "the terminal closed before the command finished";

/// Quantos `tyba events -S` ao mesmo tempo neste app: cada um segura uma
/// conexão com o portão de um aparelho e relê a lista de lá.
pub const MAX_REMOTE_EVENTS: usize = 4;
/// De quanto em quanto tempo o `events -S` relê a lista de lá (o portão
/// recusa o `RegistryWatch` ao par, S6a).
pub const REMOTE_EVENTS_POLL: Duration = Duration::from_secs(2);

static REMOTE_EVENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct EventsSlot;

impl EventsSlot {
    fn take() -> Option<Self> {
        use std::sync::atomic::Ordering;
        // Toma e devolve na hora se passou do teto (sem `fetch_update`, que o
        // stable novo marca como deprecated). A vaga recusada não pode nascer:
        // ao cair, devolveria uma vaga que não tomou.
        if REMOTE_EVENTS.fetch_add(1, Ordering::SeqCst) < MAX_REMOTE_EVENTS {
            Some(EventsSlot)
        } else {
            REMOTE_EVENTS.fetch_sub(1, Ordering::SeqCst);
            None
        }
    }
}

impl Drop for EventsSlot {
    fn drop(&mut self) {
        REMOTE_EVENTS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// `tyba events -S <aparelho>`: o primeiro quadro é o `snapshot` com o
/// `host`; depois, a cada [`REMOTE_EVENTS_POLL`], a diferença da lista de
/// lá no formato do `events` local ([`events::diff`]), sem `agent` (o par
/// não recebe estado de agente). O aparelho que para de responder fecha o
/// fluxo com `closed`/[`events::REMOTE_LOST`]. `emit` devolve `false` quando
/// o cliente sumiu; `alive` diz se segue (app fechando, cliente presente).
/// Falha antes do primeiro quadro: a resposta de erro.
pub fn events(
    app: &AppHandle,
    server: &str,
    emit: &mut dyn FnMut(Pending) -> bool,
    alive: &dyn Fn() -> bool,
) -> Result<(), ControlResponse> {
    let Some(_slot) = EventsSlot::take() else {
        return Err(ControlResponse::error(
            EXIT_FAILURE,
            "too many `tyba events -S` open; close one and try again",
        ));
    };
    let (host, connector) = reach(app, server)?;
    let (client, listing) = within(connector, LISTING_DEADLINE, |client| {
        let listing = remote_listing(&client)?;
        Ok((client, listing))
    })
    .map_err(|f| read_failure(&host, f))?;
    stream_events(
        host,
        listing,
        || reread(&client, LISTING_DEADLINE, alive),
        REMOTE_EVENTS_POLL,
        emit,
        alive,
    );
    Ok(())
}

/// Uma releitura do [`events`] numa thread, no prazo do `-S` (os prazos do
/// cliente remoto passam de 20 s por pedido) e olhando `alive` enquanto
/// espera: quem chamou e saiu solta a vaga logo (gate da S6b).
fn reread(
    client: &Arc<DaemonClient>,
    deadline: Duration,
    alive: &dyn Fn() -> bool,
) -> Result<Listing, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let client = Arc::clone(client);
    std::thread::Builder::new()
        .name("tyba-cli-tailnet-events".into())
        .spawn(move || {
            let _ = tx.send(remote_listing(&client));
        })
        .map_err(|e| e.to_string())?;
    let until = std::time::Instant::now() + deadline;
    loop {
        match rx.recv_timeout(WAIT_TICK) {
            Ok(r) => return r,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the reread stopped".into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !alive() {
            return Err("the caller left".into());
        }
        if std::time::Instant::now() >= until {
            return Err(format!("no answer in {} s", deadline.as_secs()));
        }
    }
}

/// O fluxo do [`events`], com a releitura em `read` (o teste a troca).
pub fn stream_events(
    host: HostRef,
    listing: Listing,
    mut read: impl FnMut() -> Result<Listing, String>,
    poll: Duration,
    emit: &mut dyn FnMut(Pending) -> bool,
    alive: &dyn Fn() -> bool,
) {
    let snapshot = Snapshot {
        through_seq: 0,
        listing,
        host: Some(host),
    };
    let Ok(payload) = serde_json::to_string(&snapshot) else {
        return;
    };
    if !emit(Pending {
        kind: "snapshot",
        revision: 0,
        payload,
    }) {
        return;
    }
    let mut current = snapshot.listing;
    let mut revision = 0;
    let step = poll.min(Duration::from_millis(250));
    loop {
        let next = std::time::Instant::now() + poll;
        while std::time::Instant::now() < next {
            if !alive() {
                return;
            }
            std::thread::sleep(step.min(next.saturating_duration_since(std::time::Instant::now())));
        }
        if !alive() {
            return;
        }
        let fresh = match read() {
            Ok(l) => l,
            // Quem chamou saiu durante a releitura: nada a avisar.
            Err(_) if !alive() => return,
            // O portão de lá está ocupado (taxa): tenta de novo na próxima
            // volta, no mesmo intervalo (gate do T8b).
            Err(e) if is_busy(&e) => continue,
            Err(_) => {
                let _ = emit(Pending {
                    kind: "closed",
                    revision,
                    payload: format!(r#"{{"reason":"{}"}}"#, events::REMOTE_LOST),
                });
                return;
            }
        };
        if !alive() {
            return;
        }
        if fresh == current {
            continue;
        }
        revision += 1;
        for event in events::diff(&current, &fresh) {
            let Ok(payload) = serde_json::to_string(&event) else {
                continue;
            };
            if !emit(Pending {
                kind: events::event_type(&event),
                revision,
                payload,
            }) {
                return;
            }
        }
        current = fresh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tailnet::pairing::Access;

    fn device(id: &str, name: Option<&str>, needs_repair: bool) -> DeviceView {
        DeviceView {
            id: id.into(),
            name: name.map(String::from),
            label: None,
            stable_node_id: "nX".into(),
            login: "dono@example.com".into(),
            created_at: 1,
            last_used_at: None,
            needs_repair,
            connected_here: 0,
            access: Access::Both,
        }
    }

    const A: &str = "tailnet:aaaa";
    const B: &str = "tailnet:bbbb";
    const C: &str = "tailnet:cccc";

    #[test]
    fn a_device_is_found_by_its_id_or_its_exact_name() {
        let devices = [
            device(A, Some("tyba-a1b2c3"), false),
            device(B, Some("twin"), false),
            device(C, Some("twin"), false),
        ];
        assert_eq!(resolve_device(&devices, A).unwrap(), A);
        assert_eq!(resolve_device(&devices, " tyba-a1b2c3 ").unwrap(), A);
        // O id vence o nome; nome repetido não escolhe.
        let twin = resolve_device(&devices, "twin").unwrap_err();
        assert_eq!(twin.code, Some(EXIT_TARGET));
        assert!(twin.error.unwrap().contains("tyba hosts"));
        assert_eq!(resolve_device(&devices, B).unwrap(), B);
        // Prefixo do nome ou do id não vale.
        for partial in ["tyba-a1", "tailnet:aa", "aaaa", ""] {
            let r = resolve_device(&devices, partial).unwrap_err();
            assert_eq!(r.code, Some(EXIT_TARGET), "{partial}");
        }
    }

    /// Adiado da S6a: o `-S` acha o aparelho pelo nome que o `tyba hosts`
    /// mostra. Nome que a redação mudou não se acha pelo cru; dois nomes que
    /// ficam iguais depois da redação não escolhem.
    #[test]
    fn a_device_is_found_by_the_name_tyba_hosts_shows() {
        let devices = [
            device(A, Some("box AKIAZZZZEXAMPLE00000"), false),
            device(B, Some("box AKIAYYYYEXAMPLE11111"), false),
            device(C, Some("plain\u{1b}[31m"), false),
        ];
        let shown = host_entries(&devices);
        let a_shown = shown[0].name.clone().unwrap();
        assert_ne!(a_shown, "box AKIAZZZZEXAMPLE00000", "a redação mudou");
        // O cru não acha mais nada.
        let raw = resolve_device(&devices, "box AKIAZZZZEXAMPLE00000").unwrap_err();
        assert_eq!(raw.code, Some(EXIT_TARGET));
        // O mostrado é o dos dois: não escolhe.
        assert_eq!(shown[1].name.as_deref(), Some(a_shown.as_str()));
        let twin = resolve_device(&devices, &a_shown).unwrap_err();
        assert_eq!(twin.code, Some(EXIT_TARGET));
        assert!(twin.error.unwrap().contains("more than one"));
        // O nome que o `hosts` não mostra (controle) só se acha pelo id.
        assert_eq!(shown[2].name, None);
        assert!(resolve_device(&devices, "plain\u{1b}[31m").is_err());
        assert_eq!(resolve_device(&devices, C).unwrap(), C);
        // E o nome mostrado de um aparelho só ainda acha.
        let one = [device(A, Some("box AKIAZZZZEXAMPLE00000"), false)];
        assert_eq!(resolve_device(&one, &a_shown).unwrap(), A);
    }

    /// Mão única: o aparelho que só acessa este não é alvo do `-S`.
    #[test]
    fn a_device_this_one_cannot_reach_is_refused() {
        let mut d = device(A, Some("tyba-a1b2c3"), false);
        d.access = Access::Incoming;
        let r = resolve_device(&[d.clone()], "tyba-a1b2c3").unwrap_err();
        assert_eq!(r.code, Some(EXIT_FAILURE));
        assert!(r.error.unwrap().contains("cannot reach it"));
        d.access = Access::Outgoing;
        assert_eq!(resolve_device(&[d], "tyba-a1b2c3").unwrap(), A);
    }

    #[test]
    fn a_device_that_needs_repairing_is_refused() {
        let devices = [device(A, Some("tyba-a1b2c3"), true)];
        let r = resolve_device(&devices, "tyba-a1b2c3").unwrap_err();
        assert_eq!(r.code, Some(EXIT_FAILURE));
        assert!(r.error.unwrap().contains("paired again"));
    }

    /// Um par forjado: atende como um daemon pelo portão, com um layout cujos
    /// rótulos trazem bidi e invisíveis.
    struct ForgedPeer(tyba_registry::Layout, uuid::Uuid);

    impl crate::daemon::client::Dial for ForgedPeer {
        fn dial(
            &self,
        ) -> Result<(std::os::unix::net::UnixStream, crate::daemon::client::Keep), String> {
            use tyba_ptyd::protocol::{
                read_frame, write_frame, Frame, PtyInfo, RegistryVersion, Reply, Request, Sweep,
            };
            let (ours, theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            let (layout, pty) = (self.0.clone(), self.1);
            std::thread::spawn(move || {
                let mut out = theirs.try_clone().unwrap();
                let mut input = std::io::BufReader::new(theirs);
                while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                    let frame = match f.header {
                        Request::Hello { v } => Frame::new(Reply::HelloOk { v, pid: 1 }),
                        Request::List { seq } => Frame::new(Reply::Ptys {
                            seq,
                            ptys: vec![PtyInfo {
                                id: pty,
                                pid: None,
                                cols: 80,
                                rows: 24,
                                exited: None,
                                meta: None,
                                sweep: Sweep::Never,
                                attached: false,
                                label: None,
                            }],
                        }),
                        Request::RegistryGet { seq } => Frame::with_body(
                            Reply::Registry {
                                seq,
                                version: RegistryVersion {
                                    instance: uuid::Uuid::nil(),
                                    generation: 1,
                                },
                            },
                            serde_json::to_vec(&layout).unwrap(),
                        ),
                        _ => continue,
                    };
                    if write_frame(&mut out, &frame).is_err() {
                        return;
                    }
                }
            });
            Ok((ours, Arc::new(())))
        }
    }

    /// Gate da S6a: o lado que lê limpa como o portão. Um par forjado manda
    /// `"ok\u{202E}txt.exe"` e invisíveis no rótulo e no título; nada disso
    /// chega à lista nem à tabela do `tyba session|tab ls -S`.
    #[test]
    fn a_forged_peer_cannot_put_bidi_or_invisibles_in_the_listing() {
        use tyba_registry::{Layout, Session, Tab};
        let pty = uuid::Uuid::new_v4();
        let mut tab = Tab::from_pty(pty);
        tab.title = Some("build\u{2066}x\u{2069}".into());
        let mut zero_width = Tab::from_view("diff\u{200B}:x");
        zero_width.title = Some("a\u{200B}b".into());
        let mut session = Session::new("ok\u{202E}txt.exe", None, tab, Default::default());
        session.tabs.push(zero_width);
        let layout = Layout {
            active_session: Some(session.id),
            sessions: vec![session],
        };
        let client = DaemonClient::connect_via(
            Connector::Bridge(Arc::new(ForgedPeer(layout, pty))),
            Duration::from_secs(5),
        )
        .unwrap();
        let listing = remote_listing(&client).unwrap();
        let json = serde_json::to_string(&listing).unwrap();
        for bad in ['\u{202E}', '\u{2066}', '\u{2069}', '\u{200B}'] {
            assert!(!json.contains(bad), "{bad:?} saiu: {json:?}");
        }
        assert_eq!(listing.workspaces[0].panes[0].id, pty.to_string());
    }

    /// Um portão que aceita a conexão e nunca responde (aparelho fora do
    /// ar, ou travado).
    struct Silent(std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>);

    impl crate::daemon::client::Dial for Silent {
        fn dial(
            &self,
        ) -> Result<(std::os::unix::net::UnixStream, crate::daemon::client::Keep), String> {
            let (ours, theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            self.0.lock().unwrap().push(theirs);
            Ok((ours, Arc::new(())))
        }
    }

    /// Gate de correção da S6a: o `-S` responde "não alcançou" dentro do
    /// prazo dele, sem esperar os prazos do cliente remoto (20 s e mais).
    #[test]
    fn an_unreachable_device_answers_within_the_deadline() {
        let dial = Arc::new(Silent(Default::default()));
        let started = std::time::Instant::now();
        let r = read_within(Connector::Bridge(dial), Duration::from_millis(300));
        assert!(matches!(r, Err(ReadFailure::Unreachable(_))), "{r:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            LISTING_DEADLINE < Duration::from_secs(10),
            "abaixo do teto da CLI"
        );
    }

    /// As mensagens de erro vindas do par também saem sem bidi e invisíveis.
    #[test]
    fn error_text_from_the_peer_is_cleaned() {
        let shown = clean("ok\u{202E}txt.exe \u{200B}\u{2066}\u{1b}[31m");
        assert!(!shown
            .chars()
            .any(|c| c.is_control() || tyba_redact::invisible(c)));
        assert!(shown.starts_with("ok?txt.exe"), "{shown:?}");
        // Emoji composto passa inteiro.
        assert_eq!(clean("👩\u{200D}💻 ⚙\u{FE0F}"), "👩\u{200D}💻 ⚙\u{FE0F}");
    }

    /// O nome vem do coordenador (texto de fora): sai redigido.
    #[test]
    fn host_names_leave_redacted() {
        let devices = [device(A, Some("box AKIAZZZZEXAMPLE00000"), false)];
        let hosts = host_entries(&devices);
        assert!(!hosts[0].name.as_deref().unwrap().contains("AKIAZZZZ"));
        assert_eq!(hosts[0].id, A);
    }

    // ======================= S6b: capture, wait, events =====================

    /// Um aparelho de mentira atrás do "portão": um PTY da grade com `ring`
    /// no anel e, depois do `Attach`, os pedaços de `live` (e o `Exit`, se
    /// `exit`). Guarda cada pedido que chegou, de todas as conexões.
    #[derive(Clone)]
    struct Device {
        pty: uuid::Uuid,
        ring: Vec<u8>,
        live: Vec<Vec<u8>>,
        exit: Option<Option<i32>>,
        seen: Arc<std::sync::Mutex<Vec<tyba_ptyd::protocol::Request>>>,
        /// O processo do PTY já saiu (no `List` e no `Attached`).
        dead: bool,
        /// Tamanho que o `List` diz.
        size: (u16, u16),
        /// O `Attach` é recusado (o portão de lá falhou).
        refuse_attach: bool,
        /// Ligado: `List`, `RegistryGet` e `Attach` ficam sem resposta
        /// (aparelho que parou de responder).
        mute: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Device {
        fn new(ring: &[u8]) -> Self {
            Device {
                pty: uuid::Uuid::new_v4(),
                ring: ring.to_vec(),
                live: Vec::new(),
                exit: None,
                seen: Arc::default(),
                dead: false,
                size: (4, 20),
                refuse_attach: false,
                mute: Arc::default(),
            }
        }

        fn layout(&self) -> tyba_registry::Layout {
            use tyba_registry::{Layout, Session, Tab};
            let mut tab = Tab::from_pty(self.pty);
            tab.title = Some("build".into());
            let session = Session::new("api", None, tab, Default::default());
            Layout {
                active_session: Some(session.id),
                sessions: vec![session],
            }
        }

        fn connector(&self) -> Connector {
            Connector::Bridge(Arc::new(self.clone()))
        }

        fn requests(&self) -> Vec<tyba_ptyd::protocol::Request> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl crate::daemon::client::Dial for Device {
        fn dial(
            &self,
        ) -> Result<(std::os::unix::net::UnixStream, crate::daemon::client::Keep), String> {
            use tyba_ptyd::protocol::{
                read_frame, write_frame, Frame, PtyInfo, RegistryVersion, Reply, Request, Sweep,
            };
            let (ours, theirs) =
                std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
            let me = self.clone();
            std::thread::spawn(move || {
                let mut out = theirs.try_clone().unwrap();
                let mut input = std::io::BufReader::new(theirs);
                while let Ok(Some(f)) = read_frame::<Request>(&mut input) {
                    me.seen.lock().unwrap().push(f.header.clone());
                    let muted = me.mute.load(std::sync::atomic::Ordering::SeqCst);
                    let dead = me.dead.then_some(Some(0));
                    let frames = match f.header {
                        Request::List { .. }
                        | Request::RegistryGet { .. }
                        | Request::Observe { .. }
                            if muted =>
                        {
                            continue
                        }
                        Request::Observe { seq, .. } if me.refuse_attach => {
                            vec![Frame::new(Reply::Error {
                                seq,
                                message: "portão fora".into(),
                            })]
                        }
                        Request::Hello { v } => vec![Frame::new(Reply::HelloOk { v, pid: 1 })],
                        Request::List { seq } => vec![Frame::new(Reply::Ptys {
                            seq,
                            ptys: vec![PtyInfo {
                                id: me.pty,
                                pid: None,
                                cols: me.size.1,
                                rows: me.size.0,
                                exited: dead,
                                meta: None,
                                sweep: Sweep::Never,
                                attached: true,
                                label: None,
                            }],
                        })],
                        Request::RegistryGet { seq } => vec![Frame::with_body(
                            Reply::Registry {
                                seq,
                                version: RegistryVersion {
                                    instance: uuid::Uuid::nil(),
                                    generation: 1,
                                },
                            },
                            serde_json::to_vec(&me.layout()).unwrap(),
                        )],
                        Request::Observe { seq, id } if id == me.pty => {
                            let mut frames = vec![Frame::with_body(
                                Reply::Attached {
                                    seq,
                                    id,
                                    exited: dead,
                                    seen: 0,
                                    lost: 0,
                                    start: Some(0),
                                },
                                me.ring.clone(),
                            )];
                            for chunk in &me.live {
                                frames.push(Frame::with_body(Reply::Output { id }, chunk.clone()));
                            }
                            if let Some(code) = me.exit {
                                frames.push(Frame::new(Reply::Exit { id, code }));
                            }
                            frames
                        }
                        Request::Observe { seq, .. } => vec![Frame::new(Reply::Error {
                            seq,
                            message: "id fora".into(),
                        })],
                        Request::Detach { seq, .. } => vec![Frame::new(Reply::Ok { seq })],
                        _ => continue,
                    };
                    for frame in frames {
                        // Uma pausa entre os pedaços ao vivo: chegam depois
                        // do anel, como no daemon.
                        std::thread::sleep(Duration::from_millis(20));
                        if write_frame(&mut out, &frame).is_err() {
                            return;
                        }
                    }
                }
            });
            Ok((ours, Arc::new(())))
        }
    }

    fn host() -> HostRef {
        HostRef {
            id: A.into(),
            name: Some("tyba-a1b2c3".into()),
        }
    }

    fn request(op: &str, target: &str) -> ControlRequest {
        ControlRequest {
            v: crate::cli::PROTOCOL_VERSION,
            op: op.into(),
            target: Some(target.into()),
            server: Some("tyba-a1b2c3".into()),
            ..Default::default()
        }
    }

    /// Só leitura: o que foi ao "daemon" de lá foram `Hello`, `List`, o
    /// registro, o `Attach` e o `Detach` com `processed: 0` (nada conta como
    /// visto lá). Nunca `Write`, `Resize`, `Spawn`, `Kill` nem `Label`.
    fn assert_read_only(device: &Device) {
        use tyba_ptyd::protocol::Request;
        let requests = device.requests();
        for r in &requests {
            assert!(
                matches!(
                    r,
                    Request::Hello { .. }
                        | Request::List { .. }
                        | Request::RegistryGet { .. }
                        | Request::Observe { .. }
                        | Request::Detach { .. }
                ),
                "pedido fora da leitura: {r:?}"
            );
            if let Request::Detach { processed, .. } = r {
                assert_eq!(*processed, Some(0), "o Detach contaria algo como visto");
            }
        }
    }

    fn json(response: &ControlResponse) -> serde_json::Value {
        assert!(response.ok, "{:?}", response.error);
        response.result.clone().unwrap()
    }

    /// `capture -S`: a tela do anel de lá, no tamanho do PTY, redigida com a
    /// redação deste app (padrões e literais daqui), sem controle nem
    /// invisível (que tiram antes, para um segredo partido voltar inteiro e
    /// ser redigido), e com o aparelho na resposta.
    #[test]
    fn capture_reads_the_ring_of_the_other_device_redacted_here() {
        let slot = "s6b-capture-literal";
        let literal = "s6b-synthetic-literal-Kp4";
        let ring =
            format!("$ ls\r\nAKIAZZZZ\u{200B}EXAMPLE00000\r\nok\u{202E}txt.exe\r\n{literal}\r\n");
        let device = Device::new(ring.as_bytes());
        crate::session::redact::set_literal(slot, literal);
        let r = capture_on(device.connector(), host(), &request("capture", "1"));
        crate::session::redact::forget_literal(slot);
        let result: CaptureResult = serde_json::from_value(json(&r)).unwrap();
        assert_eq!(result.host, Some(host()));
        assert_eq!(result.pane, device.pty.to_string());
        let text = result.lines.join("\n");
        assert!(text.contains("$ ls"), "{text:?}");
        assert!(!text.contains("AKIAZZZZ"), "segredo partido saiu: {text:?}");
        assert!(!text.contains(literal), "{text:?}");
        assert!(text.contains("oktxt.exe"), "{text:?}");
        assert!(
            !result
                .lines
                .iter()
                .flat_map(|l| l.chars())
                .any(|c| c.is_control() || tyba_redact::invisible(c)),
            "{text:?}"
        );
        assert_read_only(&device);
        assert!(device
            .requests()
            .iter()
            .any(|r| matches!(r, tyba_ptyd::protocol::Request::Detach { .. })));
    }

    /// O alvo segue o contrato local, e a dica aponta para o `ls` do
    /// aparelho. Pane que não está na lista de lá nunca vira `Attach`.
    #[test]
    fn capture_of_a_pane_that_is_not_there_points_at_the_device() {
        let device = Device::new(b"x");
        let r = capture_on(device.connector(), host(), &request("capture", "nope"));
        assert_eq!(r.code, Some(EXIT_TARGET));
        let error = r.error.unwrap();
        assert!(error.contains("tyba pane ls -S tyba-a1b2c3"), "{error}");
        assert!(!error.contains("(see `tyba ls`)"), "{error}");
        assert!(!device
            .requests()
            .iter()
            .any(|r| matches!(r, tyba_ptyd::protocol::Request::Observe { .. })));
    }

    #[test]
    fn remote_hints_point_at_the_device() {
        assert_eq!(
            remote_hint("no pane named 'x' (see `tyba ls`)", "box"),
            "no pane named 'x' (see `tyba pane ls -S box`)"
        );
        assert_eq!(
            remote_hint("no tab named 'x' (see `tyba tab ls -s api`)", "box"),
            "no tab named 'x' (see `tyba tab ls -S box -s api`)"
        );
        assert_eq!(
            remote_hint("no pane named 'x' (see `tyba pane ls -s a -t 1`)", "box"),
            "no pane named 'x' (see `tyba pane ls -S box -s a -t 1`)"
        );
    }

    fn marks(chunks: &[&[u8]]) -> Marks {
        let mut parser = OscParser::new();
        let mut m = Marks::default();
        for c in chunks {
            m.feed(&mut parser, c);
        }
        m
    }

    #[test]
    fn marks_tell_the_command_cycle() {
        assert!(!marks(&[b"plain output\r\n"]).seen);
        let prompt = marks(&[b"\x1b]133;C\x07x\x1b]133;D;7\x07\x1b]133;A\x07$ "]);
        assert!(prompt.seen && !prompt.running);
        assert_eq!(prompt.last_exit, Some(7));
        let running = marks(&[b"\x1b]133;A\x07$ \x1b]133;B\x07", b"\x1b]133;C\x07out"]);
        assert!(running.running);
        assert_eq!(running.ended, None);
        // Marcador partido entre dois pedaços.
        let ended = marks(&[b"\x1b]133;C\x07out\x1b]13", b"3;D;2\x07"]);
        assert_eq!(ended.ended, Some(2));
        // `D` sem `C` antes não é um comando que fechou.
        assert_eq!(marks(&[b"\x1b]133;D;1\x07"]).ended, None);
    }

    fn wait_now(
        device: &Device,
        timeout: Option<Duration>,
    ) -> Result<(Option<i32>, bool), WaitEnd> {
        wait_for(
            connected_client(device),
            device.pty,
            timeout.map(|t| std::time::Instant::now() + t),
            &|| true,
        )
    }

    /// `wait -S`: no prompt responde na hora com o último código; rodando,
    /// espera o `D` que chega ao vivo; sem marcador nenhum, recusa; o PTY
    /// que sai antes e o `--for` também. Sempre só leitura.
    #[test]
    fn wait_follows_the_osc_133_marks_of_the_other_device() {
        let at_prompt =
            Device::new(b"\x1b]133;C\x07x\r\n\x1b]133;D;7\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(wait_now(&at_prompt, None), Ok((Some(7), false)));
        assert_read_only(&at_prompt);

        let mut running = Device::new(b"\x1b]133;A\x07$ \x1b]133;C\x07building\r\n");
        running.live = vec![
            b"more\r\n".to_vec(),
            b"\x1b]133;D;3\x07\x1b]133;A\x07".to_vec(),
        ];
        assert_eq!(wait_now(&running, None), Ok((Some(3), true)));
        assert_read_only(&running);

        let plain = Device::new(b"no integration here\r\n");
        assert_eq!(wait_now(&plain, None), Err(WaitEnd::Fail(NO_MARKS)));

        let mut dies = Device::new(b"\x1b]133;C\x07x");
        dies.exit = Some(Some(1));
        assert_eq!(wait_now(&dies, None), Err(WaitEnd::Fail(CLOSED_FIRST)));

        let slow = Device::new(b"\x1b]133;C\x07x");
        let started = std::time::Instant::now();
        assert_eq!(
            wait_now(&slow, Some(Duration::from_millis(300))),
            Err(WaitEnd::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_read_only(&slow);
    }

    /// Um pane rodando que imprime sem parar (um pedaço a cada 20 ms por
    /// 4 s): nunca fica 250 ms sem saída.
    fn noisy() -> Device {
        let mut d = Device::new(b"\x1b]133;A\x07$ \x1b]133;C\x07");
        d.live = vec![b"tick\r\n".to_vec(); 200];
        d
    }

    fn connected_client(device: &Device) -> Arc<DaemonClient> {
        let client = DaemonClient::connect_via(device.connector(), Duration::from_secs(5)).unwrap();
        client.list().unwrap();
        client
    }

    /// Gate da S6b: quem chamou e saiu é visto mesmo com saída contínua.
    #[test]
    fn wait_stops_when_the_caller_leaves() {
        let device = noisy();
        let started = std::time::Instant::now();
        let r = wait_for(connected_client(&device), device.pty, None, &|| false);
        assert_eq!(r, Err(WaitEnd::Fail("the caller stopped waiting")));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Gate da S6b: o `--for` vence mesmo com saída contínua.
    #[test]
    fn wait_times_out_while_the_pane_keeps_printing() {
        let device = noisy();
        let started = std::time::Instant::now();
        let r = wait_now(&device, Some(Duration::from_millis(300)));
        assert_eq!(r, Err(WaitEnd::Timeout));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Gate da S6b: o `Attach` que não responde não prende além do `--for`
    /// (antes, 20 s do prazo do cliente remoto).
    #[test]
    fn wait_gives_up_on_an_attach_that_never_answers() {
        let device = Device::new(b"\x1b]133;C\x07");
        let client = connected_client(&device);
        device.mute.store(true, std::sync::atomic::Ordering::SeqCst);
        let started = std::time::Instant::now();
        let r = wait_for(
            client,
            device.pty,
            Some(std::time::Instant::now() + Duration::from_millis(300)),
            &|| true,
        );
        assert_eq!(r, Err(WaitEnd::Timeout));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Gate da S6b: pane cujo shell já saiu é recusado como no local, pela
    /// lista e (se saiu entre a lista e o `Attach`) pelo anel.
    #[test]
    fn wait_refuses_a_pane_whose_shell_exited() {
        let mut device = Device::new(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        device.dead = true;
        let r = wait_on(device.connector(), host(), &request("wait", "1"), &|| true);
        assert_eq!(r.error.as_deref(), Some(NO_TERMINAL), "{r:?}");
        assert_eq!(r.code, Some(EXIT_FAILURE));
        assert_eq!(wait_now(&device, None), Err(WaitEnd::Fail(NO_TERMINAL)));
    }

    /// Gate da S6b: o aparelho que falha no meio do `wait -S` diz "could
    /// not reach", como os outros `-S`.
    #[test]
    fn wait_on_a_device_that_fails_says_could_not_reach() {
        let mut device = Device::new(b"\x1b]133;C\x07");
        device.refuse_attach = true;
        let r = wait_on(device.connector(), host(), &request("wait", "1"), &|| true);
        let error = r.error.unwrap();
        assert!(error.starts_with("could not reach tyba-a1b2c3"), "{error}");
    }

    /// Gate da S6b: a releitura do `events -S` tem prazo e larga quando quem
    /// chamou sai (antes, até 20 s + 20 s sem olhar).
    #[test]
    fn an_events_reread_has_a_deadline_and_sees_the_caller_leave() {
        let device = Device::new(b"x");
        let client = connected_client(&device);
        assert!(reread(&client, Duration::from_secs(5), &|| true).is_ok());
        device.mute.store(true, std::sync::atomic::Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert!(reread(&client, Duration::from_millis(300), &|| true).is_err());
        assert!(reread(&client, Duration::from_secs(8), &|| false).is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// Gate da S6b: o tamanho que o par diz fica no teto (65535×65535
    /// alocaria ~137 GB no vt100).
    #[test]
    fn capture_caps_the_size_the_peer_claims() {
        let mut device = Device::new(b"$ ls\r\n");
        device.size = (u16::MAX, u16::MAX);
        let r = capture_on(device.connector(), host(), &request("capture", "1"));
        let result: CaptureResult = serde_json::from_value(json(&r)).unwrap();
        assert_eq!(result.lines[0], "$ ls");
        assert!(result.lines.len() <= usize::from(crate::pty::MAX_PEER_ROWS));
    }

    /// `events -S`: o `snapshot` leva o aparelho; cada releitura que muda
    /// sai como a diferença do `events` local, numa revisão nova; a que não
    /// muda não sai; o aparelho que some fecha com `host_lost`.
    #[test]
    fn events_send_the_difference_of_each_reread_and_close_when_the_device_goes() {
        use crate::cli::{PaneEntry, WorkspaceEntry};
        let pane = |id: &str| PaneEntry {
            id: id.into(),
            position: 1,
            tab: "t".into(),
            label: String::new(),
            kind: "unknown".into(),
            agent: None,
        };
        let listing = |panes: Vec<PaneEntry>| Listing {
            workspaces: vec![WorkspaceEntry {
                id: "s".into(),
                panes,
                ..Default::default()
            }],
        };
        let busy = || {
            Err(format!(
                "x: {}",
                super::super::gate::registry::REGISTRY_BUSY
            ))
        };
        let mut reads = vec![
            Ok(listing(vec![pane("p1")])),
            // Gate do T8b, C2: a recusa passageira do portão não fecha o
            // fluxo; a releitura seguinte segue.
            busy(),
            busy(),
            Ok(listing(vec![pane("p1"), pane("p2")])),
            Err("gone".to_string()),
        ]
        .into_iter();
        let mut frames = Vec::new();
        stream_events(
            host(),
            listing(vec![pane("p1")]),
            || reads.next().unwrap_or(Err("end".into())),
            Duration::from_millis(1),
            &mut |f| {
                frames.push(f);
                true
            },
            &|| true,
        );
        let kinds: Vec<&str> = frames.iter().map(|f| f.kind).collect();
        assert_eq!(kinds, ["snapshot", "pane_opened", "closed"]);
        let snapshot: Snapshot = serde_json::from_str(&frames[0].payload).unwrap();
        assert_eq!(snapshot.host, Some(host()));
        assert_eq!(frames[1].revision, 1);
        assert!(frames[1].payload.contains("p2"));
        assert!(frames[2].payload.contains(events::REMOTE_LOST));

        // Cliente que some no meio: para sem reler mais.
        let mut calls = 0;
        stream_events(
            host(),
            listing(vec![]),
            || {
                calls += 1;
                Ok(listing(vec![]))
            },
            Duration::from_millis(1),
            &mut |_| true,
            &|| false,
        );
        assert_eq!(calls, 0);
    }

    /// Gate do T8b, C2: `ls -S`/`capture -S` dizem "ocupado, tente de novo"
    /// quando o portão de lá recusa pela taxa.
    #[test]
    fn a_busy_gate_reads_as_busy() {
        let busy = format!("x: {}", super::super::gate::registry::REGISTRY_BUSY);
        let r = read_failure(&host(), ReadFailure::Refused(busy));
        let error = r.error.unwrap();
        assert!(error.contains(BUSY), "{error}");
        let r = read_failure(&host(), ReadFailure::Refused("other".into()));
        assert!(!r.error.unwrap().contains(BUSY));
    }

    #[test]
    fn remote_events_are_limited_per_app() {
        let slots: Vec<_> = (0..MAX_REMOTE_EVENTS).map(|_| EventsSlot::take()).collect();
        assert!(slots.iter().all(Option::is_some));
        assert!(EventsSlot::take().is_none());
        drop(slots);
        assert!(EventsSlot::take().is_some());
    }
}
