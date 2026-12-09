//! O estado do agente de uma aba de host (SSH fase 2, bloco 7): o que o hook
//! do `claude` no servidor mandou pelo daemon (`Reply::Agent`), já limpo,
//! virado no mesmo [`signal_for`] do local. Puro e sem disco: vive só em
//! [`Session::remote_agent`](crate::session::Session::remote_agent), como o
//! palpite de tela, e nunca vai ao SQLite, ao scrollback nem a transcript.
//!
//! Todo evento é aviso, nunca ação (decisão 9 e ADR): daqui sai um status,
//! uma nota e, no máximo, um [`Notice`] para o aviso do SO. Nada mata
//! processo, escreve no PTY, abre fila de prompts ou lê caminho local.
//!
//! Os campos que chegam são só os da decisão 8 e são texto de outra máquina:
//! [`RemoteEvent::clean`] tira controle e bidi dos quatro e redige o resumo
//! com os `\n` intactos (a chave PEM só casa com eles), e só depois junta os
//! brancos e corta — a ordem do `redact_cut` local.

use serde::Serialize;

use crate::session::redact::redact;
use crate::session::{AwaitingReason, SessionStatus};
use crate::status::agent_events::{
    is_native_prompt, note_for_event, signal_for, status_on_idle_prompt, status_on_interrupt,
    status_on_needs_input, status_on_stop_failure, AgentSignal,
};

/// Teto do resumo na tela, o mesmo do fim de turno local.
pub const SUMMARY_MAX_CHARS: usize = 140;

/// O evento do hook remoto, limpo. Só os campos da decisão 8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEvent {
    pub hook_event_name: String,
    pub notification_type: Option<String>,
    pub tool_name: Option<String>,
    pub subagent: bool,
    pub summary: Option<String>,
}

impl RemoteEvent {
    /// Limpa os quatro campos de texto. `None` quando o nome do evento não
    /// sobra (vazio depois da limpeza).
    pub fn clean(
        hook_event_name: &str,
        notification_type: Option<&str>,
        tool_name: Option<&str>,
        subagent: bool,
        summary: Option<&str>,
    ) -> Option<Self> {
        Some(Self {
            hook_event_name: clean_name(hook_event_name)?,
            notification_type: notification_type.and_then(clean_name),
            tool_name: tool_name.and_then(clean_name),
            subagent,
            summary: summary.and_then(clean_summary),
        })
    }
}

/// Caractere que muda a ordem ou some na tela, ou de controle: a lista do
/// `clean_label` do daemon (formatação, bidi, largura zero, separadores de
/// linha, preenchedores) mais as tags Unicode.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// Nome curto (evento, tipo, ferramenta): sem controle nem bidi, sem as
/// pontas em branco, redigido. Vazio vira `None`.
fn clean_name(raw: &str) -> Option<String> {
    let kept: String = raw.chars().filter(|c| !hidden(*c)).collect();
    let kept = kept.trim();
    (!kept.is_empty()).then(|| redact(kept).into_owned())
}

/// O resumo: redigido com os `\n` intactos; depois sem controle e bidi,
/// brancos juntos, redigido de novo (tirar um invisível pode juntar as duas
/// metades de um segredo) e cortado em [`SUMMARY_MAX_CHARS`].
pub fn clean_summary(raw: &str) -> Option<String> {
    let first = redact(raw);
    let plain: String = first
        .chars()
        .filter_map(|c| match c {
            c if c.is_control() => Some(' '),
            c if hidden(c) => None,
            c => Some(c),
        })
        .collect();
    let collapsed = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let again = redact(&collapsed);
    if again.is_empty() {
        return None;
    }
    if again.chars().count() <= SUMMARY_MAX_CHARS {
        return Some(again.into_owned());
    }
    let cut: String = again.chars().take(SUMMARY_MAX_CHARS - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// O estado do agente remoto na sessão. Só memória.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemoteAgent {
    /// Os mesmos estados e motivos do local (`Running`, `Idle`,
    /// `AwaitingInput` com `Reply` ou `NativePrompt`).
    pub status: SessionStatus,
    /// A ferramenta do pedido de permissão aberto (decisão 8: só o nome,
    /// nunca o comando). Só com o prompt nativo.
    pub tool_name: Option<String>,
    /// `Running` só porque há subagente trabalhando, como o local.
    pub subagents_working: bool,
    /// "compactando contexto" entre o `PreCompact` e o próximo evento.
    pub note: Option<String>,
    #[serde(skip)]
    subagents: u32,
    /// O resumo do `Stop` segurado enquanto há subagente.
    #[serde(skip)]
    held_summary: Option<String>,
    /// A espera de agora já virou aviso do SO (escolha 13).
    #[serde(skip)]
    notified: bool,
}

impl RemoteAgent {
    fn new() -> Self {
        Self {
            status: SessionStatus::Idle { summary: None },
            tool_name: None,
            subagents_working: false,
            note: None,
            subagents: 0,
            held_summary: None,
            notified: false,
        }
    }

    /// Esperando o dono (permissão, pergunta, precisa de você).
    pub fn waiting(&self) -> bool {
        matches!(self.status, SessionStatus::AwaitingInput { .. })
    }
}

/// O aviso do SO que o evento pede. Nunca "Negar" (decisão 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// O prompt de permissão do claude abriu; só o nome da ferramenta.
    Permission { tool_name: Option<String> },
    /// `agent_needs_input`: o claude parou esperando o dono.
    NeedsYou { summary: Option<String> },
    /// O turno terminou.
    TurnEnded { summary: Option<String> },
    /// O turno acabou por erro da API.
    TurnFailed { reason: &'static str },
}

impl Notice {
    fn is_wait(&self) -> bool {
        matches!(self, Notice::Permission { .. } | Notice::NeedsYou { .. })
    }
}

/// O próximo estado e o aviso, a partir do anterior. `None` no estado: o
/// agente saiu (`SessionEnd`). `replay`: o estado guardado pelo daemon,
/// entregue ao religar (decisão 7) — só vira aviso se é uma espera que este
/// app ainda não avisou (escolha 13).
pub fn step(
    prev: Option<&RemoteAgent>,
    ev: &RemoteEvent,
    replay: bool,
) -> (Option<RemoteAgent>, Option<Notice>) {
    let mut st = prev.cloned().unwrap_or_else(RemoteAgent::new);
    let signal = signal_for(&ev.hook_event_name, ev.notification_type.as_deref());
    if let Some(note) = note_for_event(signal.as_ref(), ev.subagent) {
        st.note = note.map(str::to_string);
    }
    let mut notice = None;
    if ev.hook_event_name == "PermissionRequest" {
        st.status = SessionStatus::AwaitingInput {
            hint: ev.tool_name.clone(),
            reason: AwaitingReason::NativePrompt,
        };
        st.tool_name = ev.tool_name.clone();
        notice = Some(Notice::Permission {
            tool_name: ev.tool_name.clone(),
        });
    }
    match signal {
        Some(AgentSignal::Working) => {
            // Ferramenta de subagente não tira o prompt nativo do pai.
            if !(ev.subagent && is_native_prompt(&st.status)) {
                st.status = SessionStatus::Running;
            }
            if !ev.subagent {
                st.subagents_working = false;
            }
        }
        Some(AgentSignal::TurnEnded) if st.subagents > 0 => {
            st.status = SessionStatus::Running;
            st.subagents_working = true;
            st.held_summary = ev.summary.clone();
        }
        Some(AgentSignal::TurnEnded) => {
            st.status = SessionStatus::Idle {
                summary: ev.summary.clone(),
            };
            notice = Some(Notice::TurnEnded {
                summary: ev.summary.clone(),
            });
        }
        Some(AgentSignal::TurnFailed) => {
            let reason = crate::agent::usage::stop_failure_reason(ev.summary.as_deref());
            st.status = status_on_stop_failure(reason);
            st.subagents_working = false;
            notice = Some(Notice::TurnFailed { reason });
        }
        Some(AgentSignal::AwaitingInput) => {
            if let Some(next) = status_on_idle_prompt(&st.status) {
                st.status = next;
            }
        }
        Some(AgentSignal::NeedsInput) => {
            if let Some(next) = status_on_needs_input(&st.status) {
                st.status = next;
                notice = Some(Notice::NeedsYou {
                    summary: ev.summary.clone(),
                });
            }
        }
        Some(AgentSignal::Ended) if !ev.subagent => return (None, None),
        Some(AgentSignal::SubagentStarted) => {
            st.subagents += 1;
            if matches!(st.status, SessionStatus::Idle { .. }) {
                st.status = SessionStatus::Running;
                st.subagents_working = true;
            }
        }
        Some(AgentSignal::SubagentEnded) => {
            st.subagents = st.subagents.saturating_sub(1);
            if st.subagents == 0
                && st.subagents_working
                && matches!(st.status, SessionStatus::Running)
            {
                let summary = st.held_summary.take();
                st.status = SessionStatus::Idle {
                    summary: summary.clone(),
                };
                st.subagents_working = false;
                notice = Some(Notice::TurnEnded { summary });
            }
        }
        Some(AgentSignal::Interrupted) => {
            if let Some(next) = status_on_interrupt(&st.status) {
                st.status = next;
            }
        }
        Some(AgentSignal::Ready | AgentSignal::Compacting | AgentSignal::Ended) | None => {}
    }
    if !is_native_prompt(&st.status) {
        st.tool_name = None;
    }
    // Escolha 13: o que vem no religar só avisa se é uma espera que este
    // app ainda não avisou; o resto só muda o estado. A marca vale enquanto
    // a mesma espera continua.
    let already = prev.is_some_and(|p| p.notified && p.status == st.status);
    st.notified = already;
    let notice = match notice {
        Some(n) if n.is_wait() => (!replay || !already).then_some(n),
        Some(n) => (!replay).then_some(n),
        None => None,
    };
    if notice.as_ref().is_some_and(Notice::is_wait) {
        st.notified = true;
    }
    (Some(st), notice)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str) -> RemoteEvent {
        RemoteEvent::clean(name, None, None, false, None).unwrap()
    }

    fn with(name: &str, f: impl FnOnce(&mut RemoteEvent)) -> RemoteEvent {
        let mut e = ev(name);
        f(&mut e);
        e
    }

    fn run(events: &[RemoteEvent]) -> (Option<RemoteAgent>, Vec<Notice>) {
        let mut st = None;
        let mut notices = Vec::new();
        for e in events {
            let (next, notice) = step(st.as_ref(), e, false);
            st = next;
            notices.extend(notice);
        }
        (st, notices)
    }

    #[test]
    fn stop_ends_the_turn_with_its_summary_and_notifies() {
        let stop = with("Stop", |e| {
            e.summary = clean_summary("Ajustei o cabeçalho.")
        });
        let (st, notices) = run(&[ev("UserPromptSubmit"), stop]);
        let st = st.unwrap();
        assert_eq!(
            st.status,
            SessionStatus::Idle {
                summary: Some("Ajustei o cabeçalho.".into())
            }
        );
        assert_eq!(
            notices,
            [Notice::TurnEnded {
                summary: Some("Ajustei o cabeçalho.".into())
            }]
        );
    }

    /// Igual ao local: o `idle_prompt` não muda o status nem avisa.
    #[test]
    fn an_idle_notification_changes_nothing() {
        let idle = with("Notification", |e| {
            e.notification_type = Some("idle_prompt".into())
        });
        let (before, _) = run(&[ev("Stop")]);
        let (after, notice) = step(before.as_ref(), &idle, false);
        assert_eq!(after, before);
        assert_eq!(notice, None);
    }

    #[test]
    fn needs_input_waits_for_a_reply_and_notifies() {
        let needs = with("Notification", |e| {
            e.notification_type = Some("agent_needs_input".into());
            e.summary = clean_summary("Qual branch?");
        });
        let (st, notices) = run(&[ev("UserPromptSubmit"), needs]);
        assert_eq!(
            st.unwrap().status,
            SessionStatus::AwaitingInput {
                hint: None,
                reason: AwaitingReason::Reply
            }
        );
        assert_eq!(
            notices,
            [Notice::NeedsYou {
                summary: Some("Qual branch?".into())
            }]
        );
    }

    #[test]
    fn a_permission_request_opens_the_native_prompt_with_the_tool_only() {
        let ask = with("PermissionRequest", |e| e.tool_name = Some("Bash".into()));
        let (st, notices) = run(&[ev("PreToolUse"), ask]);
        let st = st.unwrap();
        assert_eq!(
            st.status,
            SessionStatus::AwaitingInput {
                hint: Some("Bash".into()),
                reason: AwaitingReason::NativePrompt
            }
        );
        assert_eq!(st.tool_name.as_deref(), Some("Bash"));
        assert_eq!(
            notices,
            [Notice::Permission {
                tool_name: Some("Bash".into())
            }]
        );
        // A ferramenta rodou: sai do prompt, sem a ferramenta.
        let (st, notice) = step(Some(&st), &ev("PostToolUse"), false);
        let st = st.unwrap();
        assert_eq!(st.status, SessionStatus::Running);
        assert_eq!(st.tool_name, None);
        assert_eq!(notice, None);
    }

    #[test]
    fn a_subagent_tool_does_not_close_the_parents_prompt() {
        let ask = with("PermissionRequest", |e| e.tool_name = Some("Bash".into()));
        let sub_tool = with("PostToolUse", |e| e.subagent = true);
        let (st, _) = run(&[ask, sub_tool]);
        assert!(is_native_prompt(&st.unwrap().status));
    }

    #[test]
    fn a_stop_with_a_live_subagent_is_held_until_it_ends() {
        let sub_start = with("SubagentStart", |e| e.subagent = true);
        let sub_stop = with("SubagentStop", |e| e.subagent = true);
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (st, notices) = run(&[ev("UserPromptSubmit"), sub_start, stop]);
        let st = st.unwrap();
        assert_eq!(st.status, SessionStatus::Running);
        assert!(st.subagents_working);
        assert!(notices.is_empty());
        let (st, notice) = step(Some(&st), &sub_stop, false);
        assert_eq!(
            st.unwrap().status,
            SessionStatus::Idle {
                summary: Some("feito".into())
            }
        );
        assert_eq!(
            notice,
            Some(Notice::TurnEnded {
                summary: Some("feito".into())
            })
        );
    }

    #[test]
    fn session_end_clears_the_agent_and_compaction_is_a_note() {
        let (st, _) = run(&[ev("SessionStart"), ev("PreCompact")]);
        assert_eq!(st.unwrap().note.as_deref(), Some("compactando contexto"));
        let (st, _) = run(&[ev("SessionStart"), ev("SessionEnd")]);
        assert_eq!(st, None);
    }

    #[test]
    fn stop_failure_says_why_without_the_raw_error() {
        let failed = with("StopFailure", |e| e.summary = Some("rate_limit".into()));
        let (st, notices) = run(&[ev("UserPromptSubmit"), failed]);
        assert_eq!(
            st.unwrap().status,
            SessionStatus::Idle {
                summary: Some("Falhou: limite de uso atingido".into())
            }
        );
        assert_eq!(
            notices,
            [Notice::TurnFailed {
                reason: "limite de uso atingido"
            }]
        );
    }

    /// Escolha 13 e o gate do bloco 3: o que vem no religar só muda o estado,
    /// salvo uma espera que este app ainda não avisou.
    #[test]
    fn a_replay_notifies_only_a_wait_not_yet_notified() {
        let ask = with("PermissionRequest", |e| e.tool_name = Some("Bash".into()));
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        // Fim de turno no religar: só o estado.
        let (st, notice) = step(None, &stop, true);
        assert!(st.is_some());
        assert_eq!(notice, None);
        // Espera nunca avisada (app novo): avisa uma vez.
        let (st, notice) = step(None, &ask, true);
        assert!(matches!(notice, Some(Notice::Permission { .. })));
        // A mesma espera de novo no próximo religar: não avisa.
        let (st, notice) = step(st.as_ref(), &ask, true);
        assert_eq!(notice, None);
        // Avisada ao vivo e reentregue no religar: não avisa.
        let (live, notice) = step(None, &ask, false);
        assert!(notice.is_some());
        let (_, notice) = step(live.as_ref(), &ask, true);
        assert_eq!(notice, None);
        // Saiu da espera: a próxima espera volta a valer.
        let (st, _) = step(st.as_ref(), &ev("PostToolUse"), false);
        let (_, notice) = step(st.as_ref(), &ask, true);
        assert!(notice.is_some());
    }

    #[test]
    fn a_synthetic_pem_in_the_summary_is_redacted() {
        let line = &"SYNTHETICFAKE".repeat(5)[..64];
        let lines = format!("{line}\n").repeat(6);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{lines}-----END PRIVATE KEY-----\n");
        let raw = format!("A chave:\n{pem}e pronto");
        let out = clean_summary(&raw).unwrap();
        assert!(!out.contains("SYNTHETICFAKE"), "{out}");
        assert!(
            out.contains(crate::session::redact::REDACTION_MARK),
            "{out}"
        );
        assert!(out.starts_with("A chave:"), "{out}");
        assert!(!out.contains('\n'), "{out}");
    }

    #[test]
    fn bidi_and_control_are_cleaned_from_every_text_field() {
        let e = RemoteEvent::clean(
            "St\u{202E}op\u{0007}",
            Some("idle\u{200B}_prompt"),
            Some("Ba\u{2066}sh\u{001b}[31m"),
            false,
            Some("linha\u{202E} um\n\tdois\u{0000} \u{2028} tres"),
        )
        .unwrap();
        assert_eq!(e.hook_event_name, "Stop");
        assert_eq!(e.notification_type.as_deref(), Some("idle_prompt"));
        assert_eq!(e.tool_name.as_deref(), Some("Bash[31m"));
        assert_eq!(e.summary.as_deref(), Some("linha um dois tres"));
        for text in [
            &e.hook_event_name,
            e.tool_name.as_ref().unwrap(),
            e.summary.as_ref().unwrap(),
        ] {
            assert!(!text.chars().any(hidden), "{text:?}");
        }
        // Um nome que só tinha invisível não sobra.
        assert_eq!(
            RemoteEvent::clean("\u{202E}\u{200B}", None, None, false, None),
            None
        );
    }

    #[test]
    fn a_long_summary_is_cut_after_redaction() {
        let out = clean_summary(&"palavra ".repeat(100)).unwrap();
        assert_eq!(out.chars().count(), SUMMARY_MAX_CHARS);
        assert!(out.ends_with('…'));
    }
}
