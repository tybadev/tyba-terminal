//! CLI remota, do lado do TYBA que mostra a sessão remota: SSH (fatias 5
//! e 6 da nota `tyba/v2.2/cli-remota.md`) e tailnet (fatia 7).
//!
//! O `tyba` de dentro de um PTY do daemon de lá (`tyba-ptyd _cli`) chega
//! aqui como `RelayAsk` na conexão de dados daquele PTY. Tudo no `argv` é do
//! REMOTO: o token é herdado por todo descendente do PTY (agente, script,
//! texto injetado num prompt). Então, nesta ordem e sem exceção:
//!
//! 1. O pedido sai da thread de dados na hora: um worker por pedido, no
//!    máximo [`MAX_WORKERS_PER_HOST`] por host; acima disso, "ocupado" (com
//!    teto próprio, [`MAX_BUSY_REPLIES_PER_HOST`]; acima dele, largado).
//! 2. Só vale se a sessão `id` (a do token, atestada pelo daemon) é
//!    `Remote` DESTE host. Senão é largado sem resposta ([`accepts`]).
//! 3. O pane de quem chama é esse `id`, nunca algo do `argv`.
//! 4. O modo é perguntado ao app a cada pedido ([`Backend::mode`]). SSH é
//!    sempre [`RelayMode::Scoped`]; o tailnet só é [`RelayMode::Full`]
//!    quando o aparelho pode abrir sessão AQUI agora
//!    (`tailnet::service::relay_mode`). [`relay_policy::decide`] nega por
//!    padrão e, no restrito, resolve os alvos na lista que o host enxerga.
//! 5. O despacho é o mesmo do `tyba` local (`control_dispatch`), com a
//!    idempotência no espaço do host ([`Origin::Relay`]).
//!
//! Log (princípio 10): só a operação, o host curto e o resultado — nunca o
//! `argv`, a saída nem o token.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use uuid::Uuid;

use crate::cli::idempotency::Origin;
use crate::cli::relay_policy::{self, Decision, RelayMode};
use crate::cli::{
    self, ControlRequest, ControlResponse, Listing, PaneCtx, Prepared, Rendered, WhoamiResult,
    EXIT_FAILURE, EXIT_TARGET,
};
use crate::daemon::client::{DaemonClient, RelayAsk, RelaySink};
use crate::daemon::protocol::{MAX_RELAY_STDERR_BYTES, MAX_RELAY_STDOUT_BYTES};
use crate::session::{Session, SessionKind};

/// Pedidos da CLI remota atendidos ao mesmo tempo, por host.
pub const MAX_WORKERS_PER_HOST: usize = 4;
/// A resposta acima do teto de workers. Sai 4, como os outros "não deu
/// agora" da CLI remota.
pub const BUSY: &str = "TYBA is busy with other commands from this machine; try again";
const EXIT_BUSY: i32 = 4;
/// Quanto um pedido pode levar aqui: o daemon espera 30 s; a resposta ainda
/// tem de atravessar o SSH.
const DISPATCH_DEADLINE: Duration = Duration::from_secs(27);
/// Panes novos (`split`/`new-tab`) por host na janela: cada um é um spawn
/// pela rede, e um laço no remoto não enche a tela daqui.
pub const MAX_OPENS: usize = 5;
pub const OPENS_WINDOW: Duration = Duration::from_secs(30);

/// O stdout de uma resposta pelo tailnet. O portão de lá lê cada quadro do
/// par com o teto de corpo dele (`tailnet::gate::Limits::max_body`, 1 MiB,
/// menor que o do protocolo): acima disso a ponte cairia.
pub const TAILNET_STDOUT_BYTES: usize = 1 << 20;
/// O stderr de uma resposta pelo tailnet. Ele vai no cabeçalho, que o
/// portão de lá lê com teto de 16 KiB; em JSON um byte de controle vira
/// até 6, então 2 KiB cabem com folga em qualquer caso.
pub const TAILNET_STDERR_BYTES: usize = 2 * 1024;
// Nunca acima dos tetos do protocolo (o daemon de lá recusaria).
const _: () = assert!(
    TAILNET_STDOUT_BYTES <= MAX_RELAY_STDOUT_BYTES
        && TAILNET_STDERR_BYTES <= MAX_RELAY_STDERR_BYTES
);

/// Sessões vivas de um host acima das quais o `split`/`new-tab` remoto é
/// recusado (revisão do ede81d94, B2): a janela de [`MAX_OPENS`] limita o
/// ritmo, isto limita o total.
pub const MAX_LIVE_SESSIONS_PER_HOST: usize = 16;

/// Cabe mais uma sessão do host `host_id`? Conta as vivas (nem saídas, nem
/// falhas) dele em `sessions`.
pub fn room_for_another(sessions: &[Session], host_id: &str) -> bool {
    sessions
        .iter()
        .filter(|s| accepts(Some(&s.kind), host_id))
        .filter(|s| {
            !matches!(
                s.status,
                crate::session::SessionStatus::Exited { .. }
                    | crate::session::SessionStatus::Failed { .. }
            )
        })
        .count()
        < MAX_LIVE_SESSIONS_PER_HOST
}

/// O que o relay precisa do app. O de produção é o `AppState` com o
/// `control_dispatch` (`lib.rs`); o teste põe um falso.
pub trait Backend: Send + Sync + 'static {
    /// As sessões como o `control_dispatch` as vê (sem as guardadas para o
    /// "Desfazer") e a lista INTEIRA da tela.
    fn snapshot(&self) -> (Vec<Session>, Listing);
    /// Quanto o host `host_id` pode pedir AGORA (perguntado a cada pedido).
    /// Na dúvida, [`RelayMode::Scoped`].
    fn mode(&self, host_id: &str) -> RelayMode;
    /// O mesmo despacho do `tyba` local.
    fn dispatch(
        &self,
        request: &ControlRequest,
        origin: Origin<'_>,
        connected: &dyn Fn() -> bool,
    ) -> ControlResponse;
}

/// A sessão de quem chama é uma sessão `Remote` deste host? Qualquer outra
/// coisa (sessão local, de outro host, que não existe) é largada.
pub fn accepts(kind: Option<&SessionKind>, host_id: &str) -> bool {
    matches!(kind, Some(SessionKind::Remote { host_id: h }) if h == host_id)
}

/// O nome da operação para o log: só o que o parser conhece, nunca texto
/// do remoto.
fn op_name(prepared: &Prepared) -> String {
    match prepared {
        Prepared::Help(_) => "help".into(),
        Prepared::Done(_) => "usage".into(),
        Prepared::SkillInstall => "skill-install".into(),
        Prepared::Request(invocation) => invocation.request.op.clone(),
    }
}

/// O texto de uma recusa, como a CLI local o imprime.
fn refused(code: i32, message: &str) -> Rendered {
    Rendered {
        stdout: Vec::new(),
        stderr: format!("tyba: {message}\n").into_bytes(),
        code,
    }
}

/// Responde o pedido `argv` do pane `caller` (o `id` atestado), da sessão
/// do host `host_id`, no modo `mode`. `sessions` e `listing` são os
/// daqui, inteiros; `dispatch` é o despacho do app. Devolve a operação (para
/// o log) e o que a CLI remota imprime.
pub fn answer(
    argv: &[String],
    caller: Uuid,
    host_id: &str,
    mode: RelayMode,
    sessions: &[Session],
    listing: &Listing,
    dispatch: impl FnOnce(&ControlRequest, Origin<'_>) -> ControlResponse,
) -> (String, Rendered) {
    let ctx = PaneCtx {
        pane: Some(caller.to_string()),
        bold: false,
    };
    let prepared = cli::prepare(argv, &ctx);
    let op = op_name(&prepared);
    let on_host = relay_policy::on_host(sessions, host_id);
    let decision = relay_policy::decide(&prepared, mode, listing, &on_host);
    let invocation = match &prepared {
        Prepared::Request(invocation) => Some(invocation.as_ref()),
        _ => None,
    };
    let rendered = match decision {
        Decision::Output(rendered) => rendered,
        Decision::Refuse { code, message } => match invocation {
            Some(invocation) => cli::render(invocation, ControlResponse::error(code, message)),
            None => refused(code, &message),
        },
        Decision::Respond(response) => match invocation {
            Some(invocation) => cli::render(invocation, response),
            None => refused(EXIT_FAILURE, "TYBA refused the request"),
        },
        Decision::Dispatch(invocation) => {
            let mut invocation = *invocation;
            let request = &mut invocation.request;
            // No modo completo, o que não abre pane vai como veio (o alvo
            // é qualquer pane daqui, resolvido pelo app).
            let scoped = relay_policy::is_scoped(mode, &request.op);
            // Defesa em profundidade: o alvo fixado pela política é deste
            // host (o `whoami` é o próprio `caller`).
            if let Some(target) = request.target.as_deref().filter(|_| scoped) {
                if request.op != "whoami" && !on_host(target) {
                    let message = format!("no pane named '{target}' (see `tyba ls`)");
                    return (
                        op,
                        cli::render(&invocation, ControlResponse::error(EXIT_TARGET, message)),
                    );
                }
            }
            // `new-tab` sem `-s`: a sessão da tela de quem chama, nunca a
            // que estiver em foco aqui.
            // Sem quem chama na tela, recusa: cair na sessão ativa poria o
            // pane numa sessão daqui (revisão do ede81d94, B4).
            if request.op == "new-tab" && request.session.is_none() {
                let caller = caller.to_string();
                let Some(ws) = listing
                    .workspaces
                    .iter()
                    .find(|w| w.panes.iter().any(|p| p.id == caller))
                else {
                    return (
                        op,
                        cli::render(
                            &invocation,
                            ControlResponse::error(
                                EXIT_FAILURE,
                                "this pane is not on screen in TYBA; use -s to pick a session",
                            ),
                        ),
                    );
                };
                request.session = Some(ws.id.clone());
            }
            let response = dispatch(&invocation.request, Origin::Relay { host_id });
            let response = if scoped && invocation.request.op == "whoami" {
                scoped_whoami(response, &relay_policy::filter_listing(listing, &on_host))
            } else {
                response
            };
            cli::render(&invocation, response)
        }
    };
    (op, rendered)
}

/// O `whoami` do app refeito sobre a lista que o host enxerga.
fn scoped_whoami(response: ControlResponse, visible: &Listing) -> ControlResponse {
    let Some(result) = response
        .result
        .clone()
        .filter(|_| response.ok)
        .and_then(|r| serde_json::from_value::<WhoamiResult>(r).ok())
    else {
        return response;
    };
    match serde_json::to_value(relay_policy::scope_whoami(result, visible)) {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// O pedido inteiro: aceita ou larga ([`accepts`]) e responde. `None`:
/// largado, sem resposta.
pub fn handle(
    backend: &dyn Backend,
    host_id: &str,
    caller: Uuid,
    argv: &[String],
    connected: &dyn Fn() -> bool,
) -> Option<(String, Rendered)> {
    let (sessions, listing) = backend.snapshot();
    let kind = sessions.iter().find(|s| s.id == caller).map(|s| &s.kind);
    if !accepts(kind, host_id) {
        return None;
    }
    // A cada pedido: o pareamento, o `needs_repair` e o portão daqui mudam
    // com a sessão aberta.
    let mode = backend.mode(host_id);
    Some(answer(
        argv,
        caller,
        host_id,
        mode,
        &sessions,
        &listing,
        |request, origin| backend.dispatch(request, origin, connected),
    ))
}

/// O que cabe no `RelayReply`: o stdout até `max_stdout` (cortado, com um
/// aviso no stderr) e o stderr até `max_stderr`, sem partir um caractere.
fn fit(rendered: Rendered, max_stdout: usize, max_stderr: usize) -> (i32, Vec<u8>, String) {
    let Rendered {
        mut stdout,
        stderr,
        code,
    } = rendered;
    let mut stderr = String::from_utf8_lossy(&stderr).into_owned();
    if stdout.len() > max_stdout {
        stdout.truncate(max_stdout);
        stderr.insert_str(0, "tyba: output truncated for the remote CLI\n");
    }
    if stderr.len() > max_stderr {
        let mut end = max_stderr;
        while !stderr.is_char_boundary(end) {
            end -= 1;
        }
        stderr.truncate(end);
    }
    (code, stdout, stderr)
}

/// O host no log: o começo do id, só letras e dígitos.
fn short_host(host_id: &str) -> String {
    host_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect()
}

/// Vagas em curso por host: os workers ([`WORKERS`]) e as respostas de
/// "ocupado" ([`BUSY_REPLIES`]). Nenhuma thread nasce sem vaga.
type Gate = LazyLock<Mutex<HashMap<String, usize>>>;

/// Os workers em curso por host.
static WORKERS: Gate = LazyLock::new(Mutex::default);
/// As threads que respondem "ocupado", por host. Acima de
/// [`MAX_BUSY_REPLIES_PER_HOST`], o pedido é largado sem resposta: o daemon
/// o encerra no prazo dele (30 s).
static BUSY_REPLIES: Gate = LazyLock::new(Mutex::default);
pub const MAX_BUSY_REPLIES_PER_HOST: usize = 4;

/// Uma vaga do host num [`Gate`]; solta ao sair.
struct Slot(&'static Gate, String);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut taken = self.0.lock();
        if let Some(n) = taken.get_mut(&self.1) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                taken.remove(&self.1);
            }
        }
    }
}

fn take_slot(gate: &'static Gate, limit: usize, host_id: &str) -> Option<Slot> {
    let mut taken = gate.lock();
    let n = taken.entry(host_id.to_string()).or_default();
    if *n >= limit {
        return None;
    }
    *n += 1;
    Some(Slot(gate, host_id.to_string()))
}

fn admit(host_id: &str) -> Option<Slot> {
    take_slot(&WORKERS, MAX_WORKERS_PER_HOST, host_id)
}

fn admit_busy_reply(host_id: &str) -> Option<Slot> {
    take_slot(&BUSY_REPLIES, MAX_BUSY_REPLIES_PER_HOST, host_id)
}

/// Janela de panes novos por host ([`MAX_OPENS`] em [`OPENS_WINDOW`]).
#[derive(Default)]
pub struct OpenBudget {
    opened: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl OpenBudget {
    /// Conta um pane novo do host agora; `false` se a janela está cheia.
    pub fn take(&self, host_id: &str, now: Instant) -> bool {
        let mut opened = self.opened.lock();
        let times = opened.entry(host_id.to_string()).or_default();
        while times
            .front()
            .is_some_and(|at| now.duration_since(*at) >= OPENS_WINDOW)
        {
            times.pop_front();
        }
        if times.len() >= MAX_OPENS {
            return false;
        }
        times.push_back(now);
        true
    }
}

static OPENS: LazyLock<OpenBudget> = LazyLock::new(OpenBudget::default);

/// O `split`/`new-tab` remoto pode abrir mais um pane deste host agora?
pub fn take_open(host_id: &str) -> bool {
    OPENS.take(host_id, Instant::now())
}

/// Responde pela conexão de dados que trouxe o pedido. Falha só no log.
fn reply(client: &Weak<DaemonClient>, rid: &str, host: &str, op: &str, rendered: Rendered) {
    let code = rendered.code;
    let sent = client
        .upgrade()
        .ok_or_else(|| "o link fechou".to_string())
        .and_then(|c| {
            // Os tetos do caminho: o do protocolo, ou o do portão de lá.
            let (max_stdout, max_stderr) = if c.is_tailnet() {
                (TAILNET_STDOUT_BYTES, TAILNET_STDERR_BYTES)
            } else {
                (MAX_RELAY_STDOUT_BYTES, MAX_RELAY_STDERR_BYTES)
            };
            let (code, stdout, stderr) = fit(rendered, max_stdout, max_stderr);
            c.relay_reply(rid, code, stdout, stderr)
        });
    match sent {
        Ok(()) => eprintln!("[tyba] cli remota: {op} ({host}) -> {code}"),
        Err(e) => eprintln!(
            "[tyba] cli remota: {op} ({host}) -> {code}, resposta não saiu: {}",
            crate::session::redact::redact(&e)
        ),
    }
}

/// O sink do link (SSH ou tailnet) do host `host_id`: cada `RelayAsk` vai a um worker
/// (nunca roda na thread de dados). `client` é fraco: o sink mora dentro
/// dele.
pub fn sink(backend: Arc<dyn Backend>, host_id: String, client: Weak<DaemonClient>) -> RelaySink {
    Arc::new(move |ask: RelayAsk| {
        let host = short_host(&host_id);
        let Some(slot) = admit(&host_id) else {
            // Até o "ocupado" tem teto: um laço no remoto não cria threads
            // sem fim aqui. Sem vaga, largado (o daemon encerra no prazo).
            let Some(busy_slot) = admit_busy_reply(&host_id) else {
                eprintln!("[tyba] cli remota: ocupado ({host}), pedido largado");
                return;
            };
            let (client, busy_host) = (client.clone(), host.clone());
            let spawned = std::thread::Builder::new()
                .name("tyba-relay-busy".into())
                .spawn(move || {
                    let _slot = busy_slot;
                    reply(
                        &client,
                        &ask.rid,
                        &busy_host,
                        "busy",
                        refused(EXIT_BUSY, BUSY),
                    );
                });
            if spawned.is_err() {
                eprintln!("[tyba] cli remota: ocupado ({host}), sem thread para responder");
            }
            return;
        };
        let (backend, host_id, client) = (Arc::clone(&backend), host_id.clone(), client.clone());
        let worker_host = host.clone();
        let spawned = std::thread::Builder::new()
            .name("tyba-relay".into())
            .spawn(move || {
                let host = worker_host;
                let _slot = slot;
                let deadline = Instant::now() + DISPATCH_DEADLINE;
                let alive = client.clone();
                let connected = move || {
                    Instant::now() < deadline && alive.upgrade().is_some_and(|c| !c.is_closed())
                };
                match handle(backend.as_ref(), &host_id, ask.id, &ask.argv, &connected) {
                    Some((op, rendered)) => reply(&client, &ask.rid, &host, &op, rendered),
                    None => {
                        eprintln!("[tyba] cli remota: pedido largado ({host}): sessão fora do host")
                    }
                }
            });
        if spawned.is_err() {
            eprintln!("[tyba] cli remota: sem thread para o pedido ({host})");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{PaneEntry, TabEntry, WorkspaceEntry, EXIT_USAGE};
    use crate::session::SessionStatus;
    use std::cell::RefCell;

    // Ids sintéticos.
    const CALLER: &str = "0000000b-0000-4000-8000-00000000bbb1";
    const SIBLING: &str = "0000000b-0000-4000-8000-00000000bbb2";
    const LOCAL: &str = "0000000a-0000-4000-8000-00000000aaa1";
    const OTHER: &str = "0000000c-0000-4000-8000-00000000ccc1";
    const HOST: &str = "h1";
    const WS_WORK: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const WS_LOCAL: &str = "aaaaaaaa-0000-4000-8000-000000000002";

    fn session(id: &str, kind: SessionKind, title: &str) -> Session {
        let mut s = crate::session::tests::make(kind, SessionStatus::Running);
        s.id = id.parse().unwrap();
        s.title = title.into();
        s
    }

    fn remote(host: &str) -> SessionKind {
        SessionKind::Remote {
            host_id: host.into(),
        }
    }

    fn sessions() -> Vec<Session> {
        vec![
            session(LOCAL, SessionKind::Shell, "local-editor"),
            session(CALLER, remote(HOST), "server"),
            session(SIBLING, remote(HOST), "logs"),
            session(OTHER, remote("h2"), "other-host"),
        ]
    }

    fn pane(id: &str, tab: &str, label: &str, position: usize) -> PaneEntry {
        PaneEntry {
            id: id.into(),
            position,
            tab: tab.into(),
            label: label.into(),
            kind: "shell".into(),
            agent: None,
        }
    }

    /// "local" (só panes daqui e do outro host) vem antes de "work" (o
    /// chamador, o irmão e um pane daqui numa aba mista).
    fn listing() -> Listing {
        Listing {
            workspaces: vec![
                WorkspaceEntry {
                    id: WS_LOCAL.into(),
                    label: "local".into(),
                    name: "local".into(),
                    short_id: "aaaaaa2".into(),
                    tabs: vec![TabEntry {
                        id: "t-local".into(),
                        short_id: "tl".into(),
                        position: 1,
                        label: "local".into(),
                        active: true,
                        panes: vec![OTHER.into()],
                        titled: false,
                    }],
                    panes: vec![pane(OTHER, "t-local", "other-host", 1)],
                    ..Default::default()
                },
                WorkspaceEntry {
                    id: WS_WORK.into(),
                    label: "work".into(),
                    name: "work".into(),
                    short_id: "aaaaaa1".into(),
                    tabs: vec![
                        TabEntry {
                            id: "t-mixed".into(),
                            short_id: "tm".into(),
                            position: 1,
                            label: "local-editor".into(),
                            active: true,
                            panes: vec![LOCAL.into(), CALLER.into()],
                            titled: false,
                        },
                        TabEntry {
                            id: "t-mine".into(),
                            short_id: "tn".into(),
                            position: 2,
                            label: "logs".into(),
                            active: false,
                            panes: vec![SIBLING.into()],
                            titled: false,
                        },
                    ],
                    panes: vec![
                        pane(LOCAL, "t-mixed", "local-editor", 2),
                        pane(CALLER, "t-mixed", "server", 3),
                        pane(SIBLING, "t-mine", "logs", 4),
                    ],
                    ..Default::default()
                },
            ],
        }
    }

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    /// O backend falso: o despacho anota o pedido e a origem.
    struct Fake {
        dispatched: parking_lot::Mutex<Vec<(ControlRequest, String)>>,
        response: parking_lot::Mutex<Option<ControlResponse>>,
        /// O modo que o app diria agora, e quantas vezes foi perguntado.
        mode: parking_lot::Mutex<RelayMode>,
        modes: parking_lot::Mutex<Vec<()>>,
    }

    impl Default for Fake {
        fn default() -> Fake {
            Fake {
                dispatched: Default::default(),
                response: Default::default(),
                mode: parking_lot::Mutex::new(RelayMode::Scoped),
                modes: Default::default(),
            }
        }
    }

    impl Backend for Fake {
        fn snapshot(&self) -> (Vec<Session>, Listing) {
            (sessions(), listing())
        }
        fn mode(&self, _host_id: &str) -> RelayMode {
            self.modes.lock().push(());
            *self.mode.lock()
        }
        fn dispatch(
            &self,
            request: &ControlRequest,
            origin: Origin<'_>,
            _connected: &dyn Fn() -> bool,
        ) -> ControlResponse {
            self.dispatched
                .lock()
                .push((request.clone(), format!("{origin:?}")));
            self.response
                .lock()
                .clone()
                .unwrap_or_else(|| ControlResponse::ok(serde_json::json!({})))
        }
    }

    fn run(fake: &Fake, caller: &str, line: &str) -> Option<Rendered> {
        handle(fake, HOST, caller.parse().unwrap(), &args(line), &|| true).map(|(_, r)| r)
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn a_caller_of_another_host_or_a_local_pane_is_dropped() {
        let fake = Fake::default();
        // Sessão de outro host, sessão local, sessão que não existe: nada
        // sai, nada é despachado.
        for caller in [OTHER, LOCAL, "0000000d-0000-4000-8000-00000000ddd1"] {
            assert!(run(&fake, caller, "pane ls").is_none(), "{caller}");
            assert!(run(&fake, caller, "capture 1").is_none(), "{caller}");
        }
        assert!(fake.dispatched.lock().is_empty());
        assert!(accepts(Some(&remote(HOST)), HOST));
        assert!(!accepts(Some(&remote("h10")), "h1"));
        assert!(!accepts(Some(&SessionKind::Shell), HOST));
        assert!(!accepts(None, HOST));
    }

    #[test]
    fn ls_lists_only_the_hosts_panes() {
        let fake = Fake::default();
        let out = run(&fake, CALLER, "pane ls --json").unwrap();
        assert_eq!(out.code, 0, "{}", text(&out.stderr));
        let stdout = text(&out.stdout);
        assert!(
            stdout.contains(CALLER) && stdout.contains(SIBLING),
            "{stdout}"
        );
        assert!(
            !stdout.contains(LOCAL) && !stdout.contains(OTHER),
            "{stdout}"
        );
        assert!(!stdout.contains("local-editor"), "{stdout}");
        assert!(fake.dispatched.lock().is_empty(), "ls is answered here");
    }

    #[test]
    fn a_foreign_pane_reads_like_a_missing_one() {
        let fake = Fake::default();
        let missing = run(
            &fake,
            CALLER,
            "capture 0000000d-0000-4000-8000-00000000ddd1",
        )
        .unwrap();
        for foreign in [LOCAL, OTHER] {
            let out = run(&fake, CALLER, &format!("capture {foreign}")).unwrap();
            assert_eq!(out.code, EXIT_TARGET);
            assert_eq!(out.code, missing.code);
            assert_eq!(
                text(&out.stderr).replace(foreign, "X"),
                text(&missing.stderr).replace("0000000d-0000-4000-8000-00000000ddd1", "X")
            );
        }
        assert!(fake.dispatched.lock().is_empty());
    }

    #[test]
    fn run_and_the_never_ops_are_refused_without_dispatch() {
        let fake = Fake::default();
        for line in [
            "run -- make",
            "focus 1",
            "close 1",
            "hosts",
            "events",
            "skill install",
        ] {
            let out = run(&fake, CALLER, line).unwrap();
            assert_ne!(out.code, 0, "{line}");
        }
        assert!(fake.dispatched.lock().is_empty());
        // `tyba skill` só imprime: passa.
        let skill = run(&fake, CALLER, "skill").unwrap();
        assert_eq!(skill.code, 0);
        assert!(!skill.stdout.is_empty());
    }

    #[test]
    fn dispatch_goes_with_the_relay_origin_and_the_pinned_target() {
        let fake = Fake::default();
        // `capture 2` na lista visível é o SIBLING (na inteira, outro).
        run(&fake, CALLER, "capture 2").unwrap();
        // `split` sem alvo: o pane de quem chama, o atestado.
        run(&fake, CALLER, "split").unwrap();
        let dispatched = fake.dispatched.lock();
        assert_eq!(dispatched.len(), 2);
        let (capture, origin) = &dispatched[0];
        assert_eq!(capture.op, "capture");
        assert_eq!(capture.target.as_deref(), Some(SIBLING));
        assert_eq!(origin, "Relay { host_id: \"h1\" }");
        let (split, origin) = &dispatched[1];
        assert_eq!(split.op, "split");
        assert_eq!(split.target.as_deref(), Some(CALLER));
        assert_eq!(origin, "Relay { host_id: \"h1\" }");
    }

    #[test]
    fn new_tab_without_a_session_opens_in_the_callers_session() {
        let fake = Fake::default();
        run(&fake, CALLER, "new-tab").unwrap();
        let dispatched = fake.dispatched.lock();
        assert_eq!(dispatched[0].0.session.as_deref(), Some(WS_WORK));
        assert_eq!(dispatched[0].0.tab, None);
    }

    /// Revisão do ede81d94 (B4): quem chama fora da tela (pane guardado,
    /// fora do layout) não cai na sessão ativa daqui: recusa sem despachar.
    #[test]
    fn new_tab_with_the_caller_off_screen_is_refused() {
        let mut full = listing();
        for ws in &mut full.workspaces {
            ws.panes.retain(|p| p.id != CALLER);
            for t in &mut ws.tabs {
                t.panes.retain(|p| p != CALLER);
            }
        }
        let mut dispatched = false;
        let (_, out) = answer(
            &args("new-tab"),
            CALLER.parse().unwrap(),
            HOST,
            RelayMode::Scoped,
            &sessions(),
            &full,
            |_, _| {
                dispatched = true;
                ControlResponse::ok(serde_json::json!({}))
            },
        );
        assert!(!dispatched);
        assert_eq!(out.code, EXIT_FAILURE);
        assert!(
            text(&out.stderr).contains("not on screen"),
            "{}",
            text(&out.stderr)
        );
    }

    #[test]
    fn whoami_does_not_leak_the_full_listing() {
        let fake = Fake::default();
        // O app responde com a lista inteira: "work" seria a 2ª sessão, com
        // o id curto dela entre todas.
        *fake.response.lock() = Some(ControlResponse::ok(
            serde_json::to_value(WhoamiResult {
                pane: CALLER.into(),
                session: CALLER.into(),
                exists: true,
                workspace: Some("work".into()),
                session_id: Some(WS_WORK.into()),
                session_short_id: Some("LEAKED".into()),
                session_label: Some("work".into()),
                tab_id: Some("t-mixed".into()),
                tab_position: Some(9),
                tab_label: Some("local-editor".into()),
                label: Some("server".into()),
                cwd: None,
            })
            .unwrap(),
        ));
        let out = run(&fake, CALLER, "whoami --json").unwrap();
        assert_eq!(out.code, 0, "{}", text(&out.stderr));
        let got: WhoamiResult = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(got.tab_position, Some(1));
        assert_ne!(got.session_short_id.as_deref(), Some("LEAKED"));
        assert_eq!(got.tab_label.as_deref(), Some("server"));
        // O pane perguntado é o atestado, nunca outro.
        assert_eq!(fake.dispatched.lock()[0].0.target.as_deref(), Some(CALLER));
    }

    #[test]
    fn help_and_usage_never_reach_the_app() {
        let fake = Fake::default();
        assert_eq!(run(&fake, CALLER, "--help").unwrap().code, 0);
        assert_eq!(run(&fake, CALLER, "capture").unwrap().code, EXIT_USAGE);
        assert!(fake.dispatched.lock().is_empty());
    }

    #[test]
    fn the_answer_is_cut_to_the_protocol_caps() {
        let (code, stdout, stderr) = fit(
            Rendered {
                stdout: vec![b'x'; MAX_RELAY_STDOUT_BYTES + 10],
                stderr: "é".repeat(MAX_RELAY_STDERR_BYTES).into_bytes(),
                code: 0,
            },
            MAX_RELAY_STDOUT_BYTES,
            MAX_RELAY_STDERR_BYTES,
        );
        assert_eq!(code, 0);
        assert_eq!(stdout.len(), MAX_RELAY_STDOUT_BYTES);
        assert!(stderr.len() <= MAX_RELAY_STDERR_BYTES);
        assert!(stderr.starts_with("tyba: output truncated"));
    }

    /// Pelo tailnet a resposta cabe nos tetos de quadro do portão de lá,
    /// mesmo com o stderr todo de bytes de controle (6 por byte em JSON).
    #[test]
    fn a_tailnet_answer_fits_the_gates_frame_caps() {
        let limits = crate::tailnet::gate::Limits::default();
        let (code, stdout, stderr) = fit(
            Rendered {
                stdout: vec![b'x'; TAILNET_STDOUT_BYTES + 10],
                stderr: "\u{1b}".repeat(MAX_RELAY_STDERR_BYTES).into_bytes(),
                code: 3,
            },
            TAILNET_STDOUT_BYTES,
            TAILNET_STDERR_BYTES,
        );
        assert!(stdout.len() <= limits.max_body as usize);
        assert!(stderr.starts_with("tyba: output truncated"));
        let header = serde_json::to_vec(&crate::daemon::protocol::Request::RelayReply {
            seq: u64::MAX,
            rid: "0".repeat(32),
            code,
            stderr,
        })
        .unwrap();
        assert!(
            header.len() <= limits.max_header as usize,
            "{}",
            header.len()
        );
    }

    /// Modo completo (fatia 7): o host enxerga e mexe em todos os panes
    /// daqui, pelo mesmo despacho e com a origem do relay; o alvo vai como
    /// veio (o app resolve na lista inteira).
    #[test]
    fn full_mode_reaches_every_pane_through_the_same_dispatch() {
        let fake = Fake::default();
        *fake.mode.lock() = RelayMode::Full;
        // Um pane daqui, que o restrito diria que não existe.
        run(&fake, CALLER, &format!("capture {LOCAL}")).unwrap();
        run(&fake, CALLER, "close 1").unwrap();
        run(&fake, CALLER, "pane ls").unwrap();
        let dispatched = fake.dispatched.lock();
        let seen: Vec<(&str, Option<&str>)> = dispatched
            .iter()
            .map(|(r, _)| (r.op.as_str(), r.target.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [("capture", Some(LOCAL)), ("close", Some("1")), ("ls", None)]
        );
        for (_, origin) in dispatched.iter() {
            assert_eq!(origin, "Relay { host_id: \"h1\" }");
        }
    }

    /// O que não atravessa em modo nenhum segue recusado no completo, sem
    /// despacho: `-S`, `hosts`, `events`, `skill install`, `rename`, `run`.
    #[test]
    fn full_mode_still_refuses_what_never_crosses() {
        let fake = Fake::default();
        *fake.mode.lock() = RelayMode::Full;
        for line in [
            "pane ls -S box",
            "capture 1 -S box",
            "hosts",
            "events",
            "skill install",
            "rename 1 x",
            "run -- make",
        ] {
            let out = run(&fake, CALLER, line).unwrap();
            assert_ne!(out.code, 0, "{line}");
        }
        assert!(fake.dispatched.lock().is_empty());
    }

    /// No completo, o pane novo ainda é do host de quem pede, e a posição
    /// é a do `ls` do completo (a lista inteira: 1 outro host, 2 daqui, 3
    /// quem chama, 4 o irmão). O `split` num pane de fora é recusado como
    /// um que não existe, nunca trocado pelo pane que teria aquela posição
    /// na lista filtrada; o `new-tab` cai na sessão de quem chama.
    #[test]
    fn full_mode_opens_panes_only_next_to_the_hosts_own() {
        let fake = Fake::default();
        *fake.mode.lock() = RelayMode::Full;
        for foreign in ["1", "2", LOCAL, OTHER] {
            let out = run(&fake, CALLER, &format!("split {foreign}")).unwrap();
            assert_eq!(out.code, EXIT_TARGET, "{foreign}");
        }
        assert!(fake.dispatched.lock().is_empty());
        run(&fake, CALLER, "split 4").unwrap();
        run(&fake, CALLER, "new-tab").unwrap();
        let dispatched = fake.dispatched.lock();
        assert_eq!(dispatched[0].0.target.as_deref(), Some(SIBLING));
        assert_eq!(dispatched[1].0.session.as_deref(), Some(WS_WORK));
    }

    /// O modo é perguntado a cada pedido (o pareamento muda com a sessão
    /// aberta): o que valia no pedido anterior não vale no seguinte. E só
    /// depois de a sessão ser aceita: o pedido largado nem pergunta.
    #[test]
    fn the_mode_is_asked_again_on_every_request() {
        let fake = Fake::default();
        let capture = format!("capture {LOCAL}");
        assert_eq!(run(&fake, CALLER, &capture).unwrap().code, EXIT_TARGET);
        assert!(fake.dispatched.lock().is_empty());
        *fake.mode.lock() = RelayMode::Full;
        run(&fake, CALLER, &capture).unwrap();
        assert_eq!(fake.dispatched.lock().len(), 1, "no completo, despacha");
        *fake.mode.lock() = RelayMode::Scoped;
        assert_eq!(run(&fake, CALLER, &capture).unwrap().code, EXIT_TARGET);
        assert_eq!(fake.dispatched.lock().len(), 1, "de volta ao restrito");
        assert_eq!(fake.modes.lock().len(), 3);
        // Sessão de outro host ou daqui: largado antes de qualquer modo.
        assert!(run(&fake, LOCAL, &capture).is_none());
        assert!(run(&fake, OTHER, &capture).is_none());
        assert_eq!(fake.modes.lock().len(), 3);
    }

    #[test]
    fn workers_are_capped_per_host() {
        let host = "relay-teste-workers";
        let slots: Vec<_> = (0..MAX_WORKERS_PER_HOST)
            .map(|_| admit(host).expect("vaga"))
            .collect();
        assert!(admit(host).is_none(), "acima do teto");
        assert!(
            admit("relay-teste-outro").is_some(),
            "outro host tem as dele"
        );
        drop(slots);
        assert!(admit(host).is_some(), "as vagas voltam");
    }

    /// Revisão do ede81d94 (M2): a resposta de "ocupado" também tem teto
    /// por host, separado dos workers.
    #[test]
    fn busy_replies_are_capped_per_host() {
        let host = "relay-teste-busy";
        let slots: Vec<_> = (0..MAX_BUSY_REPLIES_PER_HOST)
            .map(|_| admit_busy_reply(host).expect("vaga"))
            .collect();
        assert!(admit_busy_reply(host).is_none(), "acima do teto: largado");
        assert!(admit(host).is_some(), "os workers têm as vagas deles");
        assert!(admit_busy_reply("relay-teste-busy-outro").is_some());
        drop(slots);
        assert!(admit_busy_reply(host).is_some(), "as vagas voltam");
    }

    /// O sink com os workers e as respostas de "ocupado" cheios larga o
    /// pedido na hora, sem thread nova.
    #[test]
    fn a_full_host_drops_the_ask_without_spawning() {
        struct Never;
        impl Backend for Never {
            fn snapshot(&self) -> (Vec<Session>, Listing) {
                panic!("não chega ao app")
            }
            fn mode(&self, _: &str) -> RelayMode {
                panic!("não chega ao app")
            }
            fn dispatch(
                &self,
                _: &ControlRequest,
                _: Origin<'_>,
                _: &dyn Fn() -> bool,
            ) -> ControlResponse {
                panic!("não chega ao app")
            }
        }
        let host = "relay-teste-cheio";
        let _workers: Vec<_> = (0..MAX_WORKERS_PER_HOST)
            .map(|_| admit(host).unwrap())
            .collect();
        let _busy: Vec<_> = (0..MAX_BUSY_REPLIES_PER_HOST)
            .map(|_| admit_busy_reply(host).unwrap())
            .collect();
        let sink = sink(Arc::new(Never), host.into(), Weak::new());
        sink(RelayAsk {
            id: Uuid::new_v4(),
            rid: "r1".into(),
            argv: vec!["ls".into()],
        });
        assert_eq!(
            BUSY_REPLIES.lock().get(host),
            Some(&MAX_BUSY_REPLIES_PER_HOST)
        );
        assert_eq!(WORKERS.lock().get(host), Some(&MAX_WORKERS_PER_HOST));
    }

    #[test]
    fn live_sessions_are_capped_per_host() {
        let live = |n: usize, host: &str, status: SessionStatus| -> Vec<Session> {
            (0..n)
                .map(|_| crate::session::tests::make(remote(host), status.clone()))
                .collect()
        };
        let mut sessions = live(MAX_LIVE_SESSIONS_PER_HOST - 1, HOST, SessionStatus::Running);
        assert!(room_for_another(&sessions, HOST));
        sessions.extend(live(1, HOST, SessionStatus::Running));
        assert!(!room_for_another(&sessions, HOST), "no teto");
        assert!(
            room_for_another(&sessions, "h2"),
            "outro host conta à parte"
        );
        // As que saíram não contam; as locais e de outro host também não.
        let mut others = live(
            MAX_LIVE_SESSIONS_PER_HOST,
            HOST,
            SessionStatus::Exited { code: 0 },
        );
        others.extend(live(
            MAX_LIVE_SESSIONS_PER_HOST,
            "h2",
            SessionStatus::Running,
        ));
        others.push(crate::session::tests::make(
            SessionKind::Shell,
            SessionStatus::Running,
        ));
        assert!(room_for_another(&others, HOST));
    }

    #[test]
    fn opens_are_rate_limited_per_host() {
        let budget = OpenBudget::default();
        let start = Instant::now();
        for _ in 0..MAX_OPENS {
            assert!(budget.take("a", start));
        }
        assert!(!budget.take("a", start + Duration::from_secs(1)));
        assert!(budget.take("b", start), "por host");
        assert!(budget.take("a", start + OPENS_WINDOW));
    }

    #[test]
    fn the_log_host_is_short_and_plain() {
        assert_eq!(short_host("ssh:\u{1b}[31mabcdef0123"), "ssh31mab");
        assert_eq!(short_host("h1"), "h1");
    }

    /// O `answer` sozinho, sem backend: a origem chega ao despacho.
    #[test]
    fn answer_passes_the_origin_through() {
        let seen = RefCell::new(None);
        let (op, _) = answer(
            &args("wait 1"),
            CALLER.parse().unwrap(),
            HOST,
            RelayMode::Scoped,
            &sessions(),
            &listing(),
            |request, origin| {
                *seen.borrow_mut() = Some((request.op.clone(), format!("{origin:?}")));
                ControlResponse::ok(serde_json::json!({"pane": CALLER, "exit_code": 0}))
            },
        );
        assert_eq!(op, "wait");
        assert_eq!(
            seen.into_inner(),
            Some(("wait".into(), "Relay { host_id: \"h1\" }".into()))
        );
    }
}
