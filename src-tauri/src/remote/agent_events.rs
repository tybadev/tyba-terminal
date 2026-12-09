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

/// O que o Inbox faz com o evento: a espera remota aberta saiu
/// (`Settle`: a linha pendente deixa de estar) e o aviso novo (`Notice`).
pub(crate) enum Inbox<'a> {
    Settle,
    Notice(&'a Notice),
}

/// O que o evento muda: o estado em memória da sessão `Remote` deste host
/// e o Inbox (`record`: primeiro a espera que saiu, depois o aviso). Devolve a sessão a
/// emitir (se mudou) e o aviso do SO, se o `gate` deixa. Sessão que não é
/// desta origem: nada. `now` é o instante do evento, para o `gate`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle(
    sessions: &SessionManager,
    gate: &OsNoticeGate,
    now: Instant,
    mut record: impl FnMut(Inbox<'_>),
    id: SessionId,
    host_id: &str,
    event: &RemoteEvent,
    replay: bool,
) -> (Option<Session>, Option<Notice>) {
    let Some((changed, notice, left_wait)) =
        sessions.apply_remote_agent(id, host_id, event, replay)
    else {
        return (None, None);
    };
    if left_wait {
        record(Inbox::Settle);
    }
    let notice = notice.filter(|notice| {
        record(Inbox::Notice(notice));
        gate.admit(id, now)
    });
    (changed, notice)
}

/// Os avisos que o replay guardado antes do registro deixou (o "Abrir":
/// o replay chega antes de a sessão existir aqui), pelo mesmo caminho.
/// `waiting`: a aba ainda espera depois do replay; senão uma espera que
/// ficou pendente no Inbox (de antes do "Abrir") deixa de estar.
pub fn adopted(app: &AppHandle, id: SessionId, host_id: &str, notices: Vec<Notice>, waiting: bool) {
    if !waiting {
        crate::notifications::record(app, |n| n.remote_waits_settled(id));
    }
    for notice in notices {
        crate::notifications::record(app, |n| n.remote_agent(id, host_id, &notice));
        if OS_GATE.admit(id, Instant::now()) {
            let app = app.clone();
            let host_id = host_id.to_string();
            std::thread::spawn(move || notify(&app, &host_id, id, &notice));
        }
    }
}

fn deliver(app: &AppHandle, host_id: &str, id: SessionId, event: &AgentEvent, replay: bool) {
    let Some(event) = clean(event) else {
        return;
    };
    let state = app.state::<crate::AppState>();
    let (changed, notice) = settle(
        &state.sessions,
        &OS_GATE,
        Instant::now(),
        |op| crate::notifications::record(app, |n| n.remote_inbox(id, host_id, op)),
        id,
        host_id,
        &event,
        replay,
    );
    if let Some(session) = changed {
        crate::session::emit_status(app, &session);
    }
    let Some(notice) = notice else {
        return;
    };
    // O aviso do SO sai fora da thread de leitura do PTY.
    let app = app.clone();
    let host_id = host_id.to_string();
    std::thread::spawn(move || notify(&app, &host_id, id, &notice));
}

fn notify(app: &AppHandle, host_id: &str, id: SessionId, notice: &Notice) {
    let state = app.state::<crate::AppState>();
    let host = state
        .store
        .load_hosts()
        .ok()
        .and_then(|hosts| hosts.into_iter().find(|h| h.id == host_id))
        .map(|h| h.alias)
        .unwrap_or_else(|| "host".into());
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
