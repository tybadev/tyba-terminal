//! O tratador do estado do agente de uma aba de host (SSH fase 2, bloco 7).
//!
//! O daemon de lá manda, pela conexão de dados do PTY, o `Reply::Agent` que
//! o hook do `claude` no servidor produziu. Aqui ele vira:
//! - o estado em memória da sessão ([`crate::status::remote_agent`]: mesmo
//!   `signal_for` do local, campos limpos e resumo redigido), só da sessão
//!   `Remote` deste host — id desconhecido ou de outro host é ignorado;
//! - nas transições do local (espera, permissão, fim de turno, falha), uma
//!   linha no Inbox (`NotificationKind::RemoteAgent`, só "Ir") e um aviso do
//!   SO pelo caminho do local, com o host no título. Nunca "Negar"
//!   (decisão 9).
//!
//! O estado da sessão fica só em memória. Ao disco vai só a linha do Inbox,
//! como as locais: resumo redigido, ferramenta e host, 7 dias. Nunca
//! transcript, payload cru, comando ou caminho; nada lê caminho local,
//! escreve no PTY ou abre fila de prompts. Todo evento é aviso, nunca ação.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{TryRecvError, TrySendError};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tyba_ptyd::protocol::AgentEvent;

use crate::agent::notify::NotifyKind;
use crate::session::{Session, SessionId, SessionManager};
use crate::status::remote_agent::{Notice, RemoteEvent};

/// Quem recebe o `Agent` dos PTYs do daemon do host `host_id`.
pub fn sink(app: AppHandle, host_id: String) -> crate::daemon::client::AgentSink {
    Arc::new(move |id, event, replay| deliver(&app, &host_id, id, &event, replay))
}

/// Os campos da decisão 8, limpos. Evento que passa dos tetos do protocolo
/// ([`AgentEvent::check`]) não vale.
pub fn clean(event: &AgentEvent) -> Option<RemoteEvent> {
    event.check().ok()?;
    RemoteEvent::clean(
        &event.hook_event_name,
        event.notification_type.as_deref(),
        event.tool_name.as_deref(),
        event.subagent,
        event.summary.as_deref(),
    )
    .map(|clean| RemoteEvent {
        has_background_tasks: event.has_background_tasks,
        has_session_crons: event.has_session_crons,
        stop_hook_active: event.stop_hook_active,
        ..clean
    })
}

/// Intervalo mínimo entre dois avisos do SO da mesma aba de host. O que
/// cai no intervalo fica só no Inbox (que tem o teto por sessão): um
/// processo no servidor em laço não vira uma enxurrada de avisos.
pub const OS_NOTICE_INTERVAL: Duration = Duration::from_secs(3);

/// O último aviso do SO de cada sessão remota.
#[derive(Default)]
pub struct OsNoticeGate {
    last: parking_lot::Mutex<HashMap<SessionId, Instant>>,
}

impl OsNoticeGate {
    /// O aviso desta sessão pode sair agora? Conta se puder. Só guarda as
    /// sessões ainda dentro do intervalo.
    pub fn admit(&self, id: SessionId, now: Instant) -> bool {
        let mut last = self.last.lock();
        last.retain(|_, at| now.duration_since(*at) < OS_NOTICE_INTERVAL);
        if last.contains_key(&id) {
            return false;
        }
        last.insert(id, now);
        true
    }
}

static OS_GATE: LazyLock<OsNoticeGate> = LazyLock::new(OsNoticeGate::default);

/// O que o evento deixou para o Inbox e o aviso do SO. Vai à fila
/// ([`enqueue`]): a thread de leitura do PTY não grava no SQLite.
pub(crate) struct Settled {
    /// A espera remota aberta saiu: a linha pendente deixa de estar.
    pub left_wait: bool,
    /// O aviso novo.
    pub notice: Option<Notice>,
    /// O evento é o estado guardado entregue no `attach`.
    pub replay: bool,
}

/// O que o evento muda no estado em memória da sessão `Remote` deste host.
/// Devolve a sessão a emitir (se mudou) e o que fica para o Inbox. Sessão
/// que não é desta origem: `None`.
pub(crate) fn settle(
    sessions: &SessionManager,
    id: SessionId,
    host_id: &str,
    event: &RemoteEvent,
    replay: bool,
) -> Option<(Option<Session>, Settled)> {
    let (changed, notice, left_wait) = sessions.apply_remote_agent(id, host_id, event, replay)?;
    Some((
        changed,
        Settled {
            left_wait,
            notice,
            replay,
        },
    ))
}

/// O Inbox (primeiro a espera que saiu, depois o aviso) e o aviso do SO, se
/// o `gate` deixa. Devolve se o Inbox mudou e o aviso do SO. Roda na fila.
/// `now` é o instante do aviso, para o `gate`.
///
/// Escolha 13 depois de reiniciar o app: a memória do que já foi avisado
/// morreu com o app, e o replay de uma espera que a última linha remota da
/// sessão já avisou não avisa de novo — só a reabre em "Precisa de você".
pub(crate) fn write_inbox(
    n: &crate::notifications::Notifications,
    gate: &OsNoticeGate,
    now: Instant,
    id: SessionId,
    host_id: &str,
    settled: Settled,
) -> (bool, Option<Notice>) {
    let mut wrote = false;
    if settled.left_wait {
        wrote |= n.remote_waits_settled(id);
    }
    let Some(notice) = settled.notice else {
        return (wrote, None);
    };
    if settled.replay && notice.is_wait() && n.remote_wait_reopened(id, &notice) {
        return (true, None);
    }
    wrote |= n.remote_agent(id, host_id, &notice);
    (wrote, gate.admit(id, now).then_some(notice))
}

type Job = Box<dyn FnOnce() + Send>;

/// O teto da fila do Inbox remoto. O `AGENT_BURST` do daemon roda no
/// servidor, que não é confiável: um host hostil que manda `Reply::Agent`
/// sem parar não pode fazer a memória do app crescer.
const QUEUE_CAP: usize = 1024;

/// Uma thread só, na ordem de chegada, com teto. O que o PTY leu de uma
/// sessão chega ao SQLite na mesma ordem, e a thread de leitura só põe na
/// fila.
struct Queue {
    tx: std::sync::mpsc::SyncSender<Job>,
    /// A fila encheu e o descarte já foi registrado; rearma quando a thread
    /// acha a fila vazia (um registro por enchente).
    flooded: Arc<AtomicBool>,
}

impl Queue {
    fn new(cap: usize) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(cap);
        let flooded = Arc::new(AtomicBool::new(false));
        let empty = flooded.clone();
        let _ = std::thread::Builder::new()
            .name("remote-agent-inbox".into())
            .spawn(move || loop {
                let job = match rx.try_recv() {
                    Ok(job) => job,
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {
                        empty.store(false, Ordering::Relaxed);
                        match rx.recv() {
                            Ok(job) => job,
                            Err(_) => break,
                        }
                    }
                };
                // Um trabalho que entra em pânico não derruba a fila: sem a
                // thread, todo aviso remoto seguinte se perderia.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                    eprintln!("[tyba] fila do Inbox remoto: um trabalho entrou em pânico");
                }
            });
        Self { tx, flooded }
    }

    /// Aviso novo: com a fila cheia, é descartado. Perder um aviso de uma
    /// enchente não deixa nada pendente no Inbox.
    fn push(&self, job: Job) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(job) {
            if !self.flooded.swap(true, Ordering::Relaxed) {
                eprintln!("[tyba] fila do Inbox remoto cheia: avisos descartados");
            }
        }
    }

    /// O que fecha uma espera (`remote_waits_settled`) não pode ser
    /// descartado, ou a linha fica pendente para sempre: espera vaga na
    /// fila. É o mais simples que fica correto, e a memória segue com teto
    /// (cada thread que espera segura um trabalho só). Quem espera é a
    /// thread de leitura do PTY do próprio host que encheu a fila, ou a
    /// saída do PTY e o "Abrir", que são raros.
    fn push_settle(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

static QUEUE: LazyLock<Queue> = LazyLock::new(|| Queue::new(QUEUE_CAP));

/// Põe `job` na fila do Inbox remoto, atrás do que já está lá. Com a fila
/// cheia, é descartado.
pub(crate) fn enqueue(job: impl FnOnce() + Send + 'static) {
    QUEUE.push(Box::new(job));
}

/// Como [`enqueue`], para o que fecha uma espera: nunca é descartado.
pub(crate) fn enqueue_settle(job: impl FnOnce() + Send + 'static) {
    QUEUE.push_settle(Box::new(job));
}

/// O PTY da aba de host saiu: a espera remota aberta no Inbox deixa de
/// estar, pela fila (depois dos avisos que ainda estão nela).
pub fn waits_settled(app: &AppHandle, id: SessionId) {
    let app = app.clone();
    enqueue_settle(move || crate::notifications::record(&app, |n| n.remote_waits_settled(id)));
}

/// Os avisos que o replay guardado antes do registro deixou (o "Abrir":
/// o replay chega antes de a sessão existir aqui), pelo mesmo caminho.
/// `waiting`: a aba ainda espera depois do replay; senão uma espera que
/// ficou pendente no Inbox (de antes do "Abrir") deixa de estar.
pub fn adopted(
    app: &AppHandle,
    id: SessionId,
    host_id: &str,
    notices: Vec<(Notice, bool)>,
    waiting: bool,
) {
    let app = app.clone();
    let host_id = host_id.to_string();
    enqueue_settle(move || {
        if !waiting {
            crate::notifications::record(&app, |n| n.remote_waits_settled(id));
        }
        for (notice, replay) in notices {
            let settled = Settled {
                left_wait: false,
                notice: Some(notice),
                replay,
            };
            inbox(&app, &host_id, id, settled);
        }
    });
}

fn deliver(app: &AppHandle, host_id: &str, id: SessionId, event: &AgentEvent, replay: bool) {
    let Some(event) = clean(event) else {
        return;
    };
    let state = app.state::<crate::AppState>();
    let Some((changed, settled)) = settle(&state.sessions, id, host_id, &event, replay) else {
        return;
    };
    if let Some(session) = changed {
        crate::session::emit_status(app, &session);
    }
    if !settled.left_wait && settled.notice.is_none() {
        return;
    }
    // O SQLite e o aviso do SO saem fora da thread de leitura do PTY.
    let app = app.clone();
    let host_id = host_id.to_string();
    let left_wait = settled.left_wait;
    let job = move || inbox(&app, &host_id, id, settled);
    if left_wait {
        enqueue_settle(job);
    } else {
        enqueue(job);
    }
}

/// Na fila: o Inbox e, se sai, o aviso do SO (numa thread à parte).
fn inbox(app: &AppHandle, host_id: &str, id: SessionId, settled: Settled) {
    let mut notice = None;
    crate::notifications::record(app, |n| {
        let (wrote, out) = write_inbox(n, &OS_GATE, Instant::now(), id, host_id, settled);
        notice = out;
        wrote
    });
    let Some(notice) = notice else {
        return;
    };
    let app = app.clone();
    let host_id = host_id.to_string();
    std::thread::spawn(move || notify(&app, &host_id, id, &notice));
}

/// O nome do Host de uma sessão: o alias do cadastro, ou o nome do
/// aparelho pareado quando o `host_id` é do tailnet (`tailnet:…`, T7), que
/// não está no cadastro.
fn host_label(
    app: &AppHandle,
    store: &crate::session::store::Store,
    host_id: &str,
) -> Option<String> {
    if crate::remote::link::is_tailnet_id(host_id) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return crate::tailnet::commands::device_name(app, host_id);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return None;
    }
    let _ = app;
    store
        .load_hosts()
        .ok()?
        .into_iter()
        .find(|h| h.id == host_id)
        .map(|h| h.alias)
}

fn notify(app: &AppHandle, host_id: &str, id: SessionId, notice: &Notice) {
    let state = app.state::<crate::AppState>();
    let host = host_label(app, &state.store, host_id).unwrap_or_else(|| "host".into());
    let session = state.sessions.get(id).map(|s| s.title).unwrap_or_default();
    let (kind, title, body) = notice_text(notice, &host, &session);
    crate::agent::session::notify_native_shown(
        app,
        &state.sessions,
        &state.store,
        kind,
        id,
        Some(&title),
        &body,
    );
}

/// O texto do aviso (escolha 12): título "claude pede permissão · host",
/// corpo "sessão · ferramenta · …". Permissão e "precisa de você" são
/// pedido (`Request`, o mesmo interruptor do prompt nativo, sem "Negar"),
/// e a falha também, como o `StopFailure` local; fim de turno é `Done`.
/// Quem redige é o `notify_native_shown`.
pub fn notice_text(notice: &Notice, host: &str, session: &str) -> (NotifyKind, String, String) {
    let join = |parts: &[Option<&str>]| {
        parts
            .iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let quoted = |s: &Option<String>| s.as_ref().map(|s| format!("“{s}”"));
    match notice {
        Notice::Permission { tool_name } => (
            NotifyKind::Request,
            format!("claude pede permissão · {host}"),
            join(&[
                Some(session),
                tool_name.as_deref(),
                Some("responda no prompt do agente"),
            ]),
        ),
        Notice::NeedsYou { summary } => (
            NotifyKind::Request,
            if notice.is_question() {
                format!("claude tem uma pergunta · {host}")
            } else {
                format!("claude precisa de você · {host}")
            },
            join(&[Some(session), quoted(summary).as_deref()]),
        ),
        Notice::TurnEnded { summary } => (
            NotifyKind::Done,
            format!("claude terminou o turno · {host}"),
            join(&[Some(session), quoted(summary).as_deref()]),
        ),
        Notice::TurnFailed { reason } => (
            NotifyKind::Request,
            format!("claude parou · {host}"),
            join(&[Some(session), Some(reason)]),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str) -> AgentEvent {
        AgentEvent {
            hook_event_name: name.into(),
            notification_type: None,
            tool_name: None,
            subagent: false,
            summary: None,
            has_background_tasks: false,
            has_session_crons: false,
            stop_hook_active: false,
        }
    }

    #[test]
    fn the_permission_notice_names_the_host_and_the_tool_and_never_denies() {
        let (kind, title, body) = notice_text(
            &Notice::Permission {
                tool_name: Some("Bash".into()),
            },
            "build-01",
            "exemplo",
        );
        assert_eq!(kind, NotifyKind::Request);
        assert_ne!(
            kind,
            NotifyKind::NativePrompt,
            "o prompt nativo ganha \"Negar\""
        );
        assert_eq!(title, "claude pede permissão · build-01");
        assert_eq!(body, "exemplo · Bash · responda no prompt do agente");
    }

    #[test]
    fn turn_and_question_notices_quote_the_summary() {
        let (kind, title, body) = notice_text(
            &Notice::TurnEnded {
                summary: Some("Pronto.".into()),
            },
            "build-01",
            "exemplo",
        );
        assert_eq!(kind, NotifyKind::Done);
        assert_eq!(title, "claude terminou o turno · build-01");
        assert_eq!(body, "exemplo · “Pronto.”");
        let (kind, title, body) =
            notice_text(&Notice::NeedsYou { summary: None }, "build-01", "exemplo");
        assert_eq!(kind, NotifyKind::Request);
        assert_eq!(title, "claude precisa de você · build-01");
        assert_eq!(body, "exemplo");
        // Com resumo é pergunta (dono, pergunta 1 do bloco 9).
        let (kind, title, body) = notice_text(
            &Notice::NeedsYou {
                summary: Some("Uso a branch nova?".into()),
            },
            "build-01",
            "exemplo",
        );
        assert_eq!(kind, NotifyKind::Request);
        assert_eq!(title, "claude tem uma pergunta · build-01");
        assert_eq!(body, "exemplo · “Uso a branch nova?”");
    }

    #[test]
    fn the_stop_marks_cross_the_wire_and_old_frames_default_to_false() {
        let mut stop = event("Stop");
        stop.has_background_tasks = true;
        stop.stop_hook_active = true;
        let e = clean(&stop).unwrap();
        assert!(e.has_background_tasks && e.stop_hook_active && !e.has_session_crons);
        // Quadro de um daemon anterior: sem os campos.
        let old: AgentEvent =
            serde_json::from_str(r#"{"hook_event_name":"Stop","subagent":false}"#).unwrap();
        let e = clean(&old).unwrap();
        assert!(!e.has_background_tasks && !e.has_session_crons && !e.stop_hook_active);
    }

    #[test]
    fn the_wire_event_is_cleaned_before_anything() {
        let mut raw = event("Notifica\u{202E}tion");
        raw.notification_type = Some("agent_needs_input\u{0007}".into());
        raw.summary = Some("ok\u{2066}\nfim".into());
        let ev = clean(&raw).unwrap();
        assert_eq!(ev.hook_event_name, "Notification");
        assert_eq!(ev.notification_type.as_deref(), Some("agent_needs_input"));
        assert_eq!(ev.summary.as_deref(), Some("ok fim"));
        assert_eq!(clean(&event("\u{200B}")), None);
    }

    #[test]
    fn a_tool_name_that_is_a_sentence_is_dropped_and_oversize_fails_check() {
        let mut raw = event("PermissionRequest");
        raw.tool_name = Some("Bash rode isto agora".into());
        assert_eq!(clean(&raw).unwrap().tool_name, None);
        raw.tool_name = Some("x".repeat(tyba_ptyd::protocol::MAX_AGENT_NAME_BYTES + 1));
        assert_eq!(clean(&raw), None);
    }

    /// A fila guarda a ordem de chegada, e quem põe nela não espera o
    /// trabalho (a thread de leitura do PTY).
    #[test]
    fn the_inbox_queue_keeps_the_order_and_does_not_block() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        enqueue(move || {
            let _ = hold.recv_timeout(Duration::from_secs(10));
        });
        let started = Instant::now();
        for i in 0..100 {
            let tx = tx.clone();
            enqueue(move || tx.send(i).unwrap());
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "enqueue esperou o trabalho"
        );
        release.send(()).unwrap();
        let got: Vec<i32> = (0..100)
            .map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
    }

    /// Uma enchente acima do teto não cresce a fila: o que passa é
    /// descartado. O settle que vem depois espera vaga e é aplicado.
    #[test]
    fn a_flood_is_capped_and_a_settle_after_it_still_runs() {
        use std::sync::atomic::AtomicUsize;
        const CAP: usize = 4;
        let queue = Arc::new(Queue::new(CAP));
        let ran = Arc::new(AtomicUsize::new(0));
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let (busy_tx, busy) = std::sync::mpsc::channel::<()>();
        queue.push(Box::new(move || {
            busy_tx.send(()).unwrap();
            let _ = hold.recv_timeout(Duration::from_secs(10));
        }));
        busy.recv_timeout(Duration::from_secs(10)).unwrap();
        for _ in 0..CAP * 100 {
            let ran = ran.clone();
            queue.push(Box::new(move || {
                ran.fetch_add(1, Ordering::SeqCst);
            }));
        }
        assert!(queue.flooded.load(Ordering::Relaxed));
        let (settled_tx, settled) = std::sync::mpsc::channel::<()>();
        let settler = {
            let queue = queue.clone();
            std::thread::spawn(move || {
                queue.push_settle(Box::new(move || settled_tx.send(()).unwrap()))
            })
        };
        release.send(()).unwrap();
        settled.recv_timeout(Duration::from_secs(10)).unwrap();
        settler.join().unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), CAP, "só o teto passou");
    }

    /// Um trabalho que entra em pânico não para a fila: o seguinte roda.
    #[test]
    fn a_panicking_job_does_not_stop_the_queue() {
        let queue = Queue::new(4);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        queue.push(Box::new(|| panic!("pânico sintético")));
        queue.push(Box::new(move || tx.send(()).unwrap()));
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    /// Como o `StopFailure` local: a falha é pedido, não "terminou".
    #[test]
    fn a_failed_turn_is_a_request_notice() {
        let (kind, title, _) = notice_text(
            &Notice::TurnFailed {
                reason: "limite de uso atingido",
            },
            "build-01",
            "exemplo",
        );
        assert_eq!(kind, NotifyKind::Request);
        assert_eq!(title, "claude parou · build-01");
    }
}
