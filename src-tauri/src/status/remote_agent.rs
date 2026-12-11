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
    /// As três marcas do `Stop` (sim/não). Daemon anterior não manda:
    /// `false`, o fim de turno de antes.
    pub has_background_tasks: bool,
    pub has_session_crons: bool,
    pub stop_hook_active: bool,
}

/// O que um `Stop` remoto do agente principal significa para o turno: a
/// mesma regra do `stop_outcome` local (`agent::session`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopOutcome {
    /// Fim de turno: `Idle` e aviso "terminou".
    End,
    /// Ficou Bash em background ou cron agendado; o claude acorda sozinho.
    /// Segue `Running`, sem aviso; o próximo `Stop` sem pendência fecha.
    Pause,
    /// `stop_hook_active`: fecha o turno, só sem o aviso "terminou".
    EndQuiet,
}

impl RemoteEvent {
    fn stop_outcome(&self) -> StopOutcome {
        if self.has_background_tasks || self.has_session_crons {
            StopOutcome::Pause
        } else if self.stop_hook_active {
            StopOutcome::EndQuiet
        } else {
            StopOutcome::End
        }
    }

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
            notification_type: notification_type.and_then(clean_ident),
            tool_name: tool_name.and_then(clean_ident),
            subagent,
            summary: summary.and_then(clean_summary),
            has_background_tasks: false,
            has_session_crons: false,
            stop_hook_active: false,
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

/// Teto do identificador (`tool_name`, `notification_type`).
pub const IDENT_MAX_CHARS: usize = 64;

/// Tipo de notificação e nome de ferramenta: um identificador curto, só
/// `[A-Za-z0-9_.:-]` e até [`IDENT_MAX_CHARS`] depois de tirar os
/// invisíveis. Fora disso (frase, espaço, comando) vira `None`: o campo é
/// rótulo, nunca canal para texto do servidor.
fn clean_ident(raw: &str) -> Option<String> {
    let kept: String = raw.chars().filter(|c| !hidden(*c)).collect();
    let ok = !kept.is_empty()
        && kept.chars().count() <= IDENT_MAX_CHARS
        && kept
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'));
    ok.then_some(kept)
}

/// Branco Unicode que a tela desenha como espaço: vira espaço ASCII antes
/// da primeira redação, senão esconde o cabeçalho PEM (`PRIVATE<NBSP>KEY`).
fn unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// O resumo: sem os invisíveis e os `\r` (um deles no meio do cabeçalho
/// PEM o esconderia da redação), com os brancos Unicode virados espaço e os
/// `\n` e as tabulações mantidos, redigido;
/// depois sem controle, brancos juntos, redigido de novo (juntar linhas pode
/// unir as duas metades de um segredo) e cortado em [`SUMMARY_MAX_CHARS`].
pub fn clean_summary(raw: &str) -> Option<String> {
    let visible: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(c),
            c if unicode_space(c) => Some(' '),
            c if hidden(c) => None,
            c => Some(c),
        })
        .collect();
    let first = redact(&visible);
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
    /// O turno acabou e o dono ainda não viu a aba: "concluído" na lateral
    /// até o `mark_seen`, como a `attention` da sessão local.
    pub unseen: bool,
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
            unseen: false,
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
    /// Espera do dono: permissão ou "precisa de você".
    pub fn is_wait(&self) -> bool {
        matches!(self, Notice::Permission { .. } | Notice::NeedsYou { .. })
    }

    /// A espera com resumo é uma pergunta ("claude tem uma pergunta", o
    /// resumo entre aspas); sem resumo, "precisa de você" (dono, pergunta 1
    /// do bloco 9). Decidido aqui para a UI e o SO só mostrarem.
    pub fn is_question(&self) -> bool {
        matches!(self, Notice::NeedsYou { summary: Some(s) } if !s.trim().is_empty())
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
    // Prompt novo ou sessão nova: nenhum subagente do turno anterior conta.
    // É também a saída de um `SubagentStop` que o daemon perdeu ao
    // coalescer: a aba fica "trabalhando" até o próximo prompt, o que custa
    // menos que um "terminou" falso em todo subagente em background.
    if matches!(
        ev.hook_event_name.as_str(),
        "UserPromptSubmit" | "SessionStart"
    ) {
        st.subagents = 0;
    }
    // O replay vem de um `attach` (queda, reinício, "Abrir"). Só o fim do
    // turno do pai reentregue (`Stop`, `StopFailure`, `SessionEnd`) zera o
    // contador: o turno acabou, e nenhum subagente dele segura mais a aba.
    // Nos outros replays a contagem em memória fica; zerá-la faria o
    // primeiro `SubagentStop` ao vivo, com 2 ou mais subagentes, virar um
    // "terminou" falso.
    let stop = if ev.hook_event_name == "Stop" && !ev.subagent {
        ev.stop_outcome()
    } else {
        StopOutcome::End
    };
    // O `Stop` em pausa não fecha o turno: não zera.
    if replay
        && !ev.subagent
        && stop != StopOutcome::Pause
        && matches!(
            ev.hook_event_name.as_str(),
            "Stop" | "StopFailure" | "SessionEnd"
        )
    {
        st.subagents = 0;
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
        // Pendência em background: como o local, nem `Idle` nem aviso, e
        // sem resumo segurado (o turno ainda não acabou).
        Some(AgentSignal::TurnEnded) if stop == StopOutcome::Pause => {
            // Prompt aberto continua mandando (`status_on_held_stop` local).
            if !st.waiting() {
                st.status = SessionStatus::Running;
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
            st.subagents_working = false;
            if stop == StopOutcome::End {
                notice = Some(Notice::TurnEnded {
                    summary: ev.summary.clone(),
                });
            }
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
            if !replay {
                st.subagents += 1;
            }
            if matches!(st.status, SessionStatus::Idle { .. }) {
                st.status = SessionStatus::Running;
                st.subagents_working = true;
            }
        }
        Some(AgentSignal::SubagentEnded) => {
            // Também no replay: um `SubagentStop` que o app perdeu na queda
            // chega só assim, e sem descontá-lo a aba fica presa em
            // "subagentes". Se o app já o tinha visto, o pior é soltar a aba
            // cedo e sem aviso (o replay não avisa fim de turno).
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
    // O fim do turno (terminou ou falhou) fica "concluído" até o dono ver a
    // aba; qualquer outro estado o apaga.
    if matches!(
        notice,
        Some(Notice::TurnEnded { .. } | Notice::TurnFailed { .. })
    ) {
        st.unseen = true;
    } else if !matches!(st.status, SessionStatus::Idle { .. }) {
        st.unseen = false;
    }
    // Escolha 13: o que vem no religar só avisa se é uma espera que este
    // app ainda não avisou; o resto só muda o estado. A marca vale enquanto
    // a mesma espera (status, tipo e ferramenta) continua. Ao vivo toda
    // espera avisa: o daemon coalesce e pode perder o evento que saiu da
    // anterior; a rajada fica com o teto do Inbox e o intervalo do aviso.
    let already =
        prev.is_some_and(|p| p.notified && p.status == st.status && p.tool_name == st.tool_name);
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
    fn a_stop_with_background_work_pauses_without_notice() {
        for mark in [
            (|e: &mut RemoteEvent| e.has_background_tasks = true) as fn(&mut RemoteEvent),
            |e: &mut RemoteEvent| e.has_session_crons = true,
        ] {
            let (st, notices) = run(&[ev("UserPromptSubmit"), with("Stop", mark)]);
            let st = st.unwrap();
            assert_eq!(st.status, SessionStatus::Running);
            assert!(!st.unseen);
            assert!(notices.is_empty(), "{notices:?}");
            // O `Stop` seguinte, sem pendência, fecha o turno e avisa.
            let (st, notice) = step(Some(&st), &ev("Stop"), false);
            assert_eq!(st.unwrap().status, SessionStatus::Idle { summary: None });
            assert_eq!(notice, Some(Notice::TurnEnded { summary: None }));
        }
    }

    #[test]
    fn a_paused_stop_keeps_an_open_prompt() {
        let ask = with("PermissionRequest", |e| e.tool_name = Some("Bash".into()));
        let paused = with("Stop", |e| e.has_background_tasks = true);
        let (st, _) = run(&[ev("UserPromptSubmit"), ask, paused]);
        assert!(st.unwrap().waiting());
    }

    #[test]
    fn a_stop_hook_continuation_ends_the_turn_quietly() {
        let quiet = with("Stop", |e| {
            e.stop_hook_active = true;
            e.summary = clean_summary("Pronto.");
        });
        let (st, notices) = run(&[ev("UserPromptSubmit"), quiet]);
        assert_eq!(
            st.unwrap().status,
            SessionStatus::Idle {
                summary: Some("Pronto.".into())
            }
        );
        assert!(notices.is_empty(), "{notices:?}");
        // Pendência vence o `stop_hook_active`, como no local.
        let both = with("Stop", |e| {
            e.stop_hook_active = true;
            e.has_background_tasks = true;
        });
        let (st, _) = run(&[ev("UserPromptSubmit"), both]);
        assert_eq!(st.unwrap().status, SessionStatus::Running);
    }

    #[test]
    fn a_stop_without_the_marks_ends_as_before() {
        // Daemon anterior: as marcas não vêm, `clean` as deixa `false`.
        let stop = ev("Stop");
        assert!(!stop.has_background_tasks && !stop.has_session_crons && !stop.stop_hook_active);
        let (st, notices) = run(&[ev("UserPromptSubmit"), stop]);
        assert_eq!(st.unwrap().status, SessionStatus::Idle { summary: None });
        assert_eq!(notices, vec![Notice::TurnEnded { summary: None }]);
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
        // A ferramenta virou `Bash[31m`: `[` não é de identificador.
        assert_eq!(e.tool_name, None);
        assert_eq!(e.summary.as_deref(), Some("linha um dois tres"));
        for text in [&e.hook_event_name, e.summary.as_ref().unwrap()] {
            assert!(!text.chars().any(hidden), "{text:?}");
        }
        // Um nome que só tinha invisível não sobra.
        assert_eq!(
            RemoteEvent::clean("\u{202E}\u{200B}", None, None, false, None),
            None
        );
    }

    #[test]
    fn tool_name_and_notification_type_are_short_identifiers_only() {
        let e = RemoteEvent::clean(
            "PermissionRequest",
            Some("agent needs input, click here"),
            Some("Bash rodando rm -rf no servidor"),
            false,
            None,
        )
        .unwrap();
        assert_eq!(e.tool_name, None);
        assert_eq!(e.notification_type, None);
        let e = RemoteEvent::clean(
            "PermissionRequest",
            Some("agent_needs_input"),
            Some("mcp__servidor__ler-arquivo.v2:x"),
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            e.tool_name.as_deref(),
            Some("mcp__servidor__ler-arquivo.v2:x")
        );
        assert_eq!(e.notification_type.as_deref(), Some("agent_needs_input"));
        let long = "a".repeat(IDENT_MAX_CHARS + 1);
        let e = RemoteEvent::clean("PermissionRequest", None, Some(&long), false, None).unwrap();
        assert_eq!(e.tool_name, None);
    }

    /// Um invisível (ou um `\r`) no cabeçalho escondia o PEM da primeira
    /// redação, e juntar as linhas depois tirava o formato que a segunda
    /// procura.
    #[test]
    fn an_invisible_inside_the_pem_header_does_not_hide_the_body() {
        let line = &"SYNTHETICFAKE".repeat(5)[..64];
        let lines = format!("{line}\n").repeat(6);
        for sneak in ['\u{200B}', '\r', '\u{2060}'] {
            let raw =
                format!("-----BEGIN PRIVATE{sneak} KEY-----\n{lines}-----END PRIVATE KEY-----\n");
            let out = clean_summary(&raw).unwrap_or_default();
            assert!(!out.contains("SYNTHETICFAKE"), "{sneak:?}: {out}");
        }
        // Branco Unicode no lugar do espaço do cabeçalho.
        for space in ['\u{00A0}', '\u{2007}', '\u{202F}', '\u{205F}'] {
            let raw = format!(
                "-----BEGIN PRIVATE{space}KEY-----\n{lines}-----END PRIVATE{space}KEY-----\n"
            );
            let out = clean_summary(&raw).unwrap_or_default();
            assert!(!out.contains("SYNTHETICFAKE"), "{space:?}: {out}");
        }
    }

    /// Subagente em background: o `PostToolUse(Task)` do pai chega logo
    /// depois do `SubagentStart`, e o `Stop` do pai segue segurado até o
    /// `SubagentStop`.
    #[test]
    fn a_background_subagent_holds_the_parents_stop_until_it_ends() {
        let task = |name: &str| with(name, |e| e.tool_name = Some("Task".into()));
        let sub_start = with("SubagentStart", |e| e.subagent = true);
        let sub_stop = with("SubagentStop", |e| e.subagent = true);
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (st, notices) = run(&[
            ev("UserPromptSubmit"),
            task("PreToolUse"),
            sub_start.clone(),
            task("PostToolUse"),
            stop.clone(),
        ]);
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
        assert!(matches!(notice, Some(Notice::TurnEnded { .. })));
        // Um `SubagentStop` perdido: o próximo prompt zera o contador.
        let (st, _) = run(&[
            ev("UserPromptSubmit"),
            sub_start,
            ev("UserPromptSubmit"),
            stop,
        ]);
        assert!(matches!(st.unwrap().status, SessionStatus::Idle { .. }));
    }

    #[test]
    fn a_replayed_subagent_start_does_not_count() {
        let sub_start = with("SubagentStart", |e| e.subagent = true);
        let (st, _) = step(None, &sub_start, true);
        let (st, _) = step(st.as_ref(), &sub_start, true);
        let st = st.unwrap();
        assert_eq!(st.subagents, 0);
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (st, notice) = step(Some(&st), &stop, false);
        assert!(matches!(st.unwrap().status, SessionStatus::Idle { .. }));
        assert!(notice.is_some());
    }

    /// Depois de uma queda, o `SubagentStop` (ou o `Stop` do pai) que o app
    /// perdeu chega só como replay: a aba sai de "subagentes", sem aviso.
    #[test]
    fn a_replay_after_a_drop_releases_a_held_stop() {
        let sub_start = with("SubagentStart", |e| e.subagent = true);
        let sub_stop = with("SubagentStop", |e| e.subagent = true);
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (held, _) = run(&[ev("UserPromptSubmit"), sub_start, stop.clone()]);
        let held = held.unwrap();
        assert!(held.subagents_working);
        for last in [sub_stop, stop] {
            let (st, notice) = step(Some(&held), &last, true);
            let st = st.unwrap();
            assert_eq!(
                st.status,
                SessionStatus::Idle {
                    summary: Some("feito".into())
                },
                "{last:?}"
            );
            assert!(!st.subagents_working);
            assert_eq!(notice, None, "o replay não avisa fim de turno");
        }
    }

    /// Com 2 subagentes, o replay de uma ferramenta de subagente depois da
    /// queda não zera o contador: o primeiro `SubagentStop` ao vivo não dá
    /// "terminou", e o segundo solta a aba.
    #[test]
    fn a_replay_keeps_the_count_of_two_subagents() {
        let sub_start = with("SubagentStart", |e| e.subagent = true);
        let sub_stop = with("SubagentStop", |e| e.subagent = true);
        let sub_tool = with("PreToolUse", |e| {
            e.subagent = true;
            e.tool_name = Some("Read".into());
        });
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (st, _) = run(&[ev("UserPromptSubmit"), sub_start.clone(), sub_start, stop]);
        let (st, _) = step(st.as_ref(), &sub_tool, true);
        assert_eq!(st.as_ref().unwrap().subagents, 2);
        let (st, notice) = step(st.as_ref(), &sub_stop, false);
        assert_eq!(notice, None, "o primeiro SubagentStop não termina o turno");
        assert_eq!(st.as_ref().unwrap().status, SessionStatus::Running);
        let (st, notice) = step(st.as_ref(), &sub_stop, false);
        assert!(matches!(notice, Some(Notice::TurnEnded { .. })));
        assert_eq!(
            st.unwrap().status,
            SessionStatus::Idle {
                summary: Some("feito".into())
            }
        );
    }

    /// Escolha 4 do bloco 9: o fim do turno fica "concluído" até o dono ver
    /// a aba (o `mark_seen` limpa) e some quando o agente volta a trabalhar.
    #[test]
    fn the_end_of_a_turn_stays_unseen_until_work_resumes() {
        let stop = with("Stop", |e| e.summary = Some("feito".into()));
        let (st, _) = run(&[ev("UserPromptSubmit"), stop.clone()]);
        let st = st.unwrap();
        assert!(st.unseen);
        let (st, _) = step(Some(&st), &ev("Notification"), false);
        assert!(st.unwrap().unseen, "evento que não muda o estado não apaga");
        let (st, _) = run(&[stop, ev("UserPromptSubmit")]);
        assert!(!st.unwrap().unseen);
        let failed = with("StopFailure", |e| e.summary = Some("rate_limit".into()));
        let (st, _) = run(&[ev("UserPromptSubmit"), failed]);
        assert!(st.unwrap().unseen);
    }

    #[test]
    fn a_long_summary_is_cut_after_redaction() {
        let out = clean_summary(&"palavra ".repeat(100)).unwrap();
        assert_eq!(out.chars().count(), SUMMARY_MAX_CHARS);
        assert!(out.ends_with('…'));
    }
}
