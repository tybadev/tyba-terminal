use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::agent::notify;
use crate::agent::prompt_queue::{self, Signal as QueueSignal};

use crate::agent::claude_settings::claude_settings_are_broad;
use crate::agent::hooks_settings::{claude_session_settings, hook_command};
use crate::agent::hooks_settings::{observer_hook_command, observer_session_settings};
use crate::agent::subagents::SharedSubagents;
use crate::agent::turn::{OpenTurn, TurnEnding, TurnOutcome};
use crate::agent::usage::{AgentAlert, AgentUsage, EVENT_AGENT_ALERT, STATUSLINE_HOOK_EVENT};
use crate::agent::{AgentRunner, ClaudeCodeRunner, CodexRunner, HookSetup, OpencodeRunner};
use crate::approvals::hybrid::{plan_pre_tool_use, HybridDecision, PreToolUsePlan};
use crate::approvals::tool_action::{normalize_tool_use, ToolAction};
use crate::approvals::{now_ms, ApprovalAsk, Decision, RiskLevel, SharedApprovals};
use crate::hook_ipc::{HookAction, HookEvent, HookServer};
use crate::pty::SharedPtyPool;
use crate::sandbox::SandboxSpec;
use crate::session::store::{ApprovalHistoryEntry, Store};
use crate::session::{
    AgentRunnerKind, AwaitingReason, CreateSessionOpts, Session, SessionId, SessionKind,
    SessionStatus, SharedSessionManager,
};
use crate::status::agent_events::{
    native_prompt_status, note_for_event, signal_for, status_for, status_on_idle_prompt,
    status_on_interrupt, status_on_needs_input, status_on_session_end, status_on_stop_failure,
    AgentSignal, INTERRUPTED_SUMMARY,
};

pub const EVENT_AGENT_READY: &str = "agent://ready";
const HOOK_SETTINGS_FILE: &str = "hooks.json";
const HOOK_SOCKET_FILE: &str = "hook.sock";
const MAX_SOCKET_PATH: usize = 100;

#[derive(Clone, serde::Serialize)]
struct AgentReadyPayload {
    session_id: SessionId,
}

#[derive(Default)]
pub struct HookServerRegistry {
    servers: Mutex<HashMap<SessionId, HookServer>>,
}

impl HookServerRegistry {
    /// Review round 1 (correção/contrato), achado BLOQUEANTE: `if let Some(old)
    /// = self.servers.lock()...insert(...) { old.shutdown() }` estende o
    /// tempo de vida do `MutexGuard` temporário até o FIM do `if let` — o
    /// `shutdown()` (que faz `join()` bloqueante na accept-thread antiga)
    /// corre com o Mutex de `servers` AINDA TRANCADO. Se esse `join()`
    /// travar (travava: o `stop()` de `hook_ipc/server.rs` acordava a
    /// accept-loop antiga por um `connect` no path, que só chegava nela se
    /// o path ainda fosse DELA; hoje o aviso não passa pelo path), todo o
    /// resto do registry — `insert`/`shutdown` de QUALQUER outra sessão —
    /// trava atrás do mesmo Mutex, para sempre. Solta o guard ANTES de
    /// chamar `shutdown()`: mesmo que o `join()` demore ou trave, o Mutex
    /// segue destravado para o resto do app.
    pub fn insert(&self, id: SessionId, server: HookServer) {
        let old = self
            .servers
            .lock()
            .expect("hook servers lock")
            .insert(id, server);
        if let Some(old) = old {
            old.shutdown();
        }
    }

    pub fn shutdown(&self, id: SessionId) {
        let removed = self.servers.lock().expect("hook servers lock").remove(&id);
        if let Some(server) = removed {
            server.shutdown();
        }
    }
}

pub struct AgentSessionCtx {
    pub app: AppHandle,
    pub sessions: SharedSessionManager,
    pub pty_pool: SharedPtyPool,
    pub approvals: SharedApprovals,
    pub store: Arc<Store>,
    pub servers: Arc<HookServerRegistry>,
    pub subagents: SharedSubagents,
}

pub(crate) fn decision_label(decision: Decision) -> &'static str {
    match decision {
        Decision::Approved => "approved",
        Decision::Denied => "denied",
        Decision::ApprovedAlways => "approved_always",
    }
}

pub(crate) fn risk_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::Green => "green",
        RiskLevel::Yellow => "yellow",
        RiskLevel::Red => "red",
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_history(
    store: &Store,
    session_id: SessionId,
    command: String,
    cwd: Option<String>,
    risk: RiskLevel,
    decision: &str,
    requested_at_ms: u64,
) {
    let entry = ApprovalHistoryEntry {
        session_id: session_id.to_string(),
        command,
        cwd,
        risk: risk_label(risk).to_string(),
        decision: decision.to_string(),
        requested_at_ms,
        resolved_at_ms: now_ms(),
    };
    let _ = store.insert_approval_history(&entry);
}

struct HandlerCtx {
    app: AppHandle,
    sessions: SharedSessionManager,
    approvals: SharedApprovals,
    store: Arc<Store>,
    subagents: SharedSubagents,
    session_id: SessionId,
    runner_kind: AgentRunnerKind,
    worktree_root: PathBuf,
    /// Raiz do repositório PRINCIPAL (não o worktree): é onde o Claude lê e
    /// grava o `.claude/settings.local.json` do projeto (medido no B0 do fluxo
    /// híbrido). Entra na leitura de regra ampla.
    repo_root: PathBuf,
    /// `HOME` do agente — de onde o Claude dele lê `~/.claude`. Nunca o
    /// `CLAUDE_CONFIG_DIR` do app (denylist de env).
    agent_home: Option<PathBuf>,
    turn_settle: Arc<std::sync::atomic::AtomicU64>,
    /// Último `transcript_path` que já virou id de conversa. Existe para o
    /// handler não reabrir o arquivo a cada `PreToolUse`: o id mora no cabeçalho
    /// e não muda enquanto o transcript for o mesmo.
    seen_transcript: Arc<Mutex<Option<String>>>,
    /// Agente livre (claude digitado num pane): o hook só observa. O
    /// `PreToolUse` nunca vira card nem espera ninguém — ver
    /// [`session_route`].
    observe_only: bool,
    /// Agente de nó do Orbit: onde o fim do turno fica para ele ler.
    turn_tail: Option<SharedTurnTail>,
    /// Nó de agente do Orbit: quem atende o `OrbitTool` que o
    /// `tyba _orbit-mcp` da sessão manda. `None` em toda outra sessão.
    orbit_tools: Option<crate::orbit::orchestrator::ToolHandler>,
}

/// A janela de layout em foco, se alguma. Item 21 (janela separada): toda
/// janela conta, não só a `main` — o aviso de uma sessão vista na Janela 2
/// em foco também se cala.
fn focused_layout_window(app: &AppHandle) -> Option<String> {
    app.webview_windows()
        .into_iter()
        .find(|(label, w)| crate::is_layout_window(label) && w.is_focused().unwrap_or(false))
        .map(|(label, _)| label)
}

/// A sessão que o dono está olhando agora na janela `window`: o painel em
/// foco da sessão que ela mostra.
fn viewed_session(app: &AppHandle, window: &str) -> Option<SessionId> {
    app.try_state::<crate::AppState>()
        .and_then(|state| state.layout.focused_session_in(window))
}

/// O aviso só se cala quando o dono já está vendo a sessão. Com o TYBA em
/// foco noutra sessão (o claude roda em muriki-api, ele olha outro shell), o
/// "terminou" e o "precisa de você" saem igual — é o caso que mais importa.
fn notify_suppressed(window_focused: bool, viewed: Option<SessionId>, id: SessionId) -> bool {
    window_focused && viewed == Some(id)
}

/// Nome do agente nos avisos.
fn agent_display_name(runner: &AgentRunnerKind) -> String {
    match runner {
        AgentRunnerKind::ClaudeCode => "Claude".to_string(),
        AgentRunnerKind::Codex => "Codex".to_string(),
        other => crate::agent::runner_binary(other)
            .unwrap_or("agente")
            .to_string(),
    }
}

/// Projeto e branch da sessão, lidos do cwd do processo do AGENTE no kernel
/// (o claude detectado no pane; sem ele, o processo líder) — nunca do
/// payload do hook.
fn session_place(app: &AppHandle, id: SessionId) -> (Option<String>, Option<String>) {
    let Some(state) = app.try_state::<crate::AppState>() else {
        return (None, None);
    };
    let agent_cwd = state
        .agent_prober
        .detected(id)
        .and_then(|d| crate::repo::process_cwd(d.pid));
    let Some(cwd) = agent_cwd.or_else(|| {
        state
            .pty_pool
            .leader_pid(id)
            .and_then(crate::repo::process_cwd)
    }) else {
        return (None, None);
    };
    place_of(&cwd)
}

/// Projeto e branch de uma pasta. Projeto é o repositório de ORIGEM — num
/// worktree gerenciado, o repo de onde ele saiu, não o slug do worktree;
/// fora de git, a própria pasta. Com HEAD destacado, o sha curto.
pub(crate) fn place_of(cwd: &Path) -> (Option<String>, Option<String>) {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let Some(top) = crate::repo::toplevel(cwd) else {
        return (name(cwd), None);
    };
    let origin = crate::worktree::main_repo_of(&top).unwrap_or_else(|_| top.clone());
    let branch = branch_label(crate::repo::branch(&top), || short_head(&top));
    (name(&origin), branch)
}

/// `rev-parse --abbrev-ref` devolve `HEAD` com HEAD destacado: aí vale o sha.
fn branch_label(
    branch: Option<String>,
    short_sha: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match branch {
        Some(b) if b != "HEAD" => Some(b),
        _ => short_sha(),
    }
}

fn short_head(top: &Path) -> Option<String> {
    let out = crate::worktree::git_in(top)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !sha.is_empty()).then_some(sha)
}

/// Fatia 5: "o Claude está pedindo algo · projeto · branch" — o card dentro
/// do app e o aviso do sistema (mesma política do pedido). Nada aqui aprova:
/// a resposta é no prompt do próprio agente, e o texto não leva nada do
/// payload. Devolve se o aviso do sistema saiu.
pub(crate) fn notify_asking(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    store: &Store,
    runner: &AgentRunnerKind,
    id: SessionId,
) -> bool {
    let (project, branch) = session_place(app, id);
    let body = notify::asking_body(
        &agent_display_name(runner),
        project.as_deref(),
        branch.as_deref(),
    );
    let body = crate::session::redact::redact(&body).into_owned();
    crate::agent::asking::record(
        app,
        crate::agent::asking::Ask {
            session_id: id,
            agent: agent_display_name(runner),
            project: project.clone(),
            branch: branch.clone(),
        },
    );
    notify_native_shown(
        app,
        sessions,
        store,
        notify::NotifyKind::NativePrompt,
        id,
        None,
        &body,
    )
}

/// Claude cru (plugin): o pedido marca a sessão como "pedindo" — o mesmo
/// estado do caminho hospedado —, entra no histórico como a linha deduzida do
/// prompt nativo (`native_approval`) e avisa. O plugin manda o par
/// `PermissionRequest` + `Notification(permission_prompt)` do mesmo prompt:
/// uma linha só no histórico e um aviso só do sistema.
///
/// `summary` é o resumo já redigido que o plugin mandou (`Bash: ls`); sem ele,
/// a ferramenta. O risco fica amarelo: o payload inteiro não atravessa o
/// canal, e o amarelo é o do prompt nativo.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn plugin_asking(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    store: &Store,
    id: SessionId,
    summary: Option<String>,
) {
    // O par `PermissionRequest` + `Notification` do mesmo prompt chega em
    // duas threads: a checagem e a gravação ficam sob o mesmo lock, ou o
    // histórico ganha duas linhas.
    static RECORDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    if sessions
        .get(id)
        .is_some_and(|s| !crate::status::agent_events::is_native_prompt(&s.status))
    {
        // Prompt novo: o "Negar" de um aviso anterior deixa de valer.
        crate::notifications::deny::prompt_opened(id);
        let command = summary.unwrap_or_else(|| "permissão".to_string());
        let key = format!("plugin:{}", uuid::Uuid::new_v4());
        let inferred = store
            .insert_pending_inferred(
                &id.to_string(),
                &command,
                None,
                risk_label(RiskLevel::Yellow),
                &key,
                crate::approvals::now_ms(),
            )
            .ok();
        if let Some(row) = inferred {
            crate::notifications::record(app, |n| {
                n.native_prompt_opened(id, row, RiskLevel::Yellow, &command)
            });
        }
        crate::agent::claude_plugin::mark_plugin_ask(id, inferred.map(|row| (row, key)));
        sessions.set_status(app, id, native_prompt_status(None));
    } else {
        crate::agent::claude_plugin::mark_plugin_ask_kept(id);
    }
    drop(guard);
    crate::agent::claude_plugin::with_ask_slot(id, std::time::Instant::now(), || {
        notify_asking(app, sessions, store, &AgentRunnerKind::ClaudeCode, id)
    });
}

/// Claude cru (plugin): o pedido fechou — o claude voltou a trabalhar (tela),
/// o turno acabou (`Stop`) ou a sessão recomeçou. O plugin não tem sinal de
/// aprovação nem de negativa (o claude que negou segue trabalhando no turno
/// seguinte), então o pedido fecha SEM veredito: nunca conta como aprovado.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn plugin_ask_settled(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    store: &Store,
    id: SessionId,
) {
    let Some(inferred) = crate::agent::claude_plugin::take_plugin_ask(id) else {
        return;
    };
    sessions.leave_native_prompt(app, id);
    if let Some((row, key)) = inferred {
        if settle_plugin_inferred(store, id, &key) {
            crate::notifications::record(app, |n| n.native_prompt_settled(row));
        }
    }
}

/// O veredito que o pedido do plugin grava no histórico ao fechar.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) const PLUGIN_SETTLED_DECISION: &str = "unknown";

/// Fecha a linha deduzida do pedido do plugin sem veredito. `true` se fechou.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn settle_plugin_inferred(store: &Store, id: SessionId, key: &str) -> bool {
    store
        .resolve_inferred_by_call_key(
            &id.to_string(),
            key,
            PLUGIN_SETTLED_DECISION,
            crate::approvals::now_ms(),
        )
        .is_ok_and(|row| row.is_some())
}

/// O aviso do sistema, com a política já resolvida.
///
/// `pub(crate)` porque o palpite de tela também sai por aqui: são fontes
/// diferentes com a mesma saída, e duplicar isto significaria duplicar o
/// silêncio-com-janela-em-foco, a redação e a leitura de preferência — três
/// lugares para uma delas envelhecer sozinha.
pub(crate) fn notify_native(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    store: &Store,
    kind: notify::NotifyKind,
    id: SessionId,
    body: &str,
) {
    notify_native_shown(app, sessions, store, kind, id, None, body);
}

/// [`notify_native`], dizendo se o aviso saiu de fato.
pub(crate) fn notify_native_shown(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    store: &Store,
    kind: notify::NotifyKind,
    id: SessionId,
    // Título no lugar do nome da sessão (o prompt do fim de turno). Já vem
    // redigido; só existe aqui, no aviso.
    headline: Option<&str>,
    body: &str,
) -> bool {
    let window = focused_layout_window(app);
    let focused = window.is_some();
    let viewed = window.as_deref().and_then(|w| viewed_session(app, w));
    // Fechado e guardado para o "Desfazer": parado, não precisa de ninguém.
    if crate::parked::holds(id) {
        return false;
    }
    if notify_suppressed(focused, viewed, id) {
        eprintln!("[tyba] aviso {kind:?} de {id} calado: a sessão está na tela");
        return false;
    }
    // Preferência ilegível não silencia o aviso: `ok().flatten()` cai em `None`,
    // que é "nunca escolhi", que é o default ligado. Perder o aviso de um agente
    // bloqueado por causa de um erro de leitura seria o dano maior.
    let enabled_raw = store.get_setting(kind.enabled_key()).ok().flatten();
    let sound_raw = store.get_setting(kind.sound_key()).ok().flatten();
    let policy = notify::resolve(kind, enabled_raw.as_deref(), sound_raw.as_deref());
    if !policy.enabled {
        eprintln!("[tyba] aviso {kind:?} de {id} desligado nas preferências");
        return false;
    }
    let title = match headline {
        Some(headline) => crate::session::redact::redact(headline).into_owned(),
        None => {
            let title = sessions
                .get(id)
                .map(|s| s.title)
                .unwrap_or_else(|| "sessão de agente".into());
            format!("Tyba — {title}")
        }
    };
    let body = crate::session::redact::redact(body);
    // O prompt nativo ganha o botão "Negar" (só macOS, ver
    // `notifications::deny_macos`); sem como, sai pelo plugin, sem botão.
    #[cfg(target_os = "macos")]
    let with_deny = (kind == notify::NotifyKind::NativePrompt)
        .then(|| crate::notifications::deny_macos::post(&title, &body, policy.sound.as_deref(), id))
        .flatten();
    #[cfg(not(target_os = "macos"))]
    let with_deny: Option<Result<(), String>> = None;
    // Fora do macOS `with_deny` é sempre `None`: o plugin é o único caminho.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unnecessary_literal_unwrap))]
    let shown = with_deny.unwrap_or_else(|| {
        let mut builder = app
            .notification()
            .builder()
            .title(title)
            .body(body.as_ref());
        if let Some(sound) = policy.sound {
            builder = builder.sound(sound);
        }
        builder.show().map_err(|e| e.to_string())
    });
    match shown {
        Ok(()) => {
            if !focused {
                notify::click_target().shown(id, std::time::Instant::now());
            }
            eprintln!(
                "[tyba] aviso {kind:?} de {id} enviado (janela em foco: {focused}, na tela: {viewed:?})"
            );
            true
        }
        Err(e) => {
            eprintln!("[tyba] aviso {kind:?} de {id} falhou: {e}");
            false
        }
    }
}

fn notify_awaiting_input(ctx: &HandlerCtx, body: &str) {
    notify_native(
        &ctx.app,
        &ctx.sessions,
        &ctx.store,
        notify::NotifyKind::Request,
        ctx.session_id,
        body,
    );
}

const TURN_END_SETTLE_MS: u64 = 2000;
const TURN_SUMMARY_MAX_CHARS: usize = 140;

/// A fala final do turno, e se ela é autoritativa.
///
/// `last_assistant_message` vem do payload do hook (Codex) e é a fala definitiva
/// do turno — não precisa de settle. O tail do transcript é melhor-esforço: o
/// agente pode não ter flushado a última mensagem quando o `Stop` dispara.
struct TurnSummary {
    text: Option<String>,
    settled: bool,
}

fn turn_summary(event: &HookEvent) -> TurnSummary {
    let inline = event
        .raw
        .get("last_assistant_message")
        .and_then(|m| m.as_str())
        .and_then(|m| crate::status::transcript::clean_summary(m, TURN_SUMMARY_MAX_CHARS));
    if inline.is_some() {
        return TurnSummary {
            text: inline,
            settled: true,
        };
    }
    let text = event
        .raw
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .and_then(|path| {
            crate::status::transcript::last_assistant_text(
                std::path::Path::new(path),
                TURN_SUMMARY_MAX_CHARS,
            )
        });
    TurnSummary {
        text,
        settled: false,
    }
}

/// Teto do prompt no título do aviso de fim de turno.
const TURN_PROMPT_MAX_CHARS: usize = 80;

/// O fim de turno depois do settle. `summary` vai para o status (e dali para
/// o SQLite); `prompt` é só o título do aviso do SO, em memória — nunca entra
/// em status nem em registro gravado.
pub(crate) struct TurnEnd {
    pub summary: Option<String>,
    /// O settle achou uma fala diferente da que o status tinha.
    pub refreshed: bool,
    pub prompt: Option<String>,
}

/// Sem efeito colateral, para ser testável. O transcript já sai redigido
/// antes do corte (`status::transcript`).
pub(crate) fn turn_end(
    transcript: Option<&std::path::Path>,
    settle: bool,
    summary: Option<&str>,
) -> TurnEnd {
    let fresh = transcript.filter(|_| settle).and_then(|path| {
        crate::status::transcript::last_assistant_text(path, TURN_SUMMARY_MAX_CHARS)
    });
    let prompt = transcript
        .and_then(|path| crate::status::transcript::last_user_prompt(path, TURN_PROMPT_MAX_CHARS));
    match fresh {
        Some(fresh) => TurnEnd {
            refreshed: summary != Some(fresh.as_str()),
            summary: Some(fresh),
            prompt,
        },
        None => TurnEnd {
            summary: summary.map(str::to_string),
            refreshed: false,
            prompt,
        },
    }
}

/// Folga entre o fim do turno (carimbado em `close_turn`) e o `Stop` visto
/// pelo aviso: os dois saem do mesmo handler, com milissegundos de distância.
/// Curta de propósito: o resumo do turno anterior terminou pelo menos um
/// turno inteiro antes deste `Stop`, e nenhum turno de agente dura menos.
const NOTICE_TURN_SLACK_MS: u64 = 250;

/// O corpo do aviso de fim de turno com a linha de números embaixo (quadro
/// T4 de ResumoDoTurno). Só entra o resumo DESTE turno: um que terminou antes
/// do `Stop` é do turno anterior, e o deste ainda não ficou pronto — o aviso
/// sai sem números em vez de esperar.
pub(crate) fn notice_body(
    body: &str,
    last_turn: Option<&crate::agent::turn::TurnDigest>,
    stop_at_ms: u64,
) -> String {
    match last_turn.filter(|d| d.ended_at_ms + NOTICE_TURN_SLACK_MS >= stop_at_ms) {
        Some(digest) => format!("{body}\n{}", digest.notice_line()),
        None => body.to_string(),
    }
}

fn notify_turn_ended(ctx: &HandlerCtx, transcript_path: Option<String>, needs_settle: bool) {
    use std::sync::atomic::Ordering;

    let stop_at_ms = now_ms();

    let generation = ctx.turn_settle.fetch_add(1, Ordering::SeqCst) + 1;
    let app = ctx.app.clone();
    let sessions = ctx.sessions.clone();
    let turn_settle = ctx.turn_settle.clone();
    let store = ctx.store.clone();
    let id = ctx.session_id;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(TURN_END_SETTLE_MS));
        if turn_settle.load(Ordering::SeqCst) != generation {
            eprintln!("[tyba] fim de turno de {id} sem aviso: turno novo começou");
            return;
        }
        let Some(session) = sessions.get(id) else {
            return;
        };
        let SessionStatus::Idle { summary } = &session.status else {
            eprintln!(
                "[tyba] fim de turno de {id} sem aviso: status {:?}",
                session.status
            );
            return;
        };
        let end = turn_end(
            transcript_path.as_deref().map(std::path::Path::new),
            needs_settle,
            summary.as_deref(),
        );
        if end.refreshed {
            sessions.set_status(
                &app,
                id,
                SessionStatus::Idle {
                    summary: end.summary.clone(),
                },
            );
        }
        let body = end
            .summary
            .unwrap_or_else(|| "Terminou o que tinha pra rodar".into());
        let last_turn = sessions.get(id).and_then(|s| s.last_turn);
        let body = notice_body(&body, last_turn.as_ref(), stop_at_ms);
        notify_native_shown(
            &app,
            &sessions,
            &store,
            notify::NotifyKind::Done,
            id,
            end.prompt.as_deref(),
            &body,
        );
    });
}

/// Folga para o último `statusLine` do turno chegar: o Claude o dispara
/// depois da mensagem final, junto com o `Stop`. O resumo sai antes, sem
/// esperar, e custo e tokens são acertados depois dela.
const TURN_USAGE_SETTLE_MS: u64 = 1000;

/// `UserPromptSubmit` do fio principal: o turno começou. Só registra e
/// dispara o snapshot em outra thread — nada aqui segura o hook. Nó do Orbit
/// fica de fora: ele já tem o resumo dele.
///
/// Um turno ainda aberto fecha aqui como interrompido: Esc e negar o prompt
/// nativo do Claude não mandam hook nenhum, então o fim desse turno só
/// aparece agora — e é medido agora, no prompt seguinte, não na hora em que
/// o usuário interrompeu.
fn begin_turn(ctx: &HandlerCtx, event: &HookEvent) {
    let Some(session) = ctx.sessions.get(ctx.session_id) else {
        return;
    };
    if session.owner == crate::session::SessionOwner::Orbit {
        return;
    }
    let words = crate::agent::handoff::LastWords::on_prompt(
        ctx.runner_kind.clone(),
        ctx.worktree_root.clone(),
        &event.raw,
    );
    ctx.sessions
        .update_last_words(ctx.session_id, |w| *w = Some(words));
    let prompt = event
        .raw
        .get("prompt")
        .and_then(|p| p.as_str())
        .and_then(|p| crate::status::transcript::clean_summary(p, TURN_PROMPT_MAX_CHARS));
    let now = now_ms();
    let displaced = ctx.sessions.turns.begin(
        ctx.session_id,
        ctx.worktree_root.clone(),
        crate::agent::turn::SNAPSHOT_MAX,
        now,
        prompt,
        session.agent_usage,
    );
    if let Some(open) = displaced {
        // `Stop` visto e segurado (subagente, pendência): o orquestrador
        // terminou, e terminou naquela hora. Sem `Stop`, foi interrompido.
        let ending = match open.stop_seen_at_ms {
            Some(at) => turn_ending(TurnOutcome::Completed, None, at),
            None => turn_ending(TurnOutcome::Interrupted, None, now),
        };
        finish_turn(&ctx.app, &ctx.sessions, ctx.session_id, open, ending);
    }
    ctx.sessions.set_turn_open(&ctx.app, ctx.session_id);
}

fn turn_ending(outcome: TurnOutcome, failure: Option<String>, ended_at_ms: u64) -> TurnEnding {
    TurnEnding {
        outcome,
        failure,
        ended_at_ms,
    }
}

/// O turno da sessão acabou. Fecha o que estiver aberto — uma vez só, venha
/// o fim de onde vier. Sem turno aberto não há resumo.
pub(crate) fn close_turn(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    id: SessionId,
    outcome: TurnOutcome,
    failure: Option<String>,
) {
    if let Some(open) = sessions.turns.end(id) {
        let ending = turn_ending(outcome, failure, now_ms());
        finish_turn(app, sessions, id, open, ending);
    }
}

/// O último subagente terminou e a sessão desceu a `Idle`: fecha o turno
/// cujo `Stop` tinha ficado segurado. Só esse — um turno que acabou de abrir
/// (o prompt novo chegou antes) não é daqui para fechar.
pub(crate) fn close_stopped_turn(app: &AppHandle, sessions: &SharedSessionManager, id: SessionId) {
    if let Some(open) = sessions.turns.end_if_stopped(id) {
        let ending = turn_ending(TurnOutcome::Completed, None, now_ms());
        finish_turn(app, sessions, id, open, ending);
    }
}

/// Fora da thread do hook: tira o snapshot do fim ANTES de qualquer espera
/// (o fim do turno é agora; a fila de prompts já pode ter mandado o próximo),
/// compara com o do prompt e grava o resumo na sessão. Depois da folga do
/// `statusLine`, acerta custo e tokens com um segundo aviso.
fn finish_turn(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    id: SessionId,
    open: OpenTurn,
    ending: TurnEnding,
) {
    use crate::agent::turn;

    let app = app.clone();
    let sessions = sessions.clone();
    std::thread::spawn(move || {
        let end = turn::snapshot(&open.dir, &open.scratch, open.bound);
        let start = open.into_start();
        let usage = |sessions: &SharedSessionManager| sessions.get(id).and_then(|s| s.agent_usage);
        let digest = turn::digest(
            &start,
            &end,
            &ending,
            usage(&sessions).as_ref(),
            turn::DIFF_MAX,
        );
        sessions
            .turns
            .keep_trees(id, start.seq, turn::trees(&start, &end));
        sessions.set_last_turn(&app, id, digest.clone());
        crate::notifications::record(&app, |n| n.turn_ended(id, &digest));
        std::thread::sleep(std::time::Duration::from_millis(TURN_USAGE_SETTLE_MS));
        let settled = digest
            .clone()
            .with_usage(start.usage.as_ref(), usage(&sessions).as_ref());
        if settled != digest {
            crate::notifications::record(&app, |n| n.turn_ended(id, &settled));
            sessions.set_last_turn(&app, id, settled);
        }
    });
}

/// Regra ampla nas configurações do Claude que esta sessão carrega. Sem
/// `HOME` conhecido não dá para ler o escopo do usuário: responde "amplo",
/// que só custa uma pergunta a mais — nunca um amarelo calado.
fn claude_settings_broad(ctx: &HandlerCtx) -> bool {
    match &ctx.agent_home {
        Some(home) => claude_settings_are_broad(home, &ctx.worktree_root, &ctx.repo_root),
        None => true,
    }
}

fn on_pre_tool_use(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let tool = event.tool_name.as_deref().unwrap_or("");
    let input = event.tool_input.as_ref();
    let PreToolUsePlan {
        normalized,
        risk,
        reason,
        refused_by_core,
        decision,
    } = plan_pre_tool_use(&ctx.runner_kind, tool, input, &ctx.worktree_root, || {
        claude_settings_broad(ctx)
    });
    let subagent_spawn = if let ToolAction::Subagent {
        agent_type,
        description,
    } = &normalized.action
    {
        ctx.subagents.on_spawn_requested_by(
            &ctx.app,
            ctx.session_id,
            agent_type.clone(),
            description.clone(),
            event.agent_id.clone(),
        );
        Some((agent_type.clone(), description.clone()))
    } else {
        None
    };
    // Três textos da mesma chamada (ver `NormalizedToolUse`): o exibido vai ao
    // pedido e ao histórico; a chave, à allowlist da sessão; o resumo, à dica
    // de status e à notificação do SO. A recusa já leu o inteiro no plano.
    let command = normalized.display_text();
    let allowlist_key = normalized.allowlist_key();
    let summary = normalized.summary();
    let cwd = event.cwd.clone();
    // O que o subagente está fazendo agora, para a linha dele no painel.
    // Antes da decisão: um pedido de aprovação também é "o que ele faz".
    if let Some(agent_id) = event.agent_id.as_deref() {
        ctx.subagents.on_tool_use(
            &ctx.app,
            ctx.session_id,
            agent_id,
            crate::agent::subagents::tool_activity(tool, input, &normalized.description),
        );
    }

    match decision {
        HybridDecision::Allow => {
            record_history(
                &ctx.store,
                ctx.session_id,
                command,
                cwd,
                risk,
                "auto_allowed",
                now_ms(),
            );
            HookAction::Allow { reason: None }
        }
        // Amarelo do Claude: quem pergunta é o Claude. Sem pedido, sem toast,
        // sem linha de histórico aqui (R1, R2 do fluxo híbrido).
        HybridDecision::Pass => HookAction::Pass,
        HybridDecision::Ask(reason) => HookAction::Ask { reason },
        HybridDecision::Gate => {
            if risk != RiskLevel::Red
                && ctx
                    .approvals
                    .is_session_allowed(ctx.session_id, &allowlist_key)
            {
                record_history(
                    &ctx.store,
                    ctx.session_id,
                    command,
                    cwd,
                    risk,
                    "session_allowed",
                    now_ms(),
                );
                return HookAction::Allow { reason: None };
            }
            ctx.sessions.set_status(
                &ctx.app,
                ctx.session_id,
                SessionStatus::AwaitingInput {
                    hint: Some(summary.clone()),
                    reason: AwaitingReason::Approval,
                },
            );
            notify_awaiting_input(ctx, &format!("Aprovação pendente: {summary}"));
            let outcome = ctx.approvals.request_blocking(
                &ctx.app,
                ctx.session_id,
                ApprovalAsk {
                    command: command.clone(),
                    allowlist_key,
                    cwd: cwd.clone(),
                    context: None,
                    risk,
                    risk_reason: reason,
                    refused_by_core,
                },
                event
                    .agent_id
                    .as_deref()
                    .map(crate::agent::subagents::strip_agent_prefix),
            );
            ctx.sessions
                .set_status(&ctx.app, ctx.session_id, SessionStatus::Running);
            // O `AwaitingInput` da aprovação apagou o "subagentes trabalhando";
            // se quem pediu foi um subagente com o turno do orquestrador
            // encerrado, a sessão continua segura só por eles.
            if label_held_after_running(
                event.agent_id.is_some(),
                ctx.subagents.orchestrator_idle(ctx.session_id),
            ) {
                mark_held_by_subagents(ctx);
            }
            match outcome {
                Ok((_request, resolution)) => {
                    if resolution.decision.is_approval() {
                        HookAction::Allow { reason: None }
                    } else {
                        deny_subagent_spawn(ctx, &subagent_spawn);
                        HookAction::Deny {
                            reason: resolution
                                .feedback
                                .unwrap_or_else(|| "negado no Tyba".into()),
                        }
                    }
                }
                Err(reason) => {
                    record_history(
                        &ctx.store,
                        ctx.session_id,
                        command,
                        cwd,
                        risk,
                        "refused",
                        now_ms(),
                    );
                    deny_subagent_spawn(ctx, &subagent_spawn);
                    HookAction::Deny { reason }
                }
            }
        }
    }
}

fn deny_subagent_spawn(ctx: &HandlerCtx, spawn: &Option<(Option<String>, Option<String>)>) {
    if let Some((agent_type, description)) = spawn {
        ctx.subagents.on_spawn_denied(
            &ctx.app,
            ctx.session_id,
            agent_type.clone(),
            description.clone(),
        );
    }
}

/// Guarda o id da conversa nativa que o agente acabou de reportar.
///
/// É a única janela em que o TYBA aprende esse id: quem o escreve é a CLI, no
/// transcript/rollout dela, e o caminho desse arquivo chega aqui pelo payload do
/// hook. Sem isto, uma sessão de agente que morre com o app não tem como ser
/// retomada — o histórico existe no disco, mas ninguém sabe qual conversa é.
/// Teto do `cwd` do payload gravado com a conversa: o `PATH_MAX` comum. Acima
/// disso não é pasta de verdade, e o payload não escolhe o tamanho do que vai
/// para o SQLite.
const MAX_CONVERSATION_CWD: usize = 4096;

fn capture_conversation_id(ctx: &HandlerCtx, event: &HookEvent) {
    let path = event
        .raw
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .unwrap_or_default();
    if ctx
        .seen_transcript
        .lock()
        .expect("seen transcript lock")
        .as_deref()
        == Some(path)
    {
        return;
    }
    let found = crate::agent::conversation::from_hook_payload(&event.raw);
    // Payload sem transcript e sem id não marca nada como lido: não houve o que
    // ler, e o próximo evento ainda pode trazer a fonte.
    if found.is_some() || !path.is_empty() {
        *ctx.seen_transcript.lock().expect("seen transcript lock") = Some(path.to_string());
    }
    if let Some(id) = found {
        // A pasta da conversa, para o restart poder retomá-la de onde ela
        // rodava. Dado do payload: só vira `cd` depois de validado
        // (`agent::claude_resume_dir`).
        let cwd = event
            .raw
            .get("cwd")
            .and_then(|c| c.as_str())
            .filter(|c| c.len() <= MAX_CONVERSATION_CWD)
            .map(Path::new)
            .filter(|c| c.is_absolute());
        ctx.sessions
            .set_agent_conversation_id(&ctx.app, ctx.session_id, &id, cwd);
    }
}

/// A pasta em que o fio principal trabalha (`cwd` do payload), para o aviso de
/// conta diferente da pasta. Evento com `agent_id` é de subagente, que pode
/// estar em outra pasta sem o dono ter saído do lugar. Dado do payload: só
/// entra na comparação com as pastas dos perfis, nunca vira `cd`.
fn capture_agent_cwd(ctx: &HandlerCtx, event: &HookEvent) {
    if let Some(cwd) = agent_cwd_of(event) {
        ctx.sessions.set_agent_cwd(&ctx.app, ctx.session_id, cwd);
    }
}

/// A pasta de [`capture_agent_cwd`], se for absoluta e puder ser tocada:
/// share de rede e ponto de montagem que pode pendurar saem aqui, só pelo
/// texto, antes de qualquer syscall (o core vai canonicalizá-la).
fn agent_cwd_of(event: &HookEvent) -> Option<&Path> {
    if event.agent_id.is_some() || event.hook_event_name == "SessionEnd" {
        return None;
    }
    event
        .cwd
        .as_deref()
        .filter(|c| c.len() <= MAX_CONVERSATION_CWD)
        .map(Path::new)
        .filter(|c| c.is_absolute() && !crate::session::cwd::may_hang_shared_thread(c))
}

/// O modelo que o agente declara no payload (`model`, extensão do Codex
/// presente em todo evento menos `SessionEnd`; vale para qualquer runner que o
/// mande). Só do fio principal: evento com `agent_id` é de subagente, que pode
/// rodar outro modelo.
fn capture_model(ctx: &HandlerCtx, event: &HookEvent) {
    if let Some(model) = model_of(event) {
        ctx.sessions
            .set_agent_model(&ctx.app, ctx.session_id, model);
    }
}

fn model_of(event: &HookEvent) -> Option<&str> {
    if event.agent_id.is_some() {
        return None;
    }
    event.raw.get("model").and_then(serde_json::Value::as_str)
}

/// Se o `SessionEnd` encerra os subagentes da sessão. `reason: "clear"` não
/// encerra: o `/clear` troca de conversa com o MESMO processo vivo, e um
/// subagente em background continua rodando — marcá-lo concluído mentiria no
/// painel (M2 do claude-monitor). Ele termina pelo próprio `SubagentStop` ou
/// pelo watcher do transcript. Qualquer outro motivo (saída, logout) encerra.
fn session_end_ends_subagents(raw: &serde_json::Value) -> bool {
    raw.get("reason").and_then(serde_json::Value::as_str) != Some("clear")
}

/// `SubagentStart` com a sessão ociosa: um subagente em background acordado
/// pela própria tarefa volta a trabalhar, e a sessão volta a `Running`. Só
/// sai de `Idle` — prompt aberto, saída e falha continuam mandando.
/// A sessão segue `Running` só por subagente (turno do orquestrador
/// encerrado): a UI troca "em andamento" por "subagentes trabalhando". Prompt
/// aberto (`AwaitingInput`) não ganha a marca — esperar alguém vence.
///
/// Só sessão de agente: num shell (claude hospedado) o que a UI mostra é o
/// palpite de tela, e a marca ali vem do `ObservedHold`, que olha a mesma
/// tela — duas fontes escrevendo o campo brigariam a cada poll.
fn mark_held_by_subagents(ctx: &HandlerCtx) {
    let held = ctx.sessions.get(ctx.session_id).is_some_and(|s| {
        held_by_subagents(
            matches!(s.kind, SessionKind::Agent { .. }),
            &s.status,
            ctx.subagents.has_active(ctx.session_id),
        )
    });
    if held {
        ctx.sessions
            .set_subagents_working(&ctx.app, ctx.session_id, true);
    }
}

/// A marca exige subagente ativo de fato: numa corrida com o watcher o último
/// pode ter fechado entre o sinal e aqui, e a marca ficaria sem ninguém.
fn held_by_subagents(is_agent: bool, status: &SessionStatus, has_active: bool) -> bool {
    is_agent && matches!(status, SessionStatus::Running) && has_active
}

/// Depois de voltar a `Running` por evento de subagente (ferramenta, decisão
/// de aprovação), a marca volta se o orquestrador segue com o turno
/// encerrado. Evento do próprio orquestrador nunca a repõe.
/// Ferramenta de subagente (`PreToolUse`/`PostToolUse` com `agent_id`) com o
/// prompt nativo do agente principal aberto: o prompt segue aberto, e o
/// `Running` do irmão apagaria o "pedindo" (e a fila "esperando você" do
/// Orbit). Só o agente principal voltando a trabalhar, o `Stop` ou o
/// `SessionEnd` tiram a sessão dali.
fn subagent_keeps_native_prompt(from_subagent: bool, current: Option<&SessionStatus>) -> bool {
    from_subagent
        && matches!(
            current,
            Some(SessionStatus::AwaitingInput {
                reason: AwaitingReason::NativePrompt,
                ..
            })
        )
}

fn label_held_after_running(from_subagent: bool, orchestrator_idle: bool) -> bool {
    from_subagent && orchestrator_idle
}

fn status_on_subagent_start(current: &SessionStatus, active: bool) -> Option<SessionStatus> {
    (active && matches!(current, SessionStatus::Idle { .. })).then_some(SessionStatus::Running)
}

/// `Stop` com subagente ativo segura a sessão em `Running` — menos quando há
/// um prompt aberto (nativo, aprovação, resposta): esse continua mandando.
fn status_on_held_stop(current: &SessionStatus) -> Option<SessionStatus> {
    (!matches!(current, SessionStatus::AwaitingInput { .. })).then_some(SessionStatus::Running)
}

/// O que um `Stop` do agente principal significa para o turno.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopOutcome {
    /// Fim de turno de verdade: `Idle`, fila e aviso "terminou".
    End,
    /// Pausa: ficou Bash em background (`background_tasks`) ou cron/wakeup
    /// agendado (`session_crons`), e o Claude acorda sozinho. A sessão segue
    /// `Running`; o próximo `Stop` sem pendência fecha o turno.
    Pause,
    /// `stop_hook_active`: o `Stop` de uma continuação forçada por hook. Fecha
    /// o turno (status e fila de sempre), só sem o aviso "terminou" — o mesmo
    /// que o plugin faz.
    EndQuiet,
}

/// Lido do payload do `Stop`. Campo ausente (Claude Code antigo, Codex) conta
/// como lista vazia: o comportamento de antes. Ideia do plugin
/// `claude-code-warp` (MIT).
fn stop_outcome(raw: &serde_json::Value) -> StopOutcome {
    let pending = |key: &str| {
        raw.get(key)
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    };
    if pending("background_tasks") || pending("session_crons") {
        StopOutcome::Pause
    } else if raw.get("stop_hook_active").and_then(|v| v.as_bool()) == Some(true) {
        StopOutcome::EndQuiet
    } else {
        StopOutcome::End
    }
}

/// Para onde um evento de hook vai depois do sinal de status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookRoute {
    /// `on_pre_tool_use`: classificação, decisão híbrida e gate.
    ToolUse,
    /// Agente livre: `on_observed_tool_use` — só o monitor, sem decisão.
    Observe,
    /// O prompt nativo do Claude abriu: marca a sessão, avisa, `ack`.
    NativePrompt,
    OpenUrl,
    /// O `tyba _statusline` mandando o uso da sessão.
    Usage,
    Ack,
}

/// O roteamento, sem efeito colateral.
///
/// `PermissionRequest` do Claude **nunca** vai a `on_pre_tool_use`: lá ele
/// poderia sair `allow`, e responder `allow` a esse evento aprovaria o prompt
/// nativo em nome do usuário (invariante 4 do fluxo híbrido). O do Codex
/// continua no gate — é o protocolo de aprovação dele.
fn hook_route(runner: &AgentRunnerKind, hook_event_name: &str) -> HookRoute {
    match (hook_event_name, runner) {
        ("TybaOpenUrl", _) => HookRoute::OpenUrl,
        (STATUSLINE_HOOK_EVENT, _) => HookRoute::Usage,
        ("PreToolUse", _) => HookRoute::ToolUse,
        ("PermissionRequest", AgentRunnerKind::ClaudeCode) => HookRoute::NativePrompt,
        ("PermissionRequest", _) => HookRoute::ToolUse,
        _ => HookRoute::Ack,
    }
}

/// A rota de um evento numa sessão. No agente livre (`observe_only`), o que
/// iria ao gate vai ao observador: nenhum card, nenhuma espera, nenhuma
/// decisão. O `PermissionRequest` do Claude já é só aviso (`NativePrompt`).
fn session_route(runner: &AgentRunnerKind, hook_event_name: &str, observe_only: bool) -> HookRoute {
    match hook_route(runner, hook_event_name) {
        // Codex livre: o `PermissionRequest` dele vira o mesmo aviso de
        // pedido do Claude; a resposta é no prompt do Codex.
        HookRoute::ToolUse if observe_only && hook_event_name == "PermissionRequest" => {
            HookRoute::NativePrompt
        }
        HookRoute::ToolUse if observe_only => HookRoute::Observe,
        route => route,
    }
}

/// `PreToolUse` do agente livre: alimenta o painel de subagentes (o pedido
/// de subagente e o que cada um está fazendo) e sai sem decisão. O
/// guarda-corpo já foi aplicado no próprio hook (`tyba _hook --observe`), e o
/// cliente ignora esta resposta de qualquer forma.
fn on_observed_tool_use(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let tool = event.tool_name.as_deref().unwrap_or("");
    let input = event.tool_input.as_ref();
    let normalized = normalize_tool_use(&ctx.runner_kind, tool, input);
    if let ToolAction::Subagent {
        agent_type,
        description,
    } = &normalized.action
    {
        ctx.subagents.on_spawn_requested_by(
            &ctx.app,
            ctx.session_id,
            agent_type.clone(),
            description.clone(),
            event.agent_id.clone(),
        );
    }
    if let Some(agent_id) = event.agent_id.as_deref() {
        ctx.subagents.on_tool_use(
            &ctx.app,
            ctx.session_id,
            agent_id,
            crate::agent::subagents::tool_activity(tool, input, &normalized.description),
        );
    }
    HookAction::Pass
}

/// O prompt nativo do Claude está aberto no terminal da sessão.
///
/// O `PermissionRequest` chega ~0,1 s depois do `PreToolUse` da mesma chamada,
/// mas só depois de o Claude receber a resposta daquele — e o handler do
/// `PreToolUse` põe `Running` **antes** de responder. Pela causalidade, este
/// `NativePrompt` é sempre o último a escrever; e o próprio `PermissionRequest`
/// não gera sinal de status (`signal_for` devolve `None`), então nada o
/// sobrescreve com `Running` no mesmo evento. Quem tira daqui: `PostToolUse`,
/// o próximo `PreToolUse`, `UserPromptSubmit` (via sinal) e `SessionEnd`.
fn on_native_prompt(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let summary = normalize_tool_use(
        &ctx.runner_kind,
        event.tool_name.as_deref().unwrap_or(""),
        event.tool_input.as_ref(),
    )
    .summary();
    let hint = (!summary.trim().is_empty()).then_some(summary);
    // Prompt novo: o "Negar" de um aviso anterior deixa de valer.
    crate::notifications::deny::prompt_opened(ctx.session_id);
    ctx.sessions
        .set_status(&ctx.app, ctx.session_id, native_prompt_status(hint));
    notify_asking(
        &ctx.app,
        &ctx.sessions,
        &ctx.store,
        &ctx.runner_kind,
        ctx.session_id,
    );
    HookAction::Ack
}

/// Chave que casa o `PermissionRequest` de uma chamada com o `PostToolUse`
/// dela.
///
/// O `PermissionRequest` não traz `tool_use_id` (medido no B0); os quatro
/// campos que batem entre `PreToolUse`, `PermissionRequest` e `PostToolUse` da
/// mesma chamada são `session_id`, `prompt_id`, `tool_name` e `tool_input`. O
/// `tool_input` entra canônico (chaves de objeto ordenadas, em qualquer
/// profundidade): a ordem em que o Claude serializa não é contrato, e a mesma
/// chamada com as chaves em outra ordem tem de dar a mesma chave. Campo ausente
/// entra como `null` — a chave fica mais fraca, nunca some.
///
/// SHA-256 sobre o array JSON canônico dos quatro: o array já separa os campos
/// sem ambiguidade, e o hash é estável entre versões do Rust (o `DefaultHasher`
/// não é, e a chave vai para o disco).
pub(crate) fn call_key(raw: &serde_json::Value) -> String {
    use sha2::Digest;

    let field = |name: &str| raw.get(name).cloned().unwrap_or(serde_json::Value::Null);
    let tuple = serde_json::Value::Array(vec![
        field("session_id"),
        field("prompt_id"),
        field("tool_name"),
        field("tool_input"),
    ]);
    let mut canonical = String::new();
    write_canonical_json(&tuple, &mut canonical);
    format!("{:x}", sha2::Sha256::digest(canonical.as_bytes()))
}

/// JSON com as chaves de todo objeto em ordem, sem espaço. Não depende da
/// feature `preserve_order` do `serde_json` estar desligada — se um dia alguém
/// a ligar, a chave continua a mesma.
fn write_canonical_json(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical_json(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// O que um evento faz com as linhas deduzidas do prompt nativo (R8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InferredStep {
    /// O prompt nativo abriu: linha pendente.
    Open,
    /// A chamada rodou: a pendente dela vira aprovada.
    Approve,
    /// O turno seguiu sem o `PostToolUse`: toda pendente da sessão vira negada.
    DenyPending,
    None,
}

/// Sem efeito colateral, para ser testável.
///
/// `Open` segue exatamente o roteamento de [`hook_route`]: só o
/// `PermissionRequest` que vai ao prompt nativo abre linha — o do Codex vai ao
/// gate, que grava a própria linha `tyba`.
///
/// `Stop` **não** fecha: negar no prompt nativo não dispara `Stop` (medido no
/// B0), então ele nunca é o sinal de uma negação; e com subagente ou
/// ferramenta em paralelo um `Stop` poderia chegar com o prompt ainda aberto,
/// fechando como negado algo que o usuário ainda vai aprovar. Quem chega depois
/// de toda negação é o `UserPromptSubmit` da próxima mensagem.
fn inferred_step(runner: &AgentRunnerKind, hook_event_name: &str) -> InferredStep {
    // O prompt nativo abriu: o do Claude sempre; o do Codex agora que ele roda
    // livre (o `PermissionRequest` dele é o mesmo aviso, e o histórico também).
    let native = hook_route(runner, hook_event_name) == HookRoute::NativePrompt
        || (runs_free(runner) && hook_event_name == "PermissionRequest");
    if native {
        return InferredStep::Open;
    }
    match hook_event_name {
        // Rodou — com ou sem erro, o usuário aprovou no prompt nativo.
        "PostToolUse" | "PostToolUseFailure" => InferredStep::Approve,
        "PreToolUse" | "UserPromptSubmit" | "SessionEnd" => InferredStep::DenyPending,
        _ => InferredStep::None,
    }
}

/// O que [`record_inferred`] gravou, para o histórico de notificações
/// acompanhar a mesma linha.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InferredOutcome {
    /// Linha pendente nova: `id` em `approval_history`.
    Opened {
        id: i64,
        risk: RiskLevel,
        command: String,
    },
    /// A linha `id` fechou como aprovada.
    Approved {
        id: i64,
    },
    /// Pendentes da sessão fecharam como negadas.
    Denied,
    None,
}

/// Registra no histórico o que o prompt nativo do Claude decidiu, como
/// dedução. Falha de banco não derruba o hook: o histórico é registro, não
/// gate. Sem `HandlerCtx` (que exige `AppHandle`) para ser testável.
fn record_inferred(
    store: &Store,
    runner: &AgentRunnerKind,
    worktree_root: &Path,
    session_id: SessionId,
    event: &HookEvent,
    now: u64,
) -> InferredOutcome {
    let session_id = session_id.to_string();
    match inferred_step(runner, &event.hook_event_name) {
        InferredStep::Open => {
            // Só o texto e o risco; `|| false` porque a decisão híbrida não
            // importa aqui e não vale ler as configurações do Claude à toa.
            let plan = plan_pre_tool_use(
                runner,
                event.tool_name.as_deref().unwrap_or(""),
                event.tool_input.as_ref(),
                worktree_root,
                || false,
            );
            let command = plan.normalized.display_text();
            match store.insert_pending_inferred(
                &session_id,
                &command,
                event.cwd.as_deref(),
                risk_label(plan.risk),
                &call_key(&event.raw),
                now,
            ) {
                Ok(id) => InferredOutcome::Opened {
                    id,
                    risk: plan.risk,
                    command,
                },
                Err(_) => InferredOutcome::None,
            }
        }
        InferredStep::Approve => {
            match store.resolve_inferred_by_call_key(
                &session_id,
                &call_key(&event.raw),
                "approved",
                now,
            ) {
                Ok(Some(id)) => InferredOutcome::Approved { id },
                _ => InferredOutcome::None,
            }
        }
        InferredStep::DenyPending => {
            match store.deny_pending_inferred_for_session(&session_id, now) {
                Ok(n) if n > 0 => InferredOutcome::Denied,
                _ => InferredOutcome::None,
            }
        }
        InferredStep::None => InferredOutcome::None,
    }
}

/// Leva o desfecho da dedução ao histórico de notificações. O amarelo do
/// prompt nativo entra no histórico, mas continua decidido no terminal: aqui
/// só se grava, nunca se responde ao hook.
fn record_inferred_notification(
    n: &crate::notifications::Notifications,
    session_id: SessionId,
    outcome: &InferredOutcome,
) -> bool {
    match outcome {
        InferredOutcome::Opened { id, risk, command } => {
            n.native_prompt_opened(session_id, *id, *risk, command)
        }
        InferredOutcome::Approved { id } => n.native_prompt_approved(*id),
        InferredOutcome::Denied => n.native_prompts_denied(session_id),
        InferredOutcome::None => false,
    }
}

/// Ferramenta do Orbit pedida pelo `tyba _orbit-mcp` da sessão. Não é
/// hook do agente: não passa pelo registro de eventos nem pelo gate. Só a
/// sessão de nó de agente do Orbit tem quem atenda.
fn on_orbit_tool(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let Some(tools) = &ctx.orbit_tools else {
        return HookAction::Deny {
            reason: "as ferramentas do Orbit só existem na sessão de um nó de agente do Orbit"
                .into(),
        };
    };
    orbit_tool_action(tools, event)
}

/// O pedido `OrbitTool` da ponte (`tyba _orbit-mcp`) levado às ferramentas
/// do nó: chamada, cancelamento ou confirmação de entrega.
pub(crate) fn orbit_tool_action(
    tools: &crate::orbit::orchestrator::ToolHandler,
    event: &HookEvent,
) -> HookAction {
    use crate::orbit::orchestrator::ToolRequest;
    let text = |key: &str| event.raw.get(key).and_then(|t| t.as_str());
    let tool = text("tool").unwrap_or_default();
    let args = event
        .raw
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let call_id = text("call_id");
    let request = match (text("control"), call_id) {
        (Some("cancel"), Some(id)) => ToolRequest::Cancel(id),
        (Some("ack"), Some(id)) => ToolRequest::Ack(id),
        (Some(_), _) => {
            return HookAction::Deny {
                reason: "controle do Orbit desconhecido".into(),
            }
        }
        (None, _) => ToolRequest::Call {
            tool,
            args: &args,
            call_id,
        },
    };
    match tools.request(&request) {
        Ok(value) => HookAction::Result { value },
        Err(reason) => HookAction::Deny { reason },
    }
}

fn handle_event(ctx: &HandlerCtx, event: HookEvent) -> HookAction {
    if event.hook_event_name == crate::orbit::mcp::TOOL_EVENT {
        return on_orbit_tool(ctx, &event);
    }
    capture_conversation_id(ctx, &event);
    if let Some(tail) = &ctx.turn_tail {
        note_turn_tail(&mut tail.lock().expect("turn tail lock"), &event);
    }
    // Antes do roteamento: o `PreToolUse` pode ficar bloqueado no gate de um
    // vermelho, e a pendente anterior tem de fechar já, não depois da decisão.
    let outcome = record_inferred(
        &ctx.store,
        &ctx.runner_kind,
        &ctx.worktree_root,
        ctx.session_id,
        &event,
        now_ms(),
    );
    crate::notifications::record(&ctx.app, |n| {
        record_inferred_notification(n, ctx.session_id, &outcome)
    });
    let signal = signal_for(&event.hook_event_name, event.notification_type.as_deref());
    capture_model(ctx, &event);
    capture_agent_cwd(ctx, &event);
    if event.hook_event_name == "UserPromptSubmit" && event.agent_id.is_none() {
        begin_turn(ctx, &event);
    }
    if let Some(note) = note_for_event(signal.as_ref(), event.agent_id.is_some()) {
        ctx.sessions.set_status_note(&ctx.app, ctx.session_id, note);
    }
    match signal {
        Some(AgentSignal::Ready) => {
            let _ = ctx.app.emit(
                EVENT_AGENT_READY,
                AgentReadyPayload {
                    session_id: ctx.session_id,
                },
            );
        }
        Some(AgentSignal::SubagentStarted) => {
            if let Some(agent_id) = event.agent_id.clone() {
                let agent_type = event.agent_type.clone().unwrap_or_default();
                let parent = event
                    .raw
                    .get("transcript_path")
                    .and_then(|p| p.as_str())
                    .map(PathBuf::from);
                let coordination = ctx.subagents.on_subagent_started(
                    &ctx.app,
                    ctx.session_id,
                    agent_id,
                    agent_type,
                    None,
                    parent.as_deref(),
                );
                if let Some(coordination) = coordination {
                    crate::coordinate_subagent_viewer(&ctx.app, ctx.session_id, coordination);
                }
                let active = ctx.subagents.has_active(ctx.session_id);
                if let Some(next) = ctx
                    .sessions
                    .get(ctx.session_id)
                    .and_then(|s| status_on_subagent_start(&s.status, active))
                {
                    ctx.sessions.set_status(&ctx.app, ctx.session_id, next);
                    // Saiu de `Idle` por subagente, não pelo orquestrador.
                    mark_held_by_subagents(ctx);
                }
            }
        }
        Some(AgentSignal::SubagentEnded) => {
            if let Some(agent_id) = event.agent_id.clone() {
                let last_assistant_message = event
                    .raw
                    .get("last_assistant_message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string);
                let idle = ctx.subagents.on_subagent_stopped(
                    &ctx.app,
                    ctx.session_id,
                    agent_id,
                    event.agent_type.clone(),
                    last_assistant_message,
                );
                // Só desce quem estava segurado em `Running`: um prompt
                // nativo aberto nesse meio-tempo continua mandando.
                let held = ctx
                    .sessions
                    .get(ctx.session_id)
                    .is_some_and(|s| matches!(s.status, SessionStatus::Running));
                if let (Some(summary), true) = (idle, held) {
                    ctx.sessions.set_status(
                        &ctx.app,
                        ctx.session_id,
                        SessionStatus::Idle { summary },
                    );
                    prompt_queue::on_signal(&ctx.app, ctx.session_id, QueueSignal::TurnEnded);
                    // O `Stop` que ficou segurado por subagente fecha aqui.
                    close_stopped_turn(&ctx.app, &ctx.sessions, ctx.session_id);
                }
            }
        }
        Some(AgentSignal::TurnFailed) => on_stop_failure(ctx, &event),
        Some(AgentSignal::Ended) => {
            // Antes do status: o `Idle` que o `SessionEnd` causa não é o
            // agente esperando o próximo prompt.
            prompt_queue::on_signal(&ctx.app, ctx.session_id, QueueSignal::AgentEnded);
            // Turno que ficou aberto (Esc não manda hook) e o agente saiu:
            // sem isto `turn_open` ficaria ligado num pane sem agente.
            close_turn(
                &ctx.app,
                &ctx.sessions,
                ctx.session_id,
                TurnOutcome::Interrupted,
                None,
            );
            if session_end_ends_subagents(&event.raw) {
                ctx.subagents.on_session_ended(&ctx.app, ctx.session_id);
            }
            ctx.sessions.clear_agent_cwd(&ctx.app, ctx.session_id);
            // Claude hospedado num shell: o pane continua depois que ele sai,
            // e o painel não pode seguir mostrando o custo de uma conversa
            // que acabou. O `/clear` também zera — o próximo `statusLine`
            // repõe. Sessão de agente guarda o último número até morrer.
            if ctx
                .sessions
                .get(ctx.session_id)
                .is_some_and(|s| matches!(s.kind, SessionKind::Shell))
            {
                ctx.sessions.set_agent_usage(&ctx.app, ctx.session_id, None);
            }
            if let Some(status) = ctx
                .sessions
                .get(ctx.session_id)
                .and_then(|s| status_on_session_end(&s.status))
            {
                ctx.sessions.set_status(&ctx.app, ctx.session_id, status);
            }
        }
        Some(AgentSignal::NeedsInput) => {
            if let Some(next) = ctx
                .sessions
                .get(ctx.session_id)
                .and_then(|s| status_on_needs_input(&s.status))
            {
                ctx.sessions.set_status(&ctx.app, ctx.session_id, next);
                notify_awaiting_input(ctx, "Agente precisa de você");
            }
        }
        Some(AgentSignal::Interrupted) => {
            use std::sync::atomic::Ordering;
            // Sem notificação: quem interrompeu foi o próprio usuário. Mesmo
            // cuidado do `Stop` com subagente vivo — a sessão segue `Running`
            // até o último terminar.
            ctx.turn_settle.fetch_add(1, Ordering::SeqCst);
            prompt_queue::on_signal(&ctx.app, ctx.session_id, QueueSignal::Interrupted);
            let summary = Some(INTERRUPTED_SUMMARY.to_string());
            if ctx
                .subagents
                .on_orchestrator_stop(&ctx.app, ctx.session_id, summary)
            {
                mark_held_by_subagents(ctx);
            } else {
                if let Some(status) = ctx
                    .sessions
                    .get(ctx.session_id)
                    .and_then(|s| status_on_interrupt(&s.status))
                {
                    // Antes do `set_status`: o `running → idle` da interrupção
                    // não é "terminou" no histórico.
                    crate::notifications::record(&ctx.app, |n| n.interrupted(ctx.session_id));
                    ctx.sessions.set_status(&ctx.app, ctx.session_id, status);
                }
            }
            // Fecha já, mesmo com subagente vivo: o sinal é só do Codex.
            close_turn(
                &ctx.app,
                &ctx.sessions,
                ctx.session_id,
                TurnOutcome::Interrupted,
                None,
            );
        }
        Some(signal) => {
            use std::sync::atomic::Ordering;
            match status_for(&signal) {
                Some(SessionStatus::Running) => {
                    // Ferramenta de subagente (`agent_id` no payload) não é o
                    // orquestrador voltando a trabalhar: o turno dele segue
                    // encerrado, e o motivo do `Running` continua sendo os
                    // subagentes.
                    let from_subagent = event.agent_id.is_some();
                    if !from_subagent {
                        ctx.subagents.note_orchestrator_working(ctx.session_id);
                        ctx.sessions.turns.note_working(ctx.session_id);
                        ctx.sessions
                            .set_subagents_working(&ctx.app, ctx.session_id, false);
                        ctx.turn_settle.fetch_add(1, Ordering::SeqCst);
                    }
                    let current = ctx.sessions.get(ctx.session_id).map(|s| s.status);
                    if !subagent_keeps_native_prompt(from_subagent, current.as_ref()) {
                        ctx.sessions
                            .set_status(&ctx.app, ctx.session_id, SessionStatus::Running);
                    }
                    if label_held_after_running(
                        from_subagent,
                        ctx.subagents.orchestrator_idle(ctx.session_id),
                    ) {
                        mark_held_by_subagents(ctx);
                    }
                }
                Some(status @ SessionStatus::AwaitingInput { .. }) => {
                    // O `idle_prompt` não rebaixa o prompt nativo a `Reply`: a
                    // pergunta de permissão continua aberta no terminal.
                    let next = match ctx.sessions.get(ctx.session_id) {
                        Some(session) => status_on_idle_prompt(&session.status),
                        None => Some(status),
                    };
                    if let Some(next) = next {
                        ctx.sessions.set_status(&ctx.app, ctx.session_id, next);
                        notify_awaiting_input(ctx, "Agente aguardando sua resposta");
                    }
                }
                Some(SessionStatus::Idle { .. })
                    if stop_outcome(&event.raw) == StopOutcome::Pause =>
                {
                    // Pendência em background: o Claude acorda sozinho. Sem
                    // `Idle`, sem fila, sem "terminou" — mesmo segurar do
                    // `Stop` com subagente vivo.
                    ctx.turn_settle.fetch_add(1, Ordering::SeqCst);
                    ctx.sessions.turns.note_stop(ctx.session_id, now_ms());
                    if let Some(next) = ctx
                        .sessions
                        .get(ctx.session_id)
                        .and_then(|s| status_on_held_stop(&s.status))
                    {
                        ctx.sessions.set_status(&ctx.app, ctx.session_id, next);
                    }
                }
                Some(SessionStatus::Idle { .. }) => {
                    // A fala final fica para o handoff, só em memória.
                    ctx.sessions.update_last_words(ctx.session_id, |w| {
                        crate::agent::handoff::LastWords::on_stop(
                            w,
                            ctx.runner_kind.clone(),
                            ctx.worktree_root.clone(),
                            &event,
                        )
                    });
                    let turn = turn_summary(&event);
                    let summary = turn.text;
                    let needs_settle = !turn.settled;
                    // Subagente ativo segura a sessão em Running mesmo com o
                    // turno do orquestrador encerrado — com subagente
                    // trabalhando a sessão não está ociosa (decisão 4 revista).
                    // Só desce a Idle quando o último termina (hook, sidecar
                    // ou notificação na fila do pai).
                    if ctx
                        .subagents
                        .on_orchestrator_stop(&ctx.app, ctx.session_id, summary.clone())
                    {
                        ctx.turn_settle.fetch_add(1, Ordering::SeqCst);
                        ctx.sessions.turns.note_stop(ctx.session_id, now_ms());
                        if let Some(next) = ctx
                            .sessions
                            .get(ctx.session_id)
                            .and_then(|s| status_on_held_stop(&s.status))
                        {
                            ctx.sessions.set_status(&ctx.app, ctx.session_id, next);
                        }
                        mark_held_by_subagents(ctx);
                    } else {
                        ctx.sessions.set_status(
                            &ctx.app,
                            ctx.session_id,
                            SessionStatus::Idle { summary },
                        );
                        prompt_queue::on_signal(&ctx.app, ctx.session_id, QueueSignal::TurnEnded);
                        close_turn(
                            &ctx.app,
                            &ctx.sessions,
                            ctx.session_id,
                            TurnOutcome::Completed,
                            None,
                        );
                        let transcript_path = event
                            .raw
                            .get("transcript_path")
                            .and_then(|p| p.as_str())
                            .map(str::to_string);
                        if stop_outcome(&event.raw) == StopOutcome::End {
                            notify_turn_ended(ctx, transcript_path, needs_settle);
                        }
                    }
                }
                _ => {}
            }
        }
        None => {}
    }

    match session_route(&ctx.runner_kind, &event.hook_event_name, ctx.observe_only) {
        HookRoute::OpenUrl => handle_open_url(ctx, &event),
        HookRoute::Usage => on_statusline(ctx, &event),
        HookRoute::ToolUse => on_pre_tool_use(ctx, &event),
        HookRoute::Observe => on_observed_tool_use(ctx, &event),
        HookRoute::NativePrompt => on_native_prompt(ctx, &event),
        HookRoute::Ack => HookAction::Ack,
    }
}

/// O turno acabou por erro da API. O status vira `Idle` com o motivo (ver
/// [`status_on_stop_failure`]), e o aviso sai pelos dois caminhos de
/// sempre: o toast no app (`agent://alert`) e o aviso do sistema, que só sai
/// fora de foco e respeita a preferência de "pedido" — o agente parou e
/// precisa de alguém.
fn on_stop_failure(ctx: &HandlerCtx, event: &HookEvent) {
    use std::sync::atomic::Ordering;

    let error = crate::agent::usage::stop_failure_error(&event.raw);
    let reason = crate::agent::usage::stop_failure_reason(error.as_deref());
    close_turn(
        &ctx.app,
        &ctx.sessions,
        ctx.session_id,
        TurnOutcome::Failed,
        Some(reason.to_string()),
    );
    let status = status_on_stop_failure(reason);
    let SessionStatus::Idle { summary } = &status else {
        return;
    };
    // Descarta placeholder não confirmado; o retorno não importa — o status
    // da falha prevalece.
    ctx.subagents
        .on_orchestrator_stop(&ctx.app, ctx.session_id, summary.clone());
    // Cancela um aviso de "terminou" que um `Stop` anterior tenha agendado.
    ctx.turn_settle.fetch_add(1, Ordering::SeqCst);
    // Antes do `set_status`: o `running → idle` que ele causa não é "terminou".
    crate::notifications::record(&ctx.app, |n| n.stop_failure(ctx.session_id, reason));
    prompt_queue::on_signal(&ctx.app, ctx.session_id, QueueSignal::Failed);
    ctx.sessions.set_status(&ctx.app, ctx.session_id, status);
    let _ = ctx.app.emit(
        EVENT_AGENT_ALERT,
        AgentAlert::StopFailure {
            session_id: ctx.session_id,
            error: error.unwrap_or_else(|| "unknown".into()),
            reason: reason.to_string(),
        },
    );
    notify_native(
        &ctx.app,
        &ctx.sessions,
        &ctx.store,
        notify::NotifyKind::Request,
        ctx.session_id,
        &format!("Parou: {reason}"),
    );
}

/// O uso que o `_statusline` mandou. Dado de dentro da jaula: passa de novo
/// por [`AgentUsage::sanitized`]. Cruzou 85% numa janela de limite → aviso,
/// uma vez por cruzamento (ver [`crate::agent::usage::LimitTracker`]).
fn on_statusline(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let Some(usage) = event
        .raw
        .get("usage")
        .cloned()
        .and_then(|u| serde_json::from_value::<AgentUsage>(u).ok())
        .map(AgentUsage::sanitized)
    else {
        return HookAction::Ack;
    };
    let warnings = crate::agent::usage::observe_limits(&usage);
    crate::notifications::record(&ctx.app, |n| n.usage(ctx.session_id, &usage));
    ctx.sessions
        .set_agent_usage(&ctx.app, ctx.session_id, Some(usage));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for w in warnings {
        let _ = ctx.app.emit(
            EVENT_AGENT_ALERT,
            AgentAlert::UsageLimit {
                session_id: ctx.session_id,
                window: w.window,
                pct: w.pct,
                resets_at: w.resets_at,
            },
        );
        notify_native(
            &ctx.app,
            &ctx.sessions,
            &ctx.store,
            notify::NotifyKind::UsageLimit,
            ctx.session_id,
            &crate::agent::usage::limit_warning_text(&w, now),
        );
    }
    HookAction::Ack
}

/// Entrega B (§1.2/§5): a validação da URL é do core, nunca do shim — o shim
/// roda dentro da jaula e o agente pode falar com o socket direto. Ack só
/// depois de validar; deny cai no fallback de tela do próprio Claude (V4),
/// nunca num estado pior que o de hoje.
fn handle_open_url(ctx: &HandlerCtx, event: &HookEvent) -> HookAction {
    let Some(raw) = event.raw.get("url").and_then(|u| u.as_str()) else {
        return HookAction::Deny {
            reason: "TybaOpenUrl sem url".into(),
        };
    };
    match crate::agent::browser_bridge::validate_open_url(raw) {
        Ok(v) => {
            let _ = ctx.app.emit(
                crate::agent::browser_bridge::EVENT_AGENT_OPEN_URL,
                crate::agent::browser_bridge::OpenUrlPayload {
                    session_id: ctx.session_id,
                    url: v.url,
                    host: v.host,
                    known_login: v.known_login,
                },
            );
            HookAction::Ack
        }
        Err(reason) => HookAction::Deny { reason },
    }
}

/// A pasta privada da sessão, sem criar: a mesma para o mesmo id, em todo
/// processo do app — é o que deixa o boot religar o socket de hooks (D5).
fn runtime_dir_path(id: SessionId) -> PathBuf {
    let short = id.simple().to_string();
    std::env::temp_dir().join(format!("tyba-{}", &short[..12]))
}

fn runtime_dir(id: SessionId) -> Result<PathBuf, String> {
    let dir = runtime_dir_path(id);
    crate::session::create_private_dir(&dir)
        .and_then(|_| crate::session::verify_private_dir(&dir))
        .map_err(|e| format!("dir privado da sessão de agente: {e}"))?;
    Ok(dir)
}

fn consented_config(
    store: &Store,
    root: &std::path::Path,
) -> Option<crate::repo_config::RepoConfig> {
    let (config, hash) = crate::repo_config::load(root).ok().flatten()?;
    let repo_key = crate::repo::canonicalize_or(root)
        .to_string_lossy()
        .into_owned();
    (store.config_consent(&repo_key, &hash).ok().flatten() == Some(true)).then_some(config)
}

pub fn create_agent_session(
    ctx: &AgentSessionCtx,
    opts: CreateSessionOpts,
    on_exit: impl FnOnce(SessionId) + Send + 'static,
) -> Result<Session, String> {
    let SessionKind::Agent {
        runner: runner_kind,
    } = opts.kind.clone()
    else {
        return Err("sessão de agente exige kind agent".into());
    };
    let runner = build_runner(&runner_kind)?;
    let task = opts
        .worktree_task
        .clone()
        .ok_or("sessão de agente exige worktree")?;

    let base = crate::session::resolve_cwd(opts.cwd.as_deref());
    let root = crate::repo::toplevel(&base).ok_or("a pasta da sessão não é um repositório git")?;
    let root = crate::repo::canonicalize_or(&root);
    let worktree = crate::worktree::create(&root, &task)?;

    let result = spawn_prepared(
        ctx,
        SessionId::new_v4(),
        opts,
        runner,
        AgentPlace {
            cwd: worktree.path.clone(),
            repo_root: Some(root),
            worktree: Some(worktree.clone()),
        },
        task,
        None,
        on_exit,
    );
    if result.is_err() {
        let _ = crate::worktree::remove(&worktree.path, true, true);
    }
    result
}

/// Onde o agente da grade roda. Fora de um repositório git, `repo_root` e
/// `worktree` são `None` — como no shell comum: sem base congelada, sem branch
/// e sem diff de sessão.
#[derive(Debug)]
struct AgentPlace {
    cwd: PathBuf,
    repo_root: Option<PathBuf>,
    worktree: Option<crate::worktree::Worktree>,
}

impl AgentPlace {
    /// O nome da sessão quando ninguém deu um: a branch ou, sem ela, a pasta.
    fn default_task(&self) -> String {
        self.worktree
            .as_ref()
            .map(|w| w.branch.clone())
            .filter(|branch| !branch.is_empty())
            .or_else(|| {
                self.cwd
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    }
}

const REPO_UNAVAILABLE: &str =
    "o git não conseguiu abrir o repositório desta pasta (repositório movido, em disco desmontado ou corrompido)";

/// A pasta que já existe, com o que o git sabe dela. Estar fora de qualquer
/// repositório não impede o agente de abrir; não existir, ou ter um repositório
/// que o git não consegue abrir, sim.
fn place_in(path: &Path) -> Result<AgentPlace, String> {
    if !path.is_dir() {
        return Err("a pasta da sessão não existe".into());
    }
    let cwd = crate::repo::canonicalize_or(path);
    let Some(root) = crate::repo::toplevel(&cwd) else {
        if !crate::repo::outside_any_repo(&cwd) {
            return Err(REPO_UNAVAILABLE.into());
        }
        return Ok(AgentPlace {
            cwd,
            repo_root: None,
            worktree: None,
        });
    };
    let worktree = crate::worktree::existing(&cwd)?;
    Ok(AgentPlace {
        cwd,
        repo_root: Some(crate::repo::canonicalize_or(&root)),
        worktree: Some(worktree),
    })
}

/// O lugar de uma sessão que volta: o de [`place_in`], com uma trava a mais. A
/// que já tinha worktree gravado nunca volta sem ele — o registro em memória e
/// no banco seria trocado por `None`, e o GC do boot leria o worktree como
/// órfão com o agente vivo dentro.
fn resume_place(
    recorded: Option<&crate::worktree::Worktree>,
    path: &Path,
) -> Result<AgentPlace, String> {
    let place = place_in(path)?;
    if recorded.is_some() && place.worktree.is_none() {
        return Err("a pasta da sessão não é mais um repositório git".into());
    }
    Ok(place)
}

/// Sobe um agente numa pasta que **já existe** (a do workspace, o worktree de
/// uma sessão, o repo conflitado) em vez de criar um worktree novo. A pasta não
/// precisa ser um repositório git.
///
/// Existe para que os fluxos de review e de resolução de conflitos passem pelo
/// mesmo `spawn_prepared` das sessões normais — com os hooks do TYBA (monitor,
/// conversa, subagentes e o guarda-corpo de push/merge), que um `claude`
/// digitado numa sessão de shell crua não teria.
pub fn attach_agent_session(
    ctx: &AgentSessionCtx,
    opts: CreateSessionOpts,
    on_exit: impl FnOnce(SessionId) + Send + 'static,
) -> Result<Session, String> {
    let SessionKind::Agent {
        runner: runner_kind,
    } = opts.kind.clone()
    else {
        return Err("sessão de agente exige kind agent".into());
    };
    let runner = build_runner(&runner_kind)?;

    let path = opts
        .cwd
        .clone()
        .ok_or("sessão de agente in-place exige a pasta alvo")?;
    let place = place_in(&path)?;

    let task = opts
        .worktree_task
        .clone()
        .or_else(|| opts.title.clone())
        .unwrap_or_else(|| place.default_task());

    // Sem `worktree::remove` no erro: a pasta é do usuário, não nossa.
    spawn_prepared(
        ctx,
        SessionId::new_v4(),
        opts,
        runner,
        place,
        task,
        None,
        on_exit,
    )
}

/// Agente livre (decisões do dono, 2026-10-19): o claude e o codex que o
/// TYBA abre — agente novo em worktree, review, conflitos, launch config com
/// ou sem `isolate`, retomar — rodam como o agente digitado: hooks que só
/// observam (`_hook --observe`, com o guarda-corpo), sem card, sem jaula do
/// TYBA e com o env do shell de login ([`free_agent_env`]). Quem pergunta é o
/// próprio CLI (o prompt do Claude; o sandbox e a aprovação do Codex). O
/// OpenCode também, quando liberado (b6). Só um runner custom segue no
/// caminho antigo.
fn runs_free(runner: &AgentRunnerKind) -> bool {
    matches!(
        runner,
        AgentRunnerKind::ClaudeCode | AgentRunnerKind::Codex | AgentRunnerKind::Opencode
    )
}

/// O que sai do env do agente livre, além do que desligaria os hooks do
/// `--settings` (e com eles o guarda-corpo, [`claude_cli::HOOK_DISABLING_ENV`](crate::agent::claude_cli::HOOK_DISABLING_ENV)):
/// o marcador de versões antigas e `PWD`/`OLDPWD` — a pasta é a do agente
/// (o cwd do spawn), não a de onde o TYBA ou o login shell rodaram.
const FREE_ENV_REMOVE: &[&str] = &["TYBA_SHIM", "PWD", "OLDPWD"];

/// Links clicáveis no terminal (OSC 8) para todo agente (decisão do dono,
/// 2026-10-19): o claude e o codex só os emitem com isto.
pub(crate) const FORCE_HYPERLINK: (&str, &str) = ("FORCE_HYPERLINK", "1");

/// O env do agente livre: o env COMPLETO do shell de login do dono
/// ([`crate::shell_path::login_shell_vars`]; sem resposta dele, o env do
/// processo do TYBA) — `SSH_AUTH_SOCK`, `ANTHROPIC_API_KEY`, `AWS_PROFILE`,
/// `CLAUDE_CONFIG_DIR`, proxy —, com o PATH de login, o terminal que o pane
/// anuncia e `FORCE_HYPERLINK`; menos os marcadores de sessão herdados e
/// [`FREE_ENV_REMOVE`]. Sem allowlist e sem override de git: vale o git
/// config do dono. O rc roda fora do repositório: direnv e `.nvmrc` por
/// pasta não entram.
///
/// `nested_wrapper`: a pasta do wrapper `claude` do TYBA. Entra na frente do
/// PATH com `TYBA_HOSTED=1`, como no pane: um claude aberto de dentro do
/// agente (Bash, script, `claude -p`) passa pelo `_jail` e ganha o
/// guarda-corpo.
///
/// `profile`: o env do perfil de conta da pasta ([`crate::account_profile`]),
/// por cima do env de login e antes do guarda-corpo, que ele não toca.
pub(crate) fn free_agent_env(
    base: HashMap<String, String>,
    login_path: String,
    nested_wrapper: Option<&Path>,
    git_hooks: Option<&Path>,
    profile: Option<&crate::account_profile::env::ProfileEnv>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = base
        .into_iter()
        .filter(|(k, _)| !crate::agent::inherited_env::is_inherited_session_marker(k))
        .collect();
    let path = match nested_wrapper {
        Some(dir) => {
            env.insert("TYBA_HOSTED".into(), "1".into());
            let mut dirs = vec![dir.to_path_buf()];
            dirs.extend(std::env::split_paths(&login_path));
            std::env::join_paths(dirs)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or(login_path)
        }
        None => login_path,
    };
    env.insert("PATH".into(), path);
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert(FORCE_HYPERLINK.0.into(), FORCE_HYPERLINK.1.into());
    // O perfil antes da remoção: uma variável dele que desligasse os hooks
    // (`CLAUDE_CODE_SIMPLE`) não sobrevive, mesmo vinda de banco adulterado.
    if let Some(profile) = profile {
        crate::account_profile::env::apply_to_map(&mut env, profile);
    }
    for key in crate::agent::claude_cli::HOOK_DISABLING_ENV
        .iter()
        .chain(FREE_ENV_REMOVE)
    {
        env.remove(*key);
    }
    // Push para main/master: o `pre-push` do TYBA, por `core.hooksPath` no env
    // (somado ao `GIT_CONFIG_*` do dono).
    if let Some(hooks) = git_hooks {
        crate::agent::git_hooks::with_hooks(&mut env, hooks);
    }
    env
}

/// A pasta de hooks git do TYBA para esta sessão, conferida agora. Sem ela,
/// a sessão sobe sem o `pre-push` — e o dono vê o aviso (toast fixo).
fn git_hooks_for_session(app: &AppHandle, id: SessionId) -> Option<PathBuf> {
    match crate::session::ensure_git_hooks() {
        Ok(dir) => Some(dir),
        Err(detail) => {
            eprintln!("tyba: hooks git indisponíveis, sessão {id} sobe sem o pre-push: {detail}");
            let _ = app.emit(
                crate::agent::credentials::EVENT_SANDBOX_WARNING,
                crate::agent::credentials::SandboxWarningPayload {
                    session_id: id,
                    kind: crate::agent::credentials::SandboxWarningKind::HooksGitIndisponiveis,
                    detail: Some(detail),
                    names: None,
                },
            );
            None
        }
    }
}

// A partir daqui, e até o fim de `prepare_hosted_agent`, todo o código é
// exclusivo do canal shim↔core (shim v2, passo 2) — Linux e, desde o M3 do
// claude-monitor, macOS (mesmo gate de `hook_ipc::channel`/
// `agent::channel_host`). Nunca o caminho gerenciado normal (`spawn_prepared`
// e o resto deste arquivo).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const LAUNCH_PLAN_FILE: &str = "launch.json";

/// O que o TYBA tira do env do shell do pane antes de subir o claude
/// digitado, além do que desligaria os hooks dele
/// ([`claude_cli::HOOK_DISABLING_ENV`](crate::agent::claude_cli::HOOK_DISABLING_ENV),
/// a mesma lista do `tyba-ptyd _jail`): o `TYBA_SHIM` que versões antigas
/// punham no env.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const HOSTED_ENV_REMOVE: &[&str] = &[crate::hook_ipc::channel::SHIM_ENV];

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct HostedCommand {
    cmd: portable_pty::CommandBuilder,
    /// Raiz que o histórico deduzido do prompt nativo usa para rotular a
    /// chamada (`HandlerCtx.worktree_root`): o toplevel git da cwd, ou a
    /// própria cwd fora de repositório.
    worktree_root: PathBuf,
}

/// A spec que acompanha o `wrap` do passthrough. Ele não a lê — o agente
/// livre não tem jaula —, mas o spawn continua passando pela trait
/// `Sandbox` (princípio 2), e a trait pede uma.
fn passthrough_spec(cwd: &Path, runtime: &Path, socket_path: &Path, exe: &Path) -> SandboxSpec {
    SandboxSpec {
        writable_root: cwd.to_path_buf(),
        readable_root: cwd.to_path_buf(),
        allow_network: true,
        repo_git_dir: PathBuf::new(),
        worktree_git_dir: PathBuf::new(),
        runtime_dir: runtime.to_path_buf(),
        hook_socket: socket_path.to_path_buf(),
        tyba_exe: exe.to_path_buf(),
        tyba_data_dir: PathBuf::new(),
        home: PathBuf::new(),
        tmpdir: None,
        exec_path_dirs: Vec::new(),
        agent: Default::default(),
        read_allow_extra: Vec::new(),
        data_dir_reads: Vec::new(),
    }
}

/// A parte de [`prepare_hosted_agent`] que NÃO precisa de `AgentSessionCtx`
/// (logo, nem de `AppHandle`): monta o `argv` e o env que o TYBA acrescenta.
/// Agente livre: sem jaula (o `Sandbox` é o passthrough) e sem env próprio —
/// o claude herda o env do shell do pane no próprio shim
/// ([`crate::hook_ipc::channel::hosted_child_env`]); o plano só carrega o
/// socket de hooks e os marcadores.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn build_hosted_command(
    runner: &dyn AgentRunner,
    cwd: &Path,
    hook_setup: &HookSetup,
    socket_path: &Path,
    runtime: &Path,
    exe: &Path,
    orbit_args: &[String],
    args: &[String],
    git_hooks: Option<&Path>,
) -> Result<HostedCommand, String> {
    use crate::sandbox::Sandbox;

    let worktree_root = crate::repo::toplevel(cwd)
        .map(|top| crate::repo::canonicalize_or(&top))
        .unwrap_or_else(|| cwd.to_path_buf());
    // Agente digitado no shell: o modelo é o que o usuário passou nos args, não
    // o de uma launch config. Env vazio aqui: o resto vem do pane.
    let mut cmd = runner.build_command(cwd, &HashMap::new(), hook_setup, None, None);
    // Nó Terminal do Orbit: o MCP e o prompt de orquestrador que o core põe
    // ([`hosted_orbit_args`]), antes dos do usuário — a forma `--opção=valor`
    // não come o prompt posicional que ele digitou.
    cmd.args(orbit_args);
    // M6-A: os args que o usuário digitou (`-c`, `--resume <id>`, `-p ...`),
    // já reclassificados pelo `channel_host`, entram como argv depois do
    // `--settings` dos hooks — nunca por shell.
    cmd.args(args);
    cmd.env("TYBA_HOOK_SOCKET", socket_path);
    // Track C consome estes via `/proc/<agente>/environ`.
    cmd.env("TYBA_HOSTED", "1");
    cmd.env("TYBA_JAILED", "0");
    cmd.env(FORCE_HYPERLINK.0, FORCE_HYPERLINK.1);
    // O `core.hooksPath` do TYBA entra no shim, por cima do `GIT_CONFIG_*`
    // do pane (que só ele conhece): ver `git_hooks::with_hooks_os`.
    if let Some(hooks) = git_hooks {
        cmd.env(crate::agent::git_hooks::HOOKS_DIR_ENV, hooks);
    }
    let spec = passthrough_spec(cwd, runtime, socket_path, exe);
    let cmd = crate::sandbox::passthrough::PassthroughSandbox.wrap(cmd, &spec)?;
    Ok(HostedCommand { cmd, worktree_root })
}

/// O `claude` digitado no shell de um nó Terminal aberto do Orbit ganha as
/// ferramentas: o `orbit-mcp.json` (0600, no runtime dir 0700 da sessão)
/// apontando o servidor `tyba _orbit-mcp` para o socket desta sessão, e os
/// args `--mcp-config=<arquivo>` + `--append-system-prompt=<orquestrador>`.
/// Sem `tools` (a aba Terminal, qualquer outro shell): nada, como sempre foi.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_orbit_args(
    runtime: &Path,
    exe: &Path,
    socket_path: &Path,
    tools: Option<&crate::orbit::orchestrator::ToolHandler>,
) -> Result<Vec<String>, String> {
    use crate::orbit::mcp;
    if tools.is_none() {
        return Ok(Vec::new());
    }
    let config = mcp::terminal_claude_config(exe, socket_path);
    let body = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("config do MCP do Orbit: {e}"))?;
    crate::session::write_private(runtime, mcp::CLAUDE_CONFIG_FILE, &body)
        .map_err(|e| format!("escrita da config do MCP do Orbit: {e}"))?;
    Ok(mcp::terminal_agent_args(
        &AgentRunnerKind::ClaudeCode,
        exe,
        socket_path,
        &runtime.join(mcp::CLAUDE_CONFIG_FILE),
    ))
}

/// O `codex` digitado no shell de um nó Terminal aberto do Orbit (fatia 4):
/// as `--config mcp_servers.orbit.*` e `developer_instructions` de
/// [`crate::orbit::mcp::agent_args`] apontando o `tyba _orbit-mcp` para o
/// socket desta sessão. Sem arquivo: o Codex lê tudo do argv.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_codex_orbit_args(exe: &Path, socket_path: &Path) -> Vec<String> {
    crate::orbit::mcp::terminal_agent_args(&AgentRunnerKind::Codex, exe, socket_path, Path::new(""))
}

/// O argv/env do `codex` digitado no nó Terminal: `codex`, o MCP do Orbit e
/// os args do dono, nessa ordem (as `--config` da raiz valem também antes de
/// `resume`/`exec`). Nada do [`crate::agent::CodexRunner::build_command`]:
/// ele força `--sandbox`/`--ask-for-approval` (o dono digitou o dele, ou usa
/// o do `config.toml`; o clap recusa `--sandbox` repetido) e troca os
/// `hooks.*` do dono pelos do TYBA. O Codex digitado segue com o sandbox, a
/// aprovação e os hooks dele; o que o TYBA acrescenta são as ferramentas.
/// `TYBA_HOSTED=1` faz um `claude`/`codex` aberto de dentro dele não pedir
/// outro hosting nesta sessão (que derrubaria o socket das ferramentas).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn build_hosted_codex_command(
    cwd: &Path,
    socket_path: &Path,
    runtime: &Path,
    exe: &Path,
    orbit_args: &[String],
    args: &[String],
    git_hooks: Option<&Path>,
) -> Result<HostedCommand, String> {
    use crate::sandbox::Sandbox;

    let worktree_root = crate::repo::toplevel(cwd)
        .map(|top| crate::repo::canonicalize_or(&top))
        .unwrap_or_else(|| cwd.to_path_buf());
    let mut cmd = portable_pty::CommandBuilder::new("codex");
    cmd.cwd(cwd);
    cmd.env_clear();
    cmd.args(orbit_args);
    cmd.args(args);
    cmd.env("TYBA_HOOK_SOCKET", socket_path);
    cmd.env("TYBA_HOSTED", "1");
    cmd.env("TYBA_JAILED", "0");
    cmd.env(FORCE_HYPERLINK.0, FORCE_HYPERLINK.1);
    // Mesmo guarda-corpo do `tyba _codex`: o shim soma o `core.hooksPath` ao
    // env e o repete em `shell_environment_policy.set.*`, porque o codex
    // filtra o env dos comandos que roda.
    if let Some(hooks) = git_hooks {
        cmd.env(crate::agent::git_hooks::HOOKS_DIR_ENV, hooks);
    }
    let spec = passthrough_spec(cwd, runtime, socket_path, exe);
    let cmd = crate::sandbox::passthrough::PassthroughSandbox.wrap(cmd, &spec)?;
    Ok(HostedCommand { cmd, worktree_root })
}

/// `argv`/`env`/`cwd` já resolvidos, na forma que `HostedPlan` serializa —
/// só o mapeamento, sem decisão nenhuma: `get_argv()` inclui o programa em
/// `[0]`, `iter_extra_env_as_str()` devolve só o que o TYBA setou (nunca o
/// env do processo core).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_plan_from(
    cmd: &portable_pty::CommandBuilder,
    cwd: &Path,
) -> crate::hook_ipc::channel::HostedPlan {
    crate::hook_ipc::channel::HostedPlan {
        argv: cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect(),
        env: cmd
            .iter_extra_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        env_remove: crate::agent::claude_cli::HOOK_DISABLING_ENV
            .iter()
            .chain(HOSTED_ENV_REMOVE)
            .map(|k| k.to_string())
            .collect(),
        cwd: cwd.to_string_lossy().into_owned(),
    }
}

/// O `claude` digitado num pane (canal shim↔core, tech-spec §5), no modelo
/// do agente livre: sobe SEM jaula, com o env do shell do pane, e com os
/// hooks da sessão por `--settings` — que só observam (monitor, conversa,
/// subagentes, status) e aplicam o guarda-corpo fixo no `PreToolUse`
/// (`tyba _hook --observe`). Nenhum card de aprovação: quem pede permissão é
/// o prompt do próprio Claude. Aqui não sobe nada; quem executa é o PRÓPRIO
/// processo do shim, lendo o `launch.json` que esta função escreve e ele
/// apaga.
///
/// `id` é o `SessionId` da sessão de SHELL dona da conexão — nunca um id
/// novo — porque é o que faz o monitor (e todo o resto do hook) ficar
/// atribuído à sessão que o usuário já está olhando.
///
/// `orbit_tools`: o shell é o de um nó Terminal aberto do Orbit
/// ([`crate::orbit::run::Runs::terminal_tools`]); o claude ganha o MCP do
/// Orbit ([`hosted_orbit_args`]). `None` em todo outro shell.
///
/// `runner`: `Codex` só chega aqui com `orbit_tools` (o `codex` digitado no
/// nó Terminal, [`build_hosted_codex_command`]); o resto é o `claude`.
///
/// `claude_config_dir`: o `CLAUDE_CONFIG_DIR` do env do `_jail` (o do shell
/// do pane, perfil incluso) — só para achar o tema que a pessoa escolheu.
///
/// Devolve o caminho do plano escrito (0600 via [`crate::session::write_private_bytes`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn prepare_hosted_agent(
    ctx: &AgentSessionCtx,
    id: SessionId,
    cwd: PathBuf,
    args: &[String],
    runner: AgentRunnerKind,
    orbit_tools: Option<crate::orbit::orchestrator::ToolHandler>,
    claude_config_dir: Option<&str>,
) -> Result<PathBuf, String> {
    let runtime = runtime_dir(id)?;
    let socket_path = runtime.join(HOOK_SOCKET_FILE);
    if socket_path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err("path do socket de hooks excede o limite do sistema".into());
    }

    let exe = std::env::current_exe().map_err(|e| format!("exe do Tyba: {e}"))?;
    let user_env: HashMap<String, String> = std::env::vars().collect();
    let git_hooks = git_hooks_for_session(&ctx.app, id);
    let HostedCommand { cmd, worktree_root } = match (&runner, orbit_tools.as_ref()) {
        (AgentRunnerKind::Codex, Some(_)) => build_hosted_codex_command(
            &cwd,
            &socket_path,
            &runtime,
            &exe,
            &hosted_codex_orbit_args(&exe, &socket_path),
            args,
            git_hooks.as_deref(),
        )?,
        (AgentRunnerKind::Codex, None) => {
            return Err("o codex só é hospedado no nó Terminal do Orbit".into())
        }
        // O `opencode` digitado no pane não é hospedado (b6: só o nó
        // Agente): nunca cai no `claude` abaixo.
        (AgentRunnerKind::Opencode, _) => return Err("o opencode não é hospedado no pane".into()),
        _ => {
            let claude = build_runner(&AgentRunnerKind::ClaudeCode)?;
            let hook_cmd = observer_hook_command(&exe);
            let settings = with_tyba_theme(
                &ctx.app,
                observer_session_settings(
                    &hook_cmd,
                    session_statusline(&exe, &user_env, &[&cwd, &main_repo_root(&cwd)]),
                ),
                claude_config_dir,
                agent_home(&user_env),
            );
            let settings_body = serde_json::to_string_pretty(&settings)
                .map_err(|e| format!("settings de hooks: {e}"))?;
            crate::session::write_private(&runtime, HOOK_SETTINGS_FILE, &settings_body)
                .map_err(|e| format!("escrita dos settings de hooks: {e}"))?;
            let hook_setup = HookSetup {
                settings_path: runtime.join(HOOK_SETTINGS_FILE),
                hook_command: hook_cmd,
            };

            let orbit_args = hosted_orbit_args(&runtime, &exe, &socket_path, orbit_tools.as_ref())?;
            build_hosted_command(
                claude.as_ref(),
                &cwd,
                &hook_setup,
                &socket_path,
                &runtime,
                &exe,
                &orbit_args,
                args,
                git_hooks.as_deref(),
            )?
        }
    };
    let runner_kind = match runner {
        AgentRunnerKind::Codex => AgentRunnerKind::Codex,
        _ => AgentRunnerKind::ClaudeCode,
    };

    ctx.subagents.register_session(id);
    let handler_ctx = HandlerCtx {
        app: ctx.app.clone(),
        sessions: ctx.sessions.clone(),
        approvals: ctx.approvals.clone(),
        store: ctx.store.clone(),
        subagents: ctx.subagents.clone(),
        session_id: id,
        runner_kind,
        repo_root: main_repo_root(&worktree_root),
        agent_home: agent_home(&user_env),
        worktree_root,
        turn_settle: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        seen_transcript: Arc::new(Mutex::new(None)),
        observe_only: true,
        turn_tail: None,
        orbit_tools,
    };
    // Review round 1, achado BLOQUEANTE: derruba o HookServer ANTIGO desta
    // sessão ANTES de religar em `socket_path` — nunca depois. `runtime_dir(id)`
    // é determinístico por `SessionId`: hospedar `claude` de novo no MESMO pane
    // (sem que o hospedado anterior tenha passado por `on_exit` nenhum — ele
    // não tem, ao contrário do caminho gerenciado, que já derruba o servidor em
    // `teardown_agent_session` antes de qualquer resume) reusa o MESMO
    // `socket_path`. Se o `HookServer::bind` novo acontecesse primeiro, o
    // `remove_file`+`UnixListener::bind` dele rouba o path ANTES de o antigo
    // ser avisado: o `UnixStream::connect` do `stop()` do antigo acordaria o
    // listener NOVO (mesmo path, inode diferente), nunca a accept-loop antiga
    // — que travaria para sempre em `accept()`, e o `join()` de `stop()` nunca
    // retornaria. Derrubar antes garantia que o `connect` ainda acordava o
    // dono certo do path. O `stop()` já não depende disso (acorda a
    // accept-thread por um par de sockets próprio), mas a ordem fica: nunca
    // há dois servidores vivos no mesmo path.
    ctx.servers.shutdown(id);
    let server = HookServer::bind(
        &socket_path,
        Arc::new(move |event| handle_event(&handler_ctx, event)),
    )
    .map_err(|e| format!("socket de hooks: {e}"))?;
    ctx.servers.insert(id, server);

    let mut plan = hosted_plan_from(&cmd, &cwd);
    if let Some(profile) = hosted_profile(ctx, id, &cwd) {
        plan = plan_with_profile(plan, &profile);
    }
    let plan_body = serde_json::to_vec(&plan).map_err(|e| format!("serialização do plano: {e}"))?;
    if let Err(e) = crate::session::write_private_bytes(&runtime, LAUNCH_PLAN_FILE, &plan_body) {
        ctx.servers.shutdown(id);
        return Err(format!("escrita do plano de execução: {e}"));
    }
    Ok(runtime.join(LAUNCH_PLAN_FILE))
}

/// [`hosted_profile_env`] para o pane `id`, com o perfil resolvido pela
/// pasta `cwd` (a do processo, lida do kernel pelo canal).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_profile(
    ctx: &AgentSessionCtx,
    id: SessionId,
    cwd: &Path,
) -> Option<crate::account_profile::env::ProfileEnv> {
    let session = ctx.sessions.get(id)?;
    let effective_id = session.profile.as_ref().map(|p| p.id.as_str());
    if session.profile_mode != crate::session::ProfileMode::Auto {
        ctx.sessions
            .set_agent_runs_in(id, effective_id.map(str::to_string));
        return None;
    }
    let target = ctx
        .sessions
        .account_profile_for(&session.profile_mode, &agent_profile_folder(cwd));
    // O perfil em que este agente roda, para o aviso de conta diferente da
    // pasta: no Automático é o da pasta do processo, não o do shell.
    ctx.sessions
        .set_agent_runs_in(id, target.as_ref().map(|p| p.id.clone()));
    if target.as_ref().map(|p| p.id.as_str()) == effective_id {
        return None;
    }
    let effective = effective_id.and_then(|id| {
        ctx.sessions.account_profile_for(
            &crate::session::ProfileMode::Manual {
                id: Some(id.to_string()),
            },
            cwd,
        )
    });
    let base = crate::shell_path::login_shell_vars().unwrap_or_else(|| std::env::vars().collect());
    if let Some(p) = &target {
        crate::account_profile::shared::prepare(p, &|k| {
            crate::account_profile::shared::env_lookup(&base, k, cfg!(windows))
        });
    }
    hosted_profile_env(
        &session.profile_mode,
        effective.as_ref(),
        effective_id,
        target.as_ref(),
        &base,
    )
}

/// D5: onde religar o socket de hooks de um agente hospedado que seguiu vivo
/// no daemon com o app fechado. Só quando ele é hospedado (`TYBA_HOSTED=1`)
/// e o socket no env dele é o desta sessão: o caminho vem sempre do id,
/// nunca do env do processo, que só confirma.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_socket_to_rebind(
    id: SessionId,
    hosted: bool,
    env_socket: Option<&str>,
) -> Option<PathBuf> {
    let socket = runtime_dir_path(id).join(HOOK_SOCKET_FILE);
    (hosted && env_socket.map(Path::new) == Some(socket.as_path())).then_some(socket)
}

/// D5: que socket de hooks uma sessão religada ao daemon no boot recebe de
/// volta. Shell da grade: o do `claude` hospedado nele, se houver
/// ([`rebind_hosted_agent`]). Agente da grade (novo, review, conflito,
/// retomado — todos pelo [`spawn_prepared`]): o dela, sempre
/// ([`rebind_grid_agent`]). Do Orbit: nada aqui — quem religa é o run, que
/// sabe o nó: o agente de nó por [`rebind_orbit_agent`], o `claude`
/// digitado no nó Terminal por [`rebind_orbit_terminal`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRebind {
    HostedInShell,
    GridAgent,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn hook_rebind_for(
    kind: &SessionKind,
    owner: crate::session::SessionOwner,
    has_folder: bool,
) -> Option<HookRebind> {
    if owner == crate::session::SessionOwner::Orbit {
        return None;
    }
    match kind {
        SessionKind::Shell => Some(HookRebind::HostedInShell),
        SessionKind::Agent { .. } if has_folder => Some(HookRebind::GridAgent),
        _ => None,
    }
}

/// A pasta do agente da grade: a do worktree ou, fora de git, o cwd do spawn.
pub(crate) fn grid_agent_folder(session: &Session) -> Option<&Path> {
    session
        .worktree
        .as_ref()
        .map(|w| w.path.as_path())
        .or(session.cwd.as_deref())
}

/// D5: religa o socket de hooks de `session`, que acabou de voltar ligada ao
/// PTY vivo no daemon. `leader` é o pid do processo do PTY; `rows`, um
/// retrato dos processos tirado uma vez para o boot inteiro. Devolve se
/// religou.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn rebind_hooks(
    ctx: &AgentSessionCtx,
    session: &Session,
    leader: Option<u32>,
    rows: &[crate::agent::process_probe::ProcRow],
) -> Result<bool, String> {
    use crate::agent::process_probe::{detect_kind, find_agent};

    match hook_rebind_for(
        &session.kind,
        session.owner,
        grid_agent_folder(session).is_some(),
    ) {
        Some(HookRebind::HostedInShell) => {
            match leader.and_then(|pid| find_agent(pid, rows, &detect_kind)) {
                Some(agent) => rebind_hosted_agent(ctx, session.id, &agent, None),
                None => Ok(false),
            }
        }
        Some(HookRebind::GridAgent) => rebind_grid_agent(ctx, session).map(|()| true),
        None => Ok(false),
    }
}

/// D5: a sessão de agente da grade que seguiu viva no daemon volta a ouvir os
/// hooks no mesmo caminho, com o `HandlerCtx` que o [`spawn_prepared`] monta
/// — o `Stop` do turno que rodava no ⌘Q fecha o turno e avisa o Inbox.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rebind_grid_agent(ctx: &AgentSessionCtx, session: &Session) -> Result<(), String> {
    let SessionKind::Agent { runner } = &session.kind else {
        return Err("religar hooks de agente exige sessão de agente".into());
    };
    let folder = grid_agent_folder(session).ok_or("sessão de agente sem pasta")?;
    let root = session
        .repo_root
        .clone()
        .unwrap_or_else(|| folder.to_path_buf());
    rebind_agent_socket(ctx, session.id, runner, folder, root, None, None)
}

/// D5 fatia 3: o agente de um nó do Orbit religado ao daemon no boot volta a
/// ouvir os hooks no mesmo caminho, como o [`spawn_free_agent`] os ligou —
/// status, turno (o [`SharedTurnTail`] devolvido, de onde o run lê a fala
/// final) e as ferramentas do Orbit (`tools`: o MCP `orbit` e o `$BROWSER`
/// do agente falam por este socket, uma conexão por chamada).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn rebind_orbit_agent(
    ctx: &AgentSessionCtx,
    id: SessionId,
    runner: &AgentRunnerKind,
    cwd: &Path,
    tools: Option<crate::orbit::orchestrator::ToolHandler>,
) -> Result<SharedTurnTail, String> {
    // A mesma raiz que o `build_free_command` deu ao subir.
    let worktree_root = crate::repo::toplevel(cwd)
        .map(|top| crate::repo::canonicalize_or(&top))
        .unwrap_or_else(|| cwd.to_path_buf());
    let root = main_repo_root(&worktree_root);
    let tail = SharedTurnTail::default();
    rebind_agent_socket(
        ctx,
        id,
        runner,
        &worktree_root,
        root,
        Some(tail.clone()),
        tools,
    )?;
    Ok(tail)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rebind_agent_socket(
    ctx: &AgentSessionCtx,
    id: SessionId,
    runner: &AgentRunnerKind,
    worktree_root: &Path,
    root: PathBuf,
    turn_tail: Option<SharedTurnTail>,
    orbit_tools: Option<crate::orbit::orchestrator::ToolHandler>,
) -> Result<(), String> {
    let free = runs_free(runner);
    let socket_path = runtime_dir(id)?.join(HOOK_SOCKET_FILE);
    // O `HOME` do agente: o do env com que ele subiu (login shell no livre).
    let env: HashMap<String, String> = if free {
        crate::shell_path::login_shell_vars().unwrap_or_else(|| std::env::vars().collect())
    } else {
        std::env::vars().collect()
    };

    ctx.subagents.register_session(id);
    let handler_ctx = HandlerCtx {
        app: ctx.app.clone(),
        sessions: ctx.sessions.clone(),
        approvals: ctx.approvals.clone(),
        store: ctx.store.clone(),
        subagents: ctx.subagents.clone(),
        session_id: id,
        runner_kind: runner.clone(),
        worktree_root: worktree_root.to_path_buf(),
        repo_root: crate::worktree::main_repo_of(worktree_root)
            .map(|r| crate::repo::canonicalize_or(&r))
            .unwrap_or(root),
        agent_home: agent_home(&env),
        turn_settle: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        seen_transcript: Arc::new(Mutex::new(None)),
        observe_only: free,
        turn_tail,
        orbit_tools,
    };
    ctx.servers.shutdown(id);
    let server = HookServer::bind(
        &socket_path,
        Arc::new(move |event| handle_event(&handler_ctx, event)),
    )
    .map_err(|e| format!("socket de hooks: {e}"))?;
    ctx.servers.insert(id, server);
    Ok(())
}

/// D5: o agente hospedado (`claude` digitado no pane, [`prepare_hosted_agent`])
/// de uma sessão religada ao daemon no boot. O processo é o mesmo de antes do
/// ⌘Q e manda os hooks para o mesmo caminho; aqui o servidor volta a ouvir
/// ali, com o mesmo tratamento. O status segue do próximo hook (o `Stop` do
/// turno que estava rodando fecha o turno e avisa). Devolve se religou.
///
/// `orbit_tools`: o shell é o do nó Terminal do Orbit
/// ([`rebind_orbit_terminal`]), e o agente volta a falar com as ferramentas
/// dele, como no [`prepare_hosted_agent`]. `None` na grade.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rebind_hosted_agent(
    ctx: &AgentSessionCtx,
    id: SessionId,
    agent: &crate::agent::process_probe::DetectedAgent,
    orbit_tools: Option<crate::orbit::orchestrator::ToolHandler>,
) -> Result<bool, String> {
    use crate::agent::process_probe::{env_var, hosting_markers};

    let hosted = hosting_markers(agent.pid).0;
    let env_socket = env_var(agent.pid, "TYBA_HOOK_SOCKET");
    let Some(socket_path) = hosted_socket_to_rebind(id, hosted, env_socket.as_deref()) else {
        return Ok(false);
    };
    // Confere de novo que a pasta é privada e nossa antes de ouvir nela.
    runtime_dir(id)?;
    let cwd = crate::repo::process_cwd(agent.pid).ok_or("pasta do agente ilegível")?;
    let worktree_root = crate::repo::toplevel(&cwd)
        .map(|top| crate::repo::canonicalize_or(&top))
        .unwrap_or(cwd);
    let user_env: HashMap<String, String> = std::env::vars().collect();

    ctx.subagents.register_session(id);
    let handler_ctx = HandlerCtx {
        app: ctx.app.clone(),
        sessions: ctx.sessions.clone(),
        approvals: ctx.approvals.clone(),
        store: ctx.store.clone(),
        subagents: ctx.subagents.clone(),
        session_id: id,
        runner_kind: agent.kind.clone(),
        repo_root: main_repo_root(&worktree_root),
        agent_home: agent_home(&user_env),
        worktree_root,
        turn_settle: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        seen_transcript: Arc::new(Mutex::new(None)),
        observe_only: true,
        turn_tail: None,
        orbit_tools,
    };
    // Mesma ordem do `prepare_hosted_agent`: derruba antes de religar.
    ctx.servers.shutdown(id);
    let server = HookServer::bind(
        &socket_path,
        Arc::new(move |event| handle_event(&handler_ctx, event)),
    )
    .map_err(|e| format!("socket de hooks: {e}"))?;
    ctx.servers.insert(id, server);
    Ok(true)
}

/// D5: o `claude`/`codex` digitado no shell do nó Terminal do Orbit que o
/// boot religou ao daemon volta a ouvir os hooks, com as ferramentas do nó
/// (`tools`, as de [`crate::orbit::run::Runs::terminal_tools`]; sem elas no
/// Terminal de run já fechado). `leader` é o pid do shell. Devolve se havia
/// agente hospedado para religar.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn rebind_orbit_terminal(
    ctx: &AgentSessionCtx,
    id: SessionId,
    leader: Option<u32>,
    tools: Option<crate::orbit::orchestrator::ToolHandler>,
) -> Result<bool, String> {
    use crate::agent::process_probe::{detect_kind, find_agent, snapshot};
    let rows = snapshot();
    match leader.and_then(|pid| find_agent(pid, &rows, &detect_kind)) {
        Some(agent) => rebind_hosted_agent(ctx, id, &agent, tools),
        None => Ok(false),
    }
}

/// O que o Orbit pede para subir o agente de um nó.
pub struct FreeAgentSpec {
    pub runner: AgentRunnerKind,
    /// A pasta do workspace. Sem worktree.
    pub cwd: PathBuf,
    pub title: String,
    /// Vai como argumento inicial do CLI (`claude "<prompt>"`).
    pub prompt: String,
    /// Somado ao env do usuário (`TYBA_IN`/`TYBA_OUT`).
    pub extra_env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Nó de agente do Orbit: a sessão ganha o servidor MCP do Orbit
    /// (`tyba _orbit-mcp`) e o socket dela atende as ferramentas.
    pub orbit_tools: Option<crate::orbit::orchestrator::ToolHandler>,
    /// "Retomar" do nó ([`crate::orbit::resume`]): a conversa nativa que o
    /// CLI retoma (`claude --resume`/`codex resume`), sem prompt.
    pub resume: Option<String>,
}

/// O fim de turno como o hook do fio principal o viu. O status da sessão
/// guarda só um resumo curto; o Orbit precisa da fala inteira.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TurnTail {
    pub transcript_path: Option<PathBuf>,
    /// `last_assistant_message` do `Stop` (Codex): a fala final, sem settle.
    pub last_message: Option<String>,
    /// O turno acabou por erro da API (`StopFailure`).
    pub failure: Option<String>,
}

pub type SharedTurnTail = Arc<Mutex<TurnTail>>;

fn note_turn_tail(tail: &mut TurnTail, event: &HookEvent) {
    if event.agent_id.is_some() {
        return;
    }
    if let Some(path) = event
        .raw
        .get("transcript_path")
        .and_then(|p| p.as_str())
        .filter(|p| !p.is_empty())
    {
        tail.transcript_path = Some(PathBuf::from(path));
    }
    match event.hook_event_name.as_str() {
        // Stop com pendência não é fim de turno: ver [`StopOutcome::Pause`].
        "Stop" if stop_outcome(&event.raw) == StopOutcome::Pause => {}
        "Stop" => {
            if let Some(m) = event
                .raw
                .get("last_assistant_message")
                .and_then(|m| m.as_str())
            {
                tail.last_message = Some(m.to_string());
            }
        }
        "StopFailure" => {
            let error = crate::agent::usage::stop_failure_error(&event.raw);
            tail.failure =
                Some(crate::agent::usage::stop_failure_reason(error.as_deref()).to_string());
        }
        _ => {}
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) struct FreeCommand {
    pub(crate) cmd: portable_pty::CommandBuilder,
    worktree_root: PathBuf,
    /// Sempre `true`: o hook do nó só observa, como o do claude digitado.
    observe_only: bool,
}

/// Prompt que começa com `-` viraria flag do CLI. Um espaço na frente o
/// mantém posicional (commander e clap só tratam como opção o que começa
/// com `-`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prompt_arg(prompt: &str) -> String {
    if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    }
}

/// O prompt inicial no argv. Claude e Codex: posicional ([`prompt_arg`]).
/// OpenCode: o posicional dele é a pasta do projeto, então vai por
/// `--prompt=<texto>` — numa peça só, para um texto que começa com `-` não
/// virar flag. O TUI do `opencode` 1.17.13 submete o texto sozinho
/// (conferido no e2e do b6, PR 2: o turno roda sem Enter).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn initial_prompt_arg(kind: &AgentRunnerKind, prompt: &str) -> String {
    match kind {
        AgentRunnerKind::Opencode => format!("--prompt={prompt}"),
        _ => prompt_arg(prompt),
    }
}

/// O env do agente do nó: o do agente livre ([`free_agent_env`] — shell de
/// login, guarda-corpo de push, sem o que desligaria os hooks) mais o que o
/// nó pede, por cima.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn node_agent_env(
    free_env: HashMap<String, String>,
    extra: &[(String, String)],
) -> HashMap<String, String> {
    let mut env = free_env;
    for (k, v) in extra {
        env.insert(k.clone(), v.clone());
    }
    // O extra vem depois do `free_agent_env`: o que desligaria os hooks (e o
    // guarda-corpo) sai de novo aqui.
    for key in crate::agent::claude_cli::HOOK_DISABLING_ENV {
        env.remove(*key);
    }
    env
}

/// O argv/env do agente livre do Orbit, sem `AppHandle` (testável): hooks
/// de observação, prompt como argumento, `Sandbox` passthrough.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_free_command(
    runner: &dyn AgentRunner,
    cwd: &Path,
    env: &HashMap<String, String>,
    hook_setup: &HookSetup,
    socket_path: &Path,
    runtime: &Path,
    exe: &Path,
    prompt: &str,
    mcp_args: &[String],
    resume: Option<&str>,
) -> Result<FreeCommand, String> {
    use crate::sandbox::Sandbox;

    // A última porta antes do argv: o id veio do disco (run gravado).
    if resume.is_some_and(|id| !crate::agent::conversation::is_plausible(id)) {
        return Err("id de conversa inválido para retomar".into());
    }
    let worktree_root = crate::repo::toplevel(cwd)
        .map(|top| crate::repo::canonicalize_or(&top))
        .unwrap_or_else(|| cwd.to_path_buf());
    let mut cmd = runner.build_command(cwd, env, hook_setup, resume, None);
    // O servidor MCP do Orbit (só no orquestrador) antes do prompt.
    for arg in mcp_args {
        cmd.arg(arg);
    }
    if !prompt.is_empty() {
        cmd.arg(initial_prompt_arg(&runner.kind(), prompt));
    }
    cmd.env("TYBA_HOOK_SOCKET", socket_path);
    cmd.env("TYBA_JAILED", "0");
    let spec = passthrough_spec(cwd, runtime, socket_path, exe);
    let cmd = crate::sandbox::passthrough::PassthroughSandbox.wrap(cmd, &spec)?;
    Ok(FreeCommand {
        cmd,
        worktree_root,
        observe_only: true,
    })
}

/// Agente de um nó do Orbit: **livre e observado**, igual ao claude
/// digitado ([`prepare_hosted_agent`]) — sem jaula, env do usuário, hooks de
/// observação com o guarda-corpo do `PreToolUse` (`tyba _hook --observe`),
/// subagentes registrados —, mas subido direto pelo core, na pasta do
/// workspace, sem worktree. Claude e Codex (o Codex pelas `--config` de
/// [`crate::agent::codex_hooks`], com o mesmo hook observador).
///
/// Devolve também o [`SharedTurnTail`], de onde o Orbit lê a fala final.
/// No `on_exit` o próprio spawn desfaz o que montou (servidor de hooks,
/// subagentes, prompt nativo pendente) antes de chamar o do chamador.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn spawn_free_agent(
    ctx: &AgentSessionCtx,
    spec: FreeAgentSpec,
    on_exit: impl FnOnce(SessionId) + Send + 'static,
) -> Result<(Session, SharedTurnTail), String> {
    let id = SessionId::new_v4();
    let runtime = runtime_dir(id)?;
    let socket_path = runtime.join(HOOK_SOCKET_FILE);
    if socket_path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err("path do socket de hooks excede o limite do sistema".into());
    }

    let runner = build_runner(&spec.runner)?;
    let exe = std::env::current_exe().map_err(|e| format!("exe do Tyba: {e}"))?;
    let hook_cmd = observer_hook_command(&exe);
    let base = crate::shell_path::login_shell_vars().unwrap_or_else(|| std::env::vars().collect());
    // O agente do Orbit não tem aba nem escolha: Automático, pela pasta.
    let profile = ctx.sessions.account_profile_for(
        &crate::session::ProfileMode::Auto,
        &agent_profile_folder(&spec.cwd),
    );
    let profile_env = profile.as_ref().map(|p| {
        crate::account_profile::shared::prepare(p, &|k| {
            crate::account_profile::shared::env_lookup(&base, k, cfg!(windows))
        });
        crate::account_profile::env::profile_env(p, &|k| base.get(k).cloned())
    });
    let mut env = node_agent_env(
        free_agent_env(
            base,
            crate::shell_path::agent_path(),
            crate::session::nested_guard_wrapper(),
            git_hooks_for_session(&ctx.app, id).as_deref(),
            profile_env.as_ref(),
        ),
        &spec.extra_env,
    );
    // Agente do Orbit: o `$BROWSER` abre no navegador do canvas ligado a ele
    // por `controla` (`tyba _orbit-open`), nunca no navegador do sistema.
    if spec.orbit_tools.is_some() {
        let shim = crate::orbit::mcp::write_open_shim(&runtime, &exe)?;
        env.insert("BROWSER".into(), shim.to_string_lossy().into_owned());
        // O `open` do macOS ignora `$BROWSER`: um `open` na frente do PATH
        // manda `open <url>` para o mesmo caminho; o resto vai intacto.
        #[cfg(target_os = "macos")]
        {
            let bin = crate::orbit::mcp::write_open_cmd_shim(&runtime, &exe)?;
            let path = match env.get("PATH") {
                Some(p) if !p.is_empty() => format!("{}:{p}", bin.display()),
                _ => bin.display().to_string(),
            };
            env.insert("PATH".into(), path);
        }
    }
    if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
        let settings = with_tyba_theme(
            &ctx.app,
            observer_session_settings(
                &hook_cmd,
                session_statusline(&exe, &env, &[&spec.cwd, &main_repo_root(&spec.cwd)]),
            ),
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            agent_home(&env),
        );
        let settings_body = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("settings de hooks: {e}"))?;
        crate::session::write_private(&runtime, HOOK_SETTINGS_FILE, &settings_body)
            .map_err(|e| format!("escrita dos settings de hooks: {e}"))?;
    }
    // OpenCode: o plugin dos hooks, pelo `OPENCODE_CONFIG_CONTENT` do env.
    if matches!(runner.kind(), AgentRunnerKind::Opencode) {
        crate::agent::opencode_hooks::prepare(&mut env, &exe)?;
    }
    let hook_setup = HookSetup {
        settings_path: runtime.join(HOOK_SETTINGS_FILE),
        hook_command: hook_cmd,
    };
    // Agente do Orbit: o servidor MCP é este binário, falando pelo socket
    // desta sessão. O `--mcp-config` do Claude vai num arquivo 0600 no
    // runtime dir.
    let mcp_args = match &spec.orbit_tools {
        Some(tools) => {
            use crate::orbit::mcp;
            if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
                let config = mcp::claude_config(&exe, &socket_path, tools.can_create);
                let body = serde_json::to_string_pretty(&config)
                    .map_err(|e| format!("config do MCP do Orbit: {e}"))?;
                crate::session::write_private(&runtime, mcp::CLAUDE_CONFIG_FILE, &body)
                    .map_err(|e| format!("escrita da config do MCP do Orbit: {e}"))?;
            }
            mcp::agent_args(
                &runner.kind(),
                &exe,
                &socket_path,
                &runtime.join(mcp::CLAUDE_CONFIG_FILE),
                tools.can_create,
            )
        }
        None => Vec::new(),
    };

    let FreeCommand {
        cmd,
        worktree_root,
        observe_only,
    } = build_free_command(
        runner.as_ref(),
        &spec.cwd,
        &env,
        &hook_setup,
        &socket_path,
        &runtime,
        &exe,
        &spec.prompt,
        &mcp_args,
        spec.resume.as_deref(),
    )?;

    ctx.subagents.register_session(id);
    let tail = SharedTurnTail::default();
    let handler_ctx = HandlerCtx {
        app: ctx.app.clone(),
        sessions: ctx.sessions.clone(),
        approvals: ctx.approvals.clone(),
        store: ctx.store.clone(),
        subagents: ctx.subagents.clone(),
        session_id: id,
        runner_kind: runner.kind(),
        repo_root: main_repo_root(&worktree_root),
        agent_home: agent_home(&env),
        worktree_root: worktree_root.clone(),
        turn_settle: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        seen_transcript: Arc::new(Mutex::new(None)),
        observe_only,
        turn_tail: Some(tail.clone()),
        orbit_tools: spec.orbit_tools.clone(),
    };
    let server = HookServer::bind(
        &socket_path,
        Arc::new(move |event| handle_event(&handler_ctx, event)),
    )
    .map_err(|e| format!("socket de hooks: {e}"))?;
    ctx.servers.insert(id, server);

    let (app, servers, subagents, store) = (
        ctx.app.clone(),
        ctx.servers.clone(),
        ctx.subagents.clone(),
        ctx.store.clone(),
    );
    let teardown = move |id: SessionId| {
        servers.shutdown(id);
        subagents.remove_session(&app, id);
        let _ = store.deny_pending_inferred_for_session(&id.to_string(), now_ms());
        on_exit(id);
    };
    let repo_root = crate::repo::toplevel(&spec.cwd).map(|r| crate::repo::canonicalize_or(&r));
    ctx.sessions.mark_profile(
        id,
        crate::session::ProfileMark {
            profile: profile.as_ref().map(|p| p.to_ref()),
            login_for: None,
            profile_mode: crate::session::ProfileMode::Auto,
            follows_cd: false,
        },
    );
    let session = ctx
        .sessions
        .spawn_session(
            ctx.app.clone(),
            &ctx.pty_pool,
            id,
            cmd,
            SessionKind::Agent {
                runner: runner.kind(),
            },
            spec.title,
            repo_root,
            None,
            None,
            spec.cols,
            spec.rows,
            // O agente livre é sempre de um nó do Orbit: nunca vai ao banco.
            crate::session::SessionOwner::Orbit,
            teardown,
        )
        .map_err(|e| {
            ctx.servers.shutdown(id);
            ctx.subagents.remove_session(&ctx.app, id);
            e.to_string()
        })?;
    Ok((session, tail))
}

/// Sobe o agente de novo na conversa nativa que a sessão morta deixou no disco.
///
/// **Nunca automático.** Só chega aqui por clique explícito: retomar levanta um
/// processo com contexto que pode voltar a agir, e ação de agente não começa sem
/// intenção humana — por isso o `resume_startup` continua devolvendo a sessão de
/// agente morta, e o convite é do dono aceitar ou não.
///
/// Reaproveita o **mesmo `SessionId`**: é a mesma conversa, e é o que faz o pane
/// restaurado voltar a viver onde está, sem o layout ter de reapontar nada.
///
/// Falha fechado. Sem id de conversa, sem runner que saiba retomar, sem binário
/// ou sem a pasta, devolve `Err` e nada sobe — um agente meio retomado seria
/// pior que nenhum.
pub fn resume_agent_session(
    ctx: &AgentSessionCtx,
    session: &Session,
    cols: u16,
    rows: u16,
    on_exit: impl FnOnce(SessionId) + Send + 'static,
) -> Result<Session, String> {
    let target = resume_target(session)?;
    let runner = build_runner(&target.runner_kind)?;
    let place = resume_place(session.worktree.as_ref(), &target.path)?;
    let task = place.default_task();
    let opts = CreateSessionOpts {
        kind: session.kind.clone(),
        title: Some(session.title.clone()),
        cwd: Some(target.path.clone()),
        cols,
        rows,
        worktree_task: None,
        attach_existing: true,
        shell: None,
        inherit_cwd_from: None,
        initial_prompt: None,
        agent_model: None,
        agent_command: None,
        prepared_worktree: None,
        account_profile: None,
        profile_mode: None,
    };
    spawn_prepared(
        ctx,
        session.id,
        opts,
        runner,
        place,
        task,
        Some(target.conversation_id),
        on_exit,
    )
}

struct ResumeTarget {
    runner_kind: AgentRunnerKind,
    conversation_id: String,
    path: PathBuf,
}

/// Tudo que retomar exige, ou o motivo de não dar. Chamado tanto pelo
/// [`resume_agent_session`] quanto pelo [`can_resume`], para que o convite na
/// tela e o que acontece no clique respondam à MESMA pergunta.
fn resume_target(session: &Session) -> Result<ResumeTarget, String> {
    let SessionKind::Agent {
        runner: runner_kind,
    } = session.kind.clone()
    else {
        return Err("retomar conversa só vale para sessão de agente".into());
    };
    let conversation_id = session
        .agent_conversation_id
        .clone()
        .filter(|id| crate::agent::conversation::is_plausible(id))
        .ok_or("a sessão não tem conversa nativa registrada")?;
    // `build_runner` recusa runner custom e binário fora do PATH — as duas
    // razões pelas quais o clique falharia depois de o convite ter aparecido.
    if !build_runner(&runner_kind)?.resumes_conversations() {
        return Err("este runner não retoma conversa por id".into());
    }
    let path = session
        .worktree
        .as_ref()
        .map(|w| w.path.clone())
        .or_else(|| session.cwd.clone())
        .ok_or("a sessão não guarda a pasta em que rodava")?;
    if !path.is_dir() {
        return Err("a pasta da sessão não existe mais".into());
    }
    Ok(ResumeTarget {
        runner_kind,
        conversation_id,
        path,
    })
}

/// Se o convite de retomar deve aparecer. Falso é o silêncio da decisão 3:
/// convite que leva a erro é pior que ausência de convite.
pub fn can_resume(session: &Session) -> bool {
    resume_target(session).is_ok()
}

fn build_runner(kind: &AgentRunnerKind) -> Result<Box<dyn AgentRunner>, String> {
    let runner: Box<dyn AgentRunner> = match kind {
        AgentRunnerKind::ClaudeCode => Box::new(ClaudeCodeRunner),
        AgentRunnerKind::Codex => Box::new(CodexRunner),
        // Toda sessão de agente (grade, review, Orbit, retomar) passa por
        // aqui: o OpenCode não abre até a liberação (b6, PR 3).
        AgentRunnerKind::Opencode if !crate::orbit::OPENCODE_RELEASED => {
            return Err(crate::orbit::OPENCODE_NOT_RELEASED.into());
        }
        AgentRunnerKind::Opencode => Box::new(OpencodeRunner),
        AgentRunnerKind::Custom(_) => {
            return Err("runner custom disponível em fase futura".into());
        }
    };
    if !crate::agent::binary_available(kind) {
        let binary = crate::agent::runner_binary(kind).unwrap_or("?");
        return Err(format!("binário `{binary}` não encontrado no PATH"));
    }
    Ok(runner)
}

fn apply_git_overrides(env: &mut HashMap<String, String>) {
    let overrides = [("commit.gpgsign", "false"), ("tag.gpgsign", "false")];
    env.insert("GIT_CONFIG_COUNT".into(), overrides.len().to_string());
    for (i, (key, value)) in overrides.iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{i}"), (*key).into());
        env.insert(format!("GIT_CONFIG_VALUE_{i}"), (*value).into());
    }
}

fn default_data_dir(env: &HashMap<String, String>, home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = env;
        home.join("Library/Application Support")
            .join(crate::profile::IDENTIFIER)
    }
    #[cfg(not(target_os = "macos"))]
    {
        env.get("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
            .join(crate::profile::IDENTIFIER)
    }
}

/// `HOME` que o agente recebe (o mesmo que `sandbox_spec` exige): é de onde o
/// Claude da sessão lê `~/.claude`.
/// O `statusLine` da sessão: o `tyba _statusline`, carregando a statusline
/// efetiva do usuário (lida do `HOME` do agente e das pastas do projeto) para
/// que ela continue aparecendo — ver [`crate::agent::statusline`].
fn session_statusline(
    exe: &Path,
    env: &HashMap<String, String>,
    project_dirs: &[&Path],
) -> serde_json::Value {
    let home = agent_home(env);
    let user = crate::agent::statusline::read_user_statusline(home.as_deref(), project_dirs);
    crate::agent::statusline::statusline_settings(exe, user.as_ref())
}

/// O `--settings` do claude com o tema efetivo do TYBA, quando a pessoa não
/// escolheu um no Claude Code ([`crate::agent::hooks_settings::claude_theme`]).
/// Os hooks ficam exatamente os mesmos: o tema é só uma chave a mais.
fn with_tyba_theme(
    app: &AppHandle,
    settings: serde_json::Value,
    config_dir: Option<&str>,
    home: Option<PathBuf>,
) -> serde_json::Value {
    let Some(home) = home.or_else(crate::ssh::home_dir) else {
        return settings;
    };
    // Relativo ou vazio: o claude não usaria contra o cwd do core; vale `~`
    // (o mesmo filtro de `credentials::claude_config_dir`).
    let config_dir = config_dir.map(Path::new).filter(|p| p.is_absolute());
    let light = crate::theme::tyba_is_light(app);
    let theme = crate::agent::hooks_settings::claude_theme(config_dir, &home, light);
    crate::agent::hooks_settings::with_claude_theme(settings, theme)
}

fn agent_home(env: &HashMap<String, String>) -> Option<PathBuf> {
    env.get("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

/// O modo de perfil de um agente aberto pelo TYBA e o modo pelo qual o
/// perfil dele se resolve agora. Retomar (`existing`) mantém o modo da
/// sessão e o perfil efetivo que ela tinha — a conversa mora na pasta de
/// config dele. Sessão nova: a ordem de [`crate::session::decide_profile_mode`]
/// (sem split: agente não herda de pane).
fn agent_profile_mode(
    existing: Option<&Session>,
    core: Option<&crate::session::ProfilePick>,
    requested: Option<crate::session::ProfileMode>,
) -> (crate::session::ProfileMode, crate::session::ProfileMode) {
    match existing {
        Some(s) => (
            s.profile_mode.clone(),
            crate::session::ProfileMode::Manual {
                id: s.profile.as_ref().map(|p| p.id.clone()),
            },
        ),
        None => {
            let mode = crate::session::decide_profile_mode(core, requested, None);
            (mode.clone(), mode)
        }
    }
}

/// O env de perfil que o `claude`/`codex` digitado num pane recebe por cima
/// do env do shell. Só no Automático: o perfil sai da pasta do processo
/// (`target`, resolvido pela cwd do kernel), não de `Session.profile`. Se ele
/// é o que o shell já tem (`effective`), nada; se é outro, desfaz o efetivo
/// (de volta aos valores do env de login, `base`) e aplica o novo. Manual:
/// o shell já tem o perfil fixo, nada.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hosted_profile_env(
    mode: &crate::session::ProfileMode,
    effective: Option<&crate::account_profile::AccountProfile>,
    effective_id: Option<&str>,
    target: Option<&crate::account_profile::AccountProfile>,
    base: &HashMap<String, String>,
) -> Option<crate::account_profile::env::ProfileEnv> {
    use crate::account_profile::env::{profile_env, ProfileEnv, PROFILE_VAR, SET_NAMES, UNSET};
    if *mode != crate::session::ProfileMode::Auto || target.map(|p| p.id.as_str()) == effective_id {
        return None;
    }
    let lookup = |k: &str| base.get(k).cloned();
    // O que o perfil efetivo pôs no shell; perfil apagado desde então, os
    // nomes fixos de todo perfil.
    let previous: Vec<String> = match (effective, effective_id) {
        (Some(p), _) => {
            let env = profile_env(p, &lookup);
            env.set
                .into_iter()
                .map(|(k, _)| k)
                .chain(env.unset)
                .collect()
        }
        (None, Some(_)) => SET_NAMES
            .iter()
            .chain([PROFILE_VAR].iter())
            .chain(UNSET.iter())
            .map(|s| s.to_string())
            .collect(),
        (None, None) => Vec::new(),
    };
    let mut out = ProfileEnv::default();
    for name in previous {
        match base.get(&name) {
            Some(v) => out.set.push((name, v.clone())),
            None => out.unset.push(name),
        }
    }
    if let Some(p) = target {
        let env = profile_env(p, &lookup);
        let touched: Vec<&str> = env
            .set
            .iter()
            .map(|(k, _)| k.as_str())
            .chain(env.unset.iter().map(String::as_str))
            .collect();
        out.set.retain(|(k, _)| !touched.contains(&k.as_str()));
        out.unset.retain(|k| !touched.contains(&k.as_str()));
        out.set.extend(env.set);
        out.unset.extend(env.unset);
    }
    Some(out)
}

/// Põe o env de perfil no plano do agente hospedado. O que o TYBA já põe no
/// plano vence: o perfil nunca troca hook, socket nem guarda-corpo (e o
/// cliente reaplica o guarda-corpo depois, em `hosted_child_env`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn plan_with_profile(
    mut plan: crate::hook_ipc::channel::HostedPlan,
    profile: &crate::account_profile::env::ProfileEnv,
) -> crate::hook_ipc::channel::HostedPlan {
    let ours =
        |k: &str| plan.env.iter().any(|(n, _)| n == k) || plan.env_remove.iter().any(|n| n == k);
    let set: Vec<(String, String)> = profile
        .set
        .iter()
        .filter(|(k, _)| !ours(k))
        .cloned()
        .collect();
    let unset: Vec<String> = profile.unset.iter().filter(|k| !ours(k)).cloned().collect();
    plan.env.extend(set);
    plan.env_remove.extend(unset);
    plan
}

/// A pasta que decide o perfil do agente: a pedida, e o repo só quando ela é
/// um worktree gerenciado pelo TYBA. Nunca o `--git-common-dir` de uma pasta
/// qualquer: um `~/.git` de dotfiles levaria a sessão para perfil nenhum, e
/// um `.git` com `gitdir:` para o perfil de outra pasta.
fn agent_profile_folder(requested: &Path) -> PathBuf {
    crate::account_profile::resolve::folder_for(requested, None)
}

/// Raiz do repositório principal de `path` (worktree ou checkout). Fora de um
/// repositório git, a própria pasta.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main_repo_root(path: &Path) -> PathBuf {
    crate::worktree::main_repo_of(path)
        .map(|r| crate::repo::canonicalize_or(&r))
        .unwrap_or_else(|_| path.to_path_buf())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sandbox_spec(
    runner: &dyn AgentRunner,
    env: &HashMap<String, String>,
    root: &Path,
    worktree: &Path,
    runtime: &Path,
    socket_path: &Path,
    exe: &Path,
    conversation: Option<&str>,
) -> Result<SandboxSpec, String> {
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or("HOME indisponível — sandbox exige a home do usuário")?;
    // M7: a jaula não depende de git. Os dirs do git só entram quando o
    // repositório é DESTA jaula (toplevel dentro de `root` ou do worktree da
    // sessão); pasta sem git, ou um repo maior que a jaula (o `~/.git` vazio
    // que faz a home inteira virar toplevel), usa um gitdir inerte no runtime
    // privado da sessão — mesmo padrão do LSP — e nunca concede escrita num
    // `.git` fora da jaula.
    let inside = |top: &Path| {
        let top = crate::repo::canonicalize_or(top);
        top.starts_with(crate::repo::canonicalize_or(root))
            || top.starts_with(crate::repo::canonicalize_or(worktree))
    };
    let git_dirs = match crate::repo::toplevel(worktree) {
        Some(top) if inside(&top) => crate::worktree::resolved_git_dirs(worktree)?,
        _ => {
            let inert = runtime.join(".no-git");
            crate::worktree::WorktreeGitDirs {
                git_dir: inert.clone(),
                common_dir: inert,
            }
        }
    };
    let mut exec_path_dirs: Vec<PathBuf> =
        std::env::split_paths(&crate::shell_path::agent_path()).collect();
    if let Some(parent) = crate::agent::resolved_binary(&runner.kind())
        .as_deref()
        .and_then(Path::parent)
    {
        exec_path_dirs.push(parent.to_path_buf());
    }
    let mut agent = runner.sandbox_access(&home, worktree);
    if let Some(id) = conversation.filter(|id| crate::agent::conversation::is_plausible(id)) {
        let own = runner.conversation_access(&home, id);
        agent.read.extend(own.read);
        agent.write.extend(own.write);
    }
    // Config quebrado ou recusado não impede a sessão: sem o `read_allow` a
    // jaula só fica mais fechada. O toast do mesmo arquivo já sai pelo
    // ConfigManager; aqui basta o log.
    let read_allow_extra = match crate::user_config::load(&home) {
        Ok(c) => c.sandbox_read_allow,
        Err(e) => {
            eprintln!("[tyba] sandbox: sessão sem o read_allow do usuário ({e})");
            Vec::new()
        }
    };
    let tyba_data_dir = std::env::var_os("TYBA_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_data_dir(env, &home));
    Ok(SandboxSpec {
        writable_root: worktree.to_path_buf(),
        readable_root: root.to_path_buf(),
        allow_network: runner.needs_network(),
        repo_git_dir: git_dirs.common_dir,
        worktree_git_dir: git_dirs.git_dir,
        runtime_dir: runtime.to_path_buf(),
        hook_socket: socket_path.to_path_buf(),
        tyba_exe: crate::repo::canonicalize_or(exe),
        tyba_data_dir,
        home,
        tmpdir: env.get("TMPDIR").map(PathBuf::from),
        exec_path_dirs,
        agent,
        read_allow_extra,
        data_dir_reads: vec![],
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_prepared(
    ctx: &AgentSessionCtx,
    id: SessionId,
    opts: CreateSessionOpts,
    runner: Box<dyn AgentRunner>,
    place: AgentPlace,
    task: String,
    resume: Option<String>,
    on_exit: impl FnOnce(SessionId) + Send + 'static,
) -> Result<Session, String> {
    let AgentPlace {
        cwd,
        repo_root,
        worktree,
    } = place;
    // Fora de git, a raiz é a própria pasta.
    let root = repo_root.clone().unwrap_or_else(|| cwd.clone());
    let free = runs_free(&runner.kind());
    let runtime = runtime_dir(id)?;
    let socket_path = runtime.join(HOOK_SOCKET_FILE);
    if socket_path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err("path do socket de hooks excede o limite do sistema".into());
    }

    let exe = std::env::current_exe().map_err(|e| format!("exe do Tyba: {e}"))?;
    let hook_cmd = if free {
        observer_hook_command(&exe)
    } else {
        hook_command(&exe)
    };
    let hook_setup = HookSetup {
        settings_path: runtime.join(HOOK_SETTINGS_FILE),
        hook_command: hook_cmd,
    };

    let user_env: HashMap<String, String> = std::env::vars().collect();
    // Perfil de conta, só no agente livre (o runner custom é o modo de jaula,
    // com env por allowlist). Retomar é a mesma sessão: o perfil que ela já
    // tinha, e o modo dela. Sessão nova: o modo pedido (o webview manda o
    // da aba), senão Automático, pela pasta pedida.
    let (profile_mode, resolve_by) = agent_profile_mode(
        ctx.sessions.get(id).as_ref(),
        opts.account_profile.as_ref(),
        opts.profile_mode.clone(),
    );
    let profile = free
        .then(|| {
            ctx.sessions.account_profile_for(
                &resolve_by,
                &agent_profile_folder(&crate::session::resolve_cwd(opts.cwd.as_deref())),
            )
        })
        .flatten();
    let base = if free {
        crate::shell_path::login_shell_vars().unwrap_or_else(|| user_env.clone())
    } else {
        user_env.clone()
    };
    let profile_env = profile.as_ref().map(|p| {
        crate::account_profile::shared::prepare(p, &|k| {
            crate::account_profile::shared::env_lookup(&base, k, cfg!(windows))
        });
        crate::account_profile::env::profile_env(p, &|k| base.get(k).cloned())
    });
    let mut env = if free {
        free_agent_env(
            base,
            crate::shell_path::agent_path(),
            crate::session::nested_guard_wrapper(),
            git_hooks_for_session(&ctx.app, id).as_deref(),
            profile_env.as_ref(),
        )
    } else {
        let config = consented_config(&ctx.store, &root);
        let mut env = crate::repo_config::agent_env(config.as_ref(), &user_env);
        apply_git_overrides(&mut env);
        env
    };
    // O `--settings` vem depois do env: o tema do TYBA olha o
    // `CLAUDE_CONFIG_DIR` que o claude vai receber (o do perfil, se houver).
    if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
        let status_line = session_statusline(&exe, &std::env::vars().collect(), &[&cwd, &root]);
        let settings = if free {
            observer_session_settings(&hook_setup.hook_command, status_line)
        } else {
            claude_session_settings(&hook_setup.hook_command, status_line)
        };
        let settings = with_tyba_theme(
            &ctx.app,
            settings,
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            agent_home(&env),
        );
        let settings_body = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("settings de hooks: {e}"))?;
        crate::session::write_private(&runtime, HOOK_SETTINGS_FILE, &settings_body)
            .map_err(|e| format!("escrita dos settings de hooks: {e}"))?;
    }
    if matches!(runner.kind(), AgentRunnerKind::Opencode) {
        crate::agent::opencode_hooks::prepare(&mut env, &exe)?;
    }

    let command_args = match opts.agent_command.as_deref() {
        Some(line) => {
            crate::agent::command_words::agent_args(&runner.kind(), line).map_err(|e| e.json())?
        }
        None => Vec::new(),
    };
    let mut cmd = runner.build_command(
        &cwd,
        &env,
        &hook_setup,
        resume.as_deref(),
        opts.agent_model.as_deref(),
    );
    // Argumentos do "Comando do agente": argv, nunca por shell.
    cmd.args(&command_args);
    // M5 do claude-monitor: a jaula só libera o `file-history/<sessão>` da
    // conversa desta sessão, então o id precisa ser conhecido no spawn. Retomar
    // já o traz; conversa nova do Claude ganha um UUID nosso via
    // `--session-id` (gerado aqui, nunca vindo de fora).
    let pinned = (resume.is_none() && matches!(runner.kind(), AgentRunnerKind::ClaudeCode))
        .then(|| uuid::Uuid::new_v4().to_string());
    if let Some(id) = &pinned {
        cmd.arg("--session-id");
        cmd.arg(id);
    }
    let conversation = resume.as_deref().or(pinned.as_deref());
    cmd.env("TYBA_HOOK_SOCKET", &socket_path);
    // Entrega B (§5.2): setado pra TODA sessão de agente, sem branch por
    // runner — bônus por construção (gh/vercel login também passam a
    // funcionar); só o fluxo do Claude está sob a promessa. Falha silenciosa
    // aqui é aceitável (fs quebrado no runtime_dir já quebraria a sessão em
    // outro lugar) e não piora nada: sem BROWSER, o Claude só volta a cair no
    // fallback de tela de hoje.
    if let Ok(shim) = crate::agent::browser_bridge::write_browser_shim(&runtime, &exe) {
        crate::agent::browser_bridge::set_browser_env(&mut cmd, &shim);
    }
    // Spike da proposta 13: qualquer retorno de erro daqui até o spawn do TUI
    // derruba o app-server que o `attach` (abaixo) tenha subido.
    #[cfg(unix)]
    let observer_guard = crate::agent::codex_app_server::StopGuard::new(id);
    // Camada A do Windows (Opção B): a jaula se aplica no spawn (token + ConPTY),
    // não por `wrap`. `jailed_spawner` devolve `Some` só no Windows; mac/linux
    // seguem reescrevendo argv via `wrap` e `jail` fica `None`.
    let (cmd, jail) = if free {
        // Avisos de credencial e o preflight de login não são da jaula: valem
        // para o agente livre também (o diagnóstico da jaula fica de fora).
        #[cfg(target_os = "linux")]
        if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
            let home = env.get("HOME").map(PathBuf::from).unwrap_or_default();
            crate::agent::credentials::emit_warnings(&ctx.app, id, &env, &home, None, &ctx.store);
        }
        if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
            crate::agent::auth_preflight::spawn_preflight(
                ctx.app.clone(),
                id,
                crate::agent::resolved_binary(&AgentRunnerKind::ClaudeCode),
                env.clone(),
            );
        }
        // Sem jaula, mas pela trait `Sandbox` (princípio 2): o passthrough.
        use crate::sandbox::Sandbox;
        let spec = passthrough_spec(&cwd, &runtime, &socket_path, &exe);
        // Spike da proposta 13, atrás de flag desligada por padrão: o Codex
        // sobre o `codex app-server`, com o core como cliente só de leitura.
        // Desligada (ou não-Codex), `attach` devolve o `cmd` intacto.
        #[cfg(unix)]
        let cmd = {
            let on = matches!(runner.kind(), AgentRunnerKind::Codex)
                && codex_app_server_enabled(&ctx.app);
            let mut cmd = cmd;
            if on {
                // O app-server copia o env do TUI e sobe antes dele: o env do
                // spawn do pane entra já aqui (o `spawn_session` o reaplica
                // com o mesmo token).
                ctx.sessions.apply_spawn_env(&mut cmd, id);
            }
            crate::agent::codex_app_server::attach(on, id, cmd, &runtime, |c| {
                crate::sandbox::passthrough::PassthroughSandbox.wrap(c, &spec)
            })
        };
        (
            crate::sandbox::passthrough::PassthroughSandbox.wrap(cmd, &spec)?,
            None,
        )
    } else if runner.self_sandboxes() {
        (cmd, None)
    } else {
        let sandbox = crate::sandbox::platform_sandbox()?;
        let spec = sandbox_spec(
            runner.as_ref(),
            &env,
            &root,
            &cwd,
            &runtime,
            &socket_path,
            &exe,
            conversation,
        )?;
        // Entrega B: só no Linux, só pro Claude Code — é onde a credencial
        // depende da inversão da política (§2). Nunca bloqueia o spawn (§6).
        #[cfg(target_os = "linux")]
        if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
            crate::agent::credentials::emit_warnings(
                &ctx.app,
                id,
                &env,
                &spec.home,
                Some(&spec),
                &ctx.store,
            );
        }
        // Entrega C, mecanismo 1 (preflight): mesmo ponto/condição do
        // `emit_warnings` acima, mas CROSS-PLATFORM (sem `cfg(linux)`) — a
        // ausência de login não é um problema só da jaula do Linux — e
        // ASSÍNCRONO: `spawn_preflight` devolve na hora, o trabalho de
        // verdade corre numa thread à parte e nunca atrasa a subida da
        // sessão (P3 do contrato de cobertura).
        //
        // Review de segurança round 2, REQUERIDO: SEM `worktree.path` aqui
        // -- o probe roda fora da jaula, e apontar o cwd pra área
        // não-confiável do repo seria exposição desnecessária de um
        // processo sem sandbox a config de projeto que o dono pode não ter
        // escrito. `spawn_preflight` resolve o próprio cwd neutro por
        // dentro (`neutral_preflight_cwd`); não recebe mais o worktree.
        if matches!(runner.kind(), AgentRunnerKind::ClaudeCode) {
            crate::agent::auth_preflight::spawn_preflight(
                ctx.app.clone(),
                id,
                crate::agent::resolved_binary(&AgentRunnerKind::ClaudeCode),
                env.clone(),
            );
        }
        match sandbox.jailed_spawner(&spec)? {
            Some(spawner) => (cmd, Some(spawner)),
            None => (sandbox.wrap(cmd, &spec)?, None),
        }
    };

    ctx.subagents.register_session(id);
    let handler_ctx = HandlerCtx {
        app: ctx.app.clone(),
        sessions: ctx.sessions.clone(),
        approvals: ctx.approvals.clone(),
        store: ctx.store.clone(),
        subagents: ctx.subagents.clone(),
        session_id: id,
        runner_kind: runner.kind(),
        worktree_root: cwd.clone(),
        repo_root: crate::worktree::main_repo_of(&cwd)
            .map(|r| crate::repo::canonicalize_or(&r))
            .unwrap_or_else(|_| root.clone()),
        agent_home: agent_home(&env),
        turn_settle: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        seen_transcript: Arc::new(Mutex::new(None)),
        observe_only: free,
        turn_tail: None,
        orbit_tools: None,
    };
    let server = HookServer::bind(
        &socket_path,
        Arc::new(move |event| handle_event(&handler_ctx, event)),
    )
    .map_err(|e| format!("socket de hooks: {e}"))?;
    ctx.servers.insert(id, server);

    let title = opts.title.clone().unwrap_or_else(|| task.clone());
    // O observador do app-server (spike da proposta 13) morre com a sessão.
    // Sem observador registrado, `stop` é no-op.
    let on_exit = move |sid: SessionId| {
        #[cfg(unix)]
        crate::agent::codex_app_server::stop(sid);
        on_exit(sid)
    };
    ctx.sessions.mark_profile(
        id,
        crate::session::ProfileMark {
            profile: profile.as_ref().map(|p| p.to_ref()),
            login_for: None,
            profile_mode,
            follows_cd: false,
        },
    );
    // O id da conversa não é repassado aqui: `spawn_session` o herda da sessão
    // que ocupava este `SessionId` — que, no caso de retomar, é a mesma conversa.
    let spawned = ctx
        .sessions
        .spawn_session(
            ctx.app.clone(),
            &ctx.pty_pool,
            id,
            cmd,
            SessionKind::Agent {
                runner: runner.kind(),
            },
            title,
            repo_root,
            worktree,
            jail,
            opts.cols,
            opts.rows,
            crate::session::SessionOwner::Grid,
            on_exit,
        )
        .map_err(|e| {
            ctx.servers.shutdown(id);
            e.to_string()
        });
    #[cfg(unix)]
    if spawned.is_ok() {
        observer_guard.disarm();
    }
    spawned
}

/// A flag `[experimental] codex_app_server` do `config.toml`, lida a cada
/// sessão. Ausente = desligada.
#[cfg(unix)]
fn codex_app_server_enabled(app: &AppHandle) -> bool {
    crate::agent::codex_app_server::enabled(
        app.state::<crate::AppState>()
            .config
            .get(crate::config::schema::KEY_EXPERIMENTAL_CODEX_APP_SERVER)
            .as_deref(),
    )
}

#[cfg(test)]
#[cfg(unix)]
mod hook_server_registry_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn no_op_handler() -> crate::hook_ipc::Handler {
        Arc::new(|_event| HookAction::Ack)
    }

    /// Review round 1 (correção/contrato), achado BLOQUEANTE: reproduz a
    /// sequência real de `prepare_hosted_agent` — hospedar `claude` puro,
    /// ele SAIR sem `on_exit` nenhum (o caminho hospedado não tem), e
    /// hospedar de novo no MESMO pane, que reusa o MESMO `socket_path`
    /// (`runtime_dir(id)` é determinístico por `SessionId`). Com o fix
    /// (`ctx.servers.shutdown(id)` ANTES do `HookServer::bind`), a 2ª
    /// hospedagem religa sem travar, e um 3º acesso ao registry prova que o
    /// Mutex não ficou preso em nenhum dos dois passos.
    #[test]
    fn rehosting_the_same_session_without_an_on_exit_does_not_deadlock_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("hook.sock");
        let registry = HookServerRegistry::default();
        let id = SessionId::new_v4();

        // 1ª hospedagem: liga e registra. Ninguém chama shutdown depois —
        // é exatamente o caso do agente hospedado que saiu sozinho.
        let server1 = HookServer::bind(&socket_path, no_op_handler()).expect("bind 1");
        registry.insert(id, server1);

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // A sequência FIXA que `prepare_hosted_agent` agora segue:
            // derruba o antigo ANTES de religar no mesmo path.
            registry.shutdown(id);
            let server2 = HookServer::bind(&socket_path, no_op_handler()).expect("bind 2");
            registry.insert(id, server2);
            // Um terceiro acesso prova que o Mutex não ficou preso em
            // nenhum dos passos acima.
            registry.shutdown(id);
            let _ = tx.send(());
        });

        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "religar a mesma sessão travou — exatamente o achado bloqueante \
             do review round 1 (join() de HookServer::stop preso, ou o Mutex \
             do registry preso atrás dele)"
        );
    }

    /// A metade que a reprodução acima não alcança: o `insert` solta o
    /// Mutex de `servers` ANTES de desligar o servidor antigo. Se um
    /// `shutdown()` demorar ou travar, isso fica CONTIDO naquela sessão,
    /// nunca vaza para o registry inteiro.
    ///
    /// O `shutdown()` de verdade hoje volta na hora (o `stop()` de
    /// `hook_ipc/server.rs` acorda a accept-thread sem depender do path), e
    /// não há mais como prendê-lo por fora. Por isso o teste o segura com
    /// `hold_shutdown`: o `old.shutdown()` do `insert` fica parado, a prova
    /// roda com ele parado — uma sessão DIFERENTE, no MESMO registry, tem de
    /// funcionar —, e só então é liberado. Com o guard do Mutex vivo durante
    /// o `shutdown()`, a outra sessão não passa e o teste falha.
    #[test]
    fn a_stuck_shutdown_never_blocks_the_registry_for_other_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(HookServerRegistry::default());
        let stuck_id = SessionId::new_v4();

        let mut old = HookServer::bind(&dir.path().join("old.sock"), no_op_handler())
            .expect("bind do antigo");
        let (entered, release) = old.hold_shutdown();
        registry.insert(stuck_id, old);
        let new =
            HookServer::bind(&dir.path().join("new.sock"), no_op_handler()).expect("bind do novo");

        let stuck_registry = Arc::clone(&registry);
        let stuck = std::thread::spawn(move || stuck_registry.insert(stuck_id, new));
        assert!(
            entered.recv_timeout(Duration::from_secs(5)).is_ok(),
            "o insert não chegou a desligar o servidor antigo"
        );

        // O `old.shutdown()` está parado dentro do `insert` acima.
        let other_id = SessionId::new_v4();
        let other_server = HookServer::bind(&dir.path().join("other.sock"), no_op_handler())
            .expect("bind da outra sessão");
        let (tx, rx) = mpsc::channel();
        let other_registry = Arc::clone(&registry);
        std::thread::spawn(move || {
            other_registry.insert(other_id, other_server);
            other_registry.shutdown(other_id);
            let _ = tx.send(());
        });
        let other_went_through = rx.recv_timeout(Duration::from_secs(5)).is_ok();

        // Libera antes de cobrar: a thread do `insert` nunca fica para trás.
        drop(release);
        stuck.join().expect("o insert da sessão parada");
        assert!(
            other_went_through,
            "uma sessão parada no shutdown travou o registry inteiro — o \
             Mutex ficou preso atrás do shutdown() do servidor antigo \
             (achado bloqueante do review round 1)"
        );
        registry.shutdown(stuck_id);
    }
}

// Exercita `build_hosted_command`/`hosted_plan_from` — a cadeia exclusiva do
// canal shim↔core, no Linux e no macOS (mesmo gate acima).
#[cfg(test)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod build_hosted_command_tests {
    use super::*;

    /// `prepare_hosted_agent` inteiro precisa de `AgentSessionCtx` — e
    /// `AgentSessionCtx.app: AppHandle` não é genérico em `R`, então
    /// `tauri::test::mock_app()` não serve aqui. Por isso a decisão de
    /// env/argv foi extraída para `build_hosted_command`, testável sem app
    /// nenhum; o resto de `prepare_hosted_agent` é fiação (`HookServer::bind`,
    /// `ctx.servers.insert`).
    fn hook_setup(runtime: &Path) -> HookSetup {
        HookSetup {
            settings_path: runtime.join(HOOK_SETTINGS_FILE),
            hook_command: "tyba _hook --observe".into(),
        }
    }

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} falhou");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "test"]);
        std::fs::write(dir.join("README.md"), "x").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
    }

    fn build(cwd: &Path, runtime: &Path, args: &[String]) -> HostedCommand {
        build_hosted_command(
            &ClaudeCodeRunner,
            cwd,
            &hook_setup(runtime),
            &runtime.join(HOOK_SOCKET_FILE),
            runtime,
            &std::env::current_exe().unwrap(),
            &[],
            args,
            Some(Path::new("/h")),
        )
        .expect("o claude digitado sempre monta")
    }

    #[test]
    fn broken_user_config_does_not_block_the_sandbox_spec() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".tyba")).unwrap();
        std::fs::write(home.path().join(".tyba/config.toml"), "[sandbox\n").unwrap();
        let work = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let mut env = HashMap::new();
        env.insert("HOME".to_string(), home.path().display().to_string());
        let spec = sandbox_spec(
            &ClaudeCodeRunner,
            &env,
            work.path(),
            work.path(),
            runtime.path(),
            &runtime.path().join(HOOK_SOCKET_FILE),
            &std::env::current_exe().unwrap(),
            None,
        )
        .expect("config.toml quebrado não pode impedir a sessão");
        assert!(spec.read_allow_extra.is_empty());
    }

    /// Agente livre: o claude digitado passa pelo `Sandbox` passthrough —
    /// argv cru, sem `sandbox-exec`/`bwrap`, com os hooks e os marcadores.
    #[test]
    fn the_typed_claude_runs_through_the_passthrough_sandbox() {
        let repo = tempfile::tempdir().unwrap();
        init_git_repo(repo.path());
        let cwd = crate::repo::canonicalize_or(repo.path());
        let runtime = tempfile::tempdir().unwrap();
        let socket_path = runtime.path().join(HOOK_SOCKET_FILE);

        let hosted = build(&cwd, runtime.path(), &[]);
        let plan = hosted_plan_from(&hosted.cmd, &cwd);
        assert_eq!(plan.argv.first().map(String::as_str), Some("claude"));
        assert!(
            !plan.argv.iter().any(|a| a.contains("sandbox-exec")
                || a.contains("bwrap")
                || a.contains("(version 1)")),
            "nada de jaula no argv: {:?}",
            plan.argv
        );
        assert!(
            plan.argv.iter().any(|a| a == "--settings"),
            "{:?}",
            plan.argv
        );
        for (k, v) in [
            ("TYBA_HOSTED", "1".to_string()),
            ("TYBA_JAILED", "0".to_string()),
            (
                "TYBA_HOOK_SOCKET",
                socket_path.to_string_lossy().into_owned(),
            ),
        ] {
            assert!(
                plan.env.contains(&(k.to_string(), v)),
                "{k}: {:?}",
                plan.env
            );
        }
        assert!(
            !plan.env.iter().any(|(k, _)| k == "TYBA_SANDBOX"),
            "o passthrough não marca sandbox: {:?}",
            plan.env
        );
        assert_eq!(plan.cwd, cwd.to_string_lossy());
    }

    /// Agente livre: o plano carrega SÓ o que o TYBA acrescenta — nada do
    /// env do processo core —, e o env do shell do pane chega ao claude
    /// pelo próprio shim, menos o que desligaria os hooks.
    #[test]
    fn the_pane_env_reaches_the_child_and_tyba_only_adds_its_own_vars() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let hosted = build(cwd.path(), runtime.path(), &[]);
        let plan = hosted_plan_from(&hosted.cmd, cwd.path());

        let mut keys: Vec<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        // `FORCE_HYPERLINK`: links clicáveis para todo agente (dono, 2026-10-19).
        assert_eq!(
            keys,
            [
                "FORCE_HYPERLINK",
                "TYBA_GIT_HOOKS",
                "TYBA_HOOK_SOCKET",
                "TYBA_HOSTED",
                "TYBA_JAILED"
            ]
        );

        let pane: Vec<(std::ffi::OsString, std::ffi::OsString)> = [
            ("TYBA_TEST_PANE_VAR", "1"),
            ("TERM", "xterm-kitty"),
            ("CLAUDE_CODE_SIMPLE", "1"),
            ("CLAUDE_CODE_SAFE_MODE", "1"),
            ("TYBA_SHIM", "fallback"),
        ]
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let child = crate::hook_ipc::channel::hosted_child_env(pane, &plan.env_remove, &plan.env);
        let has = |k: &str| child.iter().any(|(key, _)| key == k);
        for k in [
            "TYBA_TEST_PANE_VAR",
            "TERM",
            "TYBA_HOOK_SOCKET",
            "TYBA_HOSTED",
        ] {
            assert!(has(k), "{k} faltou: {child:?}");
        }
        for k in ["CLAUDE_CODE_SIMPLE", "CLAUDE_CODE_SAFE_MODE", "TYBA_SHIM"] {
            assert!(
                !has(k),
                "{k} desligaria os hooks ou mentiria a rota: {child:?}"
            );
        }
    }

    #[test]
    fn worktree_root_is_the_repo_toplevel_or_the_cwd() {
        let repo = tempfile::tempdir().unwrap();
        init_git_repo(repo.path());
        let sub = repo.path().join("src");
        std::fs::create_dir(&sub).unwrap();
        let runtime = tempfile::tempdir().unwrap();
        assert_eq!(
            build(&sub, runtime.path(), &[]).worktree_root,
            crate::repo::canonicalize_or(repo.path())
        );
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(
            build(plain.path(), runtime.path(), &[]).worktree_root,
            plain.path()
        );
    }

    /// M6-A: os args do usuário entram no argv do plano um a um, depois dos
    /// hooks — nada vira string de shell.
    #[test]
    fn user_args_land_in_the_plan_argv_verbatim_after_the_hooks() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let args: Vec<String> = vec![
            "-c".into(),
            "--dangerously-skip-permissions".into(),
            "-p".into(),
            "a; rm -rf ~ $(x)".into(),
        ];
        let hosted = build(cwd.path(), runtime.path(), &args);
        let plan = hosted_plan_from(&hosted.cmd, cwd.path());
        let settings = plan.argv.iter().position(|a| a == "--settings").unwrap();
        assert_eq!(&plan.argv[plan.argv.len() - 4..], &args[..]);
        assert!(settings < plan.argv.len() - 4);
    }

    fn free(runner: &dyn AgentRunner, cwd: &Path, runtime: &Path, prompt: &str) -> FreeCommand {
        let env = HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        build_free_command(
            runner,
            cwd,
            &env,
            &hook_setup(runtime),
            &runtime.join(HOOK_SOCKET_FILE),
            runtime,
            &std::env::current_exe().unwrap(),
            prompt,
            &[],
            None,
        )
        .expect("o agente do nó sempre monta")
    }

    fn argv(cmd: &portable_pty::CommandBuilder) -> Vec<String> {
        cmd.get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// O nó do Orbit sobe como o claude digitado: o hook só observa, e
    /// nenhum evento (nem o `PermissionRequest` do Codex) cai no gate.
    #[test]
    fn orbit_agent_is_observe_only_and_never_reaches_the_gate() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        for runner in [
            &ClaudeCodeRunner as &dyn AgentRunner,
            &CodexRunner as &dyn AgentRunner,
        ] {
            let built = free(runner, cwd.path(), runtime.path(), "revise");
            assert!(built.observe_only);
            for name in ["PreToolUse", "PermissionRequest"] {
                assert_ne!(
                    session_route(&runner.kind(), name, built.observe_only),
                    HookRoute::ToolUse,
                    "{name}"
                );
            }
            let argv = argv(&built.cmd);
            assert_eq!(argv.last().map(String::as_str), Some("revise"));
            assert!(
                !argv
                    .iter()
                    .any(|a| a.contains("sandbox-exec") || a.contains("bwrap")),
                "nada de jaula: {argv:?}"
            );
            assert!(built
                .cmd
                .iter_extra_env_as_str()
                .any(|(k, _)| k == "TYBA_HOOK_SOCKET"));
        }
        // O Codex leva o hook observador nas `--config`.
        let codex = argv(&free(&CodexRunner, cwd.path(), runtime.path(), "x").cmd);
        assert!(
            codex.iter().any(|a| a.contains("_hook --observe")),
            "{codex:?}"
        );
    }

    /// Agente do Orbit: o servidor MCP do Orbit entra antes do prompt, e o
    /// `--mcp-config=<arquivo>` numa peça só (separado, a opção variádica do
    /// Claude comeria o prompt).
    #[test]
    fn orbit_agent_gets_the_orbit_mcp_before_the_prompt() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let socket = runtime.path().join(HOOK_SOCKET_FILE);
        let config = runtime.path().join(crate::orbit::mcp::CLAUDE_CONFIG_FILE);
        for runner in [
            &ClaudeCodeRunner as &dyn AgentRunner,
            &CodexRunner as &dyn AgentRunner,
        ] {
            let mcp = crate::orbit::mcp::agent_args(&runner.kind(), &exe, &socket, &config, true);
            let shim = runtime.path().join(crate::orbit::mcp::OPEN_SHIM_FILE);
            let env = HashMap::from([
                ("PATH".to_string(), "/usr/bin".to_string()),
                ("BROWSER".to_string(), shim.to_string_lossy().into_owned()),
            ]);
            let built = build_free_command(
                runner,
                cwd.path(),
                &env,
                &hook_setup(runtime.path()),
                &socket,
                runtime.path(),
                &exe,
                "suba o ambiente",
                &mcp,
                None,
            )
            .unwrap();
            let argv = argv(&built.cmd);
            assert_eq!(argv.last().map(String::as_str), Some("suba o ambiente"));
            let before_prompt = &argv[..argv.len() - 1];
            assert!(before_prompt.ends_with(&mcp), "{argv:?}");
            // O `$BROWSER` do Orbit chega ao agente.
            assert_eq!(
                built.cmd.get_env("BROWSER").map(|v| v.to_os_string()),
                Some(shim.clone().into_os_string())
            );
        }
        // Fora do Orbit, nada de MCP do Orbit.
        let plain = argv(&free(&ClaudeCodeRunner, cwd.path(), runtime.path(), "x").cmd);
        assert!(!plain.iter().any(|a| a.contains("mcp")), "{plain:?}");
    }

    /// OpenCode: o posicional dele é a pasta do projeto; o prompt vai por
    /// `--prompt=` numa peça só, sem MCP, ainda atrás do passthrough.
    #[test]
    fn opencode_node_prompt_goes_by_flag_not_positional() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let built = free(&OpencodeRunner, cwd.path(), runtime.path(), "-revise");
        assert_eq!(argv(&built.cmd), vec!["opencode", "--prompt=-revise"]);
        assert!(built.observe_only);
        let exe = std::env::current_exe().unwrap();
        let socket = runtime.path().join(HOOK_SOCKET_FILE);
        let mcp = crate::orbit::mcp::agent_args(
            &AgentRunnerKind::Opencode,
            &exe,
            &socket,
            Path::new("/tmp/mcp.json"),
            true,
        );
        assert!(mcp.is_empty(), "{mcp:?}");
        let empty = free(&OpencodeRunner, cwd.path(), runtime.path(), "");
        assert_eq!(argv(&empty.cmd), vec!["opencode"]);
    }

    #[test]
    fn prompt_starting_with_dash_stays_positional() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let built = free(
            &ClaudeCodeRunner,
            cwd.path(),
            runtime.path(),
            "--dangerously",
        );
        assert_eq!(
            argv(&built.cmd).last().map(String::as_str),
            Some(" --dangerously")
        );
        let empty = free(&ClaudeCodeRunner, cwd.path(), runtime.path(), "");
        assert!(!argv(&empty.cmd).iter().any(|a| a.is_empty()));
    }

    /// "Retomar" do nó (A6): o CLI sobe na conversa, sem prompt, ainda atrás
    /// do passthrough; id que não é plausível não chega ao argv.
    #[test]
    fn node_agent_resume_puts_the_conversation_on_the_argv() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        // Fixture sintética: id inventado.
        let id = "5f2a1c40-0000-4000-8000-00000000abcd";
        let build = |runner: &dyn AgentRunner, resume: &str| {
            let env = HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
            build_free_command(
                runner,
                cwd.path(),
                &env,
                &hook_setup(runtime.path()),
                &runtime.path().join(HOOK_SOCKET_FILE),
                runtime.path(),
                &std::env::current_exe().unwrap(),
                "",
                &[],
                Some(resume),
            )
        };
        let claude = argv(&build(&ClaudeCodeRunner, id).unwrap().cmd);
        let at = claude
            .iter()
            .position(|a| a == "--resume")
            .expect("--resume");
        assert_eq!(claude[at + 1], id, "{claude:?}");
        assert_eq!(
            claude.last().map(String::as_str),
            Some(id),
            "sem prompt: {claude:?}"
        );
        let codex = argv(&build(&CodexRunner, id).unwrap().cmd);
        let at = codex.iter().position(|a| a == "resume").expect("resume");
        assert_eq!(codex[at + 1], id, "{codex:?}");
        assert!(build(&ClaudeCodeRunner, "--dangerously-skip").is_err());
    }

    #[test]
    fn node_agent_env_drops_hook_killers_and_adds_node_vars() {
        let user = HashMap::from([
            ("CLAUDE_CODE_SIMPLE".to_string(), "1".to_string()),
            ("MY_VAR".to_string(), "x".to_string()),
        ]);
        let free = free_agent_env(
            user,
            "/usr/bin".into(),
            None,
            Some(Path::new("/dados/git-hooks")),
            None,
        );
        let env = node_agent_env(free, &[("TYBA_IN".into(), "/r/in".into())]);
        assert!(!env.contains_key("CLAUDE_CODE_SIMPLE"));
        assert_eq!(env.get("MY_VAR").map(String::as_str), Some("x"));
        assert_eq!(env.get("TYBA_IN").map(String::as_str), Some("/r/in"));
        // O nó do Orbit também leva o pre-push do TYBA.
        assert!(env
            .iter()
            .any(|(k, v)| k.starts_with("GIT_CONFIG_VALUE_") && v == "/dados/git-hooks"));
    }

    /// S1 do gate: o perfil é aplicado ANTES da remoção do que desliga os
    /// hooks, então nem um perfil de banco adulterado religa o
    /// `CLAUDE_CODE_SIMPLE`.
    #[test]
    fn profile_env_cannot_turn_hooks_off() {
        let profile = crate::account_profile::env::ProfileEnv {
            set: vec![
                ("CLAUDE_CODE_SIMPLE".into(), "1".into()),
                ("CLAUDE_CODE_SAFE_MODE".into(), "1".into()),
                ("CLAUDE_CONFIG_DIR".into(), "/p/claude".into()),
            ],
            unset: vec!["GH_TOKEN".into()],
        };
        let base = HashMap::from([("GH_TOKEN".to_string(), "fixture-x".to_string())]);
        let env = free_agent_env(
            base,
            "/usr/bin".into(),
            None,
            Some(Path::new("/h")),
            Some(&profile),
        );
        assert!(!env.contains_key("CLAUDE_CODE_SIMPLE"));
        assert!(!env.contains_key("CLAUDE_CODE_SAFE_MODE"));
        assert!(!env.contains_key("GH_TOKEN"));
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/p/claude");
    }

    /// S1b do gate: o extra do nó do Orbit também não desliga os hooks.
    #[test]
    fn node_extra_env_cannot_turn_hooks_off() {
        let env = node_agent_env(
            HashMap::new(),
            &[
                ("CLAUDE_CODE_SAFE_MODE".into(), "1".into()),
                ("TYBA_IN".into(), "/r/in".into()),
            ],
        );
        assert!(!env.contains_key("CLAUDE_CODE_SAFE_MODE"));
        assert_eq!(env["TYBA_IN"], "/r/in");
    }

    fn profile_with(id: &str, vars: &[(&str, &str)]) -> crate::account_profile::AccountProfile {
        crate::account_profile::AccountProfile {
            id: id.into(),
            name: id.into(),
            color: crate::account_profile::ProfileColor::Blue,
            folders: vec![],
            git_access: crate::account_profile::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    /// O agente aberto pelo TYBA: retomar mantém o modo e o perfil efetivo
    /// da sessão; sessão nova segue a ordem (core, pedido, Automático).
    #[test]
    fn agent_profile_mode_keeps_the_resumed_session_and_orders_the_new_one() {
        use crate::session::{ProfileMode, ProfilePick};
        let acme = ProfileMode::Manual {
            id: Some("acme".into()),
        };
        let mut existing = crate::session::tests::make(SessionKind::Shell, SessionStatus::Running);
        existing.profile_mode = ProfileMode::Auto;
        existing.profile = Some(profile_with("acme", &[]).to_ref());
        assert_eq!(
            agent_profile_mode(
                Some(&existing),
                None,
                Some(ProfileMode::Manual { id: None })
            ),
            (ProfileMode::Auto, acme.clone())
        );
        let pick = ProfilePick {
            id: Some("pessoal".into()),
            login_for: None,
        };
        let pessoal = ProfileMode::Manual {
            id: Some("pessoal".into()),
        };
        assert_eq!(
            agent_profile_mode(None, Some(&pick), Some(acme.clone())),
            (pessoal.clone(), pessoal)
        );
        assert_eq!(
            agent_profile_mode(None, None, Some(acme.clone())),
            (acme.clone(), acme)
        );
        assert_eq!(
            agent_profile_mode(None, None, None),
            (ProfileMode::Auto, ProfileMode::Auto)
        );
    }

    fn value<'a>(env: &'a crate::account_profile::env::ProfileEnv, k: &str) -> Option<&'a str> {
        env.set
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }

    /// `claude` digitado num pane Automático: o perfil sai da pasta do
    /// processo. Mesmo perfil do shell, nada; outro, desfaz o do shell (de
    /// volta ao env de login) e aplica o novo; Manual, nada.
    #[test]
    fn hosted_profile_env_follows_the_folder_only_in_auto() {
        use crate::session::ProfileMode;
        let acme = profile_with("acme", &[("ACME_ONLY", "fixture-a")]);
        let pessoal = profile_with("pessoal", &[]);
        let base = HashMap::from([
            ("HOME".to_string(), "/home/fixture".to_string()),
            ("GH_TOKEN".to_string(), "fixture-login".to_string()),
        ]);
        let manual = ProfileMode::Manual {
            id: Some("acme".into()),
        };
        // Manual: o shell já tem o perfil fixo.
        assert_eq!(
            hosted_profile_env(&manual, Some(&acme), Some("acme"), Some(&pessoal), &base),
            None
        );
        // Mesmo perfil: nada.
        let auto = ProfileMode::Auto;
        assert_eq!(
            hosted_profile_env(&auto, Some(&acme), Some("acme"), Some(&acme), &base),
            None
        );
        assert_eq!(hosted_profile_env(&auto, None, None, None, &base), None);

        // Saiu da pasta do perfil: volta ao env de login.
        let out = hosted_profile_env(&auto, Some(&acme), Some("acme"), None, &base).unwrap();
        assert_eq!(value(&out, "GH_TOKEN"), Some("fixture-login"));
        for gone in [
            "CLAUDE_CONFIG_DIR",
            "TYBA_PROFILE",
            "ACME_ONLY",
            "ANTHROPIC_API_KEY",
        ] {
            assert!(out.unset.iter().any(|k| k == gone), "{gone}");
        }

        // Sem perfil no shell, entrou na pasta de um: o env dele.
        let out = hosted_profile_env(&auto, None, None, Some(&pessoal), &base).unwrap();
        assert_eq!(
            out,
            crate::account_profile::env::profile_env(&pessoal, &|k| base.get(k).cloned())
        );

        // De um perfil para outro: o novo vence, e o que só o antigo punha sai.
        let out =
            hosted_profile_env(&auto, Some(&acme), Some("acme"), Some(&pessoal), &base).unwrap();
        assert_eq!(value(&out, "TYBA_PROFILE"), Some("pessoal"));
        assert!(value(&out, "CLAUDE_CONFIG_DIR")
            .unwrap()
            .contains("pessoal"));
        assert!(out.unset.iter().any(|k| k == "ACME_ONLY"));
        assert!(out.unset.iter().any(|k| k == "GH_TOKEN"));
        assert!(
            out.set.iter().all(|(k, _)| !out.unset.contains(k)),
            "set e unset disjuntos"
        );

        // Perfil efetivo apagado desde o spawn: sai o que todo perfil põe.
        let out = hosted_profile_env(&auto, None, Some("apagado"), None, &base).unwrap();
        assert!(out.unset.iter().any(|k| k == "CLAUDE_CONFIG_DIR"));
        assert_eq!(value(&out, "GH_TOKEN"), Some("fixture-login"));
    }

    /// O perfil no plano nunca troca o que o TYBA põe (socket, hooks) nem
    /// religa o que ele tira, e o guarda-corpo do git continua no env final.
    #[test]
    fn plan_with_profile_never_beats_the_tyba_env_or_the_guard() {
        let plan = crate::hook_ipc::channel::HostedPlan {
            argv: vec!["claude".into()],
            env: vec![
                ("TYBA_HOOK_SOCKET".into(), "/r/hook.sock".into()),
                (
                    crate::agent::git_hooks::HOOKS_DIR_ENV.into(),
                    "/dados/git-hooks".into(),
                ),
            ],
            env_remove: vec!["CLAUDE_CODE_SIMPLE".into()],
            cwd: "/w".into(),
        };
        let profile = crate::account_profile::env::ProfileEnv {
            set: vec![
                ("TYBA_HOOK_SOCKET".into(), "/outro".into()),
                ("CLAUDE_CODE_SIMPLE".into(), "1".into()),
                ("CLAUDE_CONFIG_DIR".into(), "/p/claude".into()),
            ],
            unset: vec!["GH_TOKEN".into(), "TYBA_HOOK_SOCKET".into()],
        };
        let plan = plan_with_profile(plan, &profile);
        let child = crate::hook_ipc::channel::hosted_child_env(
            [
                ("GH_TOKEN".into(), "fixture-x".into()),
                ("GIT_CONFIG_COUNT".into(), "0".into()),
            ],
            &plan.env_remove,
            &plan.env,
        );
        let get = |k: &str| {
            child
                .iter()
                .rev()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        assert_eq!(get("TYBA_HOOK_SOCKET").as_deref(), Some("/r/hook.sock"));
        assert_eq!(get("CLAUDE_CODE_SIMPLE"), None);
        assert_eq!(get("CLAUDE_CONFIG_DIR").as_deref(), Some("/p/claude"));
        assert_eq!(get("GH_TOKEN"), None);
        assert!(child.iter().any(
            |(k, v)| k.to_string_lossy().starts_with("GIT_CONFIG_VALUE_")
                && v == "/dados/git-hooks"
        ));
    }

    /// S2 do gate: o perfil do agente sai da pasta pedida, não do
    /// `--git-common-dir`. Com a home inteira num repo de dotfiles, a pasta
    /// `~/acme/app` ainda é do perfil Acme.
    #[test]
    fn agent_profile_comes_from_the_requested_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success());
        let app = home.join("acme/app");
        std::fs::create_dir_all(&app).unwrap();
        let profiles = vec![crate::account_profile::AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: crate::account_profile::ProfileColor::Blue,
            folders: vec!["~/acme/*".into()],
            git_access: crate::account_profile::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        }];
        let resolve = |folder: &Path| {
            crate::account_profile::resolve::resolve(&profiles, folder, home).map(|p| p.id.clone())
        };
        assert_eq!(
            resolve(&agent_profile_folder(&app)).as_deref(),
            Some("acme")
        );
        // O caminho antigo (raiz do repo) perdia o perfil.
        let root = crate::repo::toplevel(&app).unwrap();
        assert_eq!(resolve(&root), None);
    }

    fn hook(raw: serde_json::Value, agent_id: Option<&str>) -> HookEvent {
        HookEvent {
            hook_event_name: raw["hook_event_name"].as_str().unwrap_or("").into(),
            tool_name: None,
            tool_input: None,
            notification_type: None,
            cwd: None,
            agent_id: agent_id.map(str::to_string),
            agent_type: None,
            raw,
        }
    }

    /// A pasta do aviso de conta é dado do agente: só a do fio principal,
    /// absoluta, e nunca share de rede ou montagem que pode pendurar.
    #[test]
    fn agent_cwd_of_drops_what_must_not_be_touched() {
        let with_cwd = |cwd: &str, name: &str, agent_id: Option<&str>| HookEvent {
            cwd: Some(cwd.into()),
            ..hook(serde_json::json!({ "hook_event_name": name }), agent_id)
        };
        let of =
            |cwd: &str| agent_cwd_of(&with_cwd(cwd, "PreToolUse", None)).map(Path::to_path_buf);
        assert_eq!(
            of("/home/fixture/tyba-service"),
            Some(PathBuf::from("/home/fixture/tyba-service"))
        );
        for hostile in [
            "//fixture-host/share/repo",
            r"\\fixture-host\share\repo",
            "/Volumes/fixture/repo",
            "/net/fixture/repo",
            "/mnt/fixture/repo",
            "relative/repo",
        ] {
            assert_eq!(of(hostile), None, "{hostile}");
        }
        let ok = "/home/fixture/tyba-service";
        assert!(agent_cwd_of(&with_cwd(ok, "PreToolUse", Some("sub-1"))).is_none());
        assert!(agent_cwd_of(&with_cwd(ok, "SessionEnd", None)).is_none());
    }

    #[test]
    fn paused_stop_does_not_record_the_turn_end() {
        let mut tail = TurnTail::default();
        note_turn_tail(
            &mut tail,
            &hook(
                serde_json::json!({"hook_event_name": "Stop", "last_assistant_message": "pausa",
                    "background_tasks": [{"id": "bg-1"}]}),
                None,
            ),
        );
        assert!(tail.last_message.is_none());
        note_turn_tail(
            &mut tail,
            &hook(
                serde_json::json!({"hook_event_name": "Stop", "last_assistant_message": "pronto",
                    "background_tasks": []}),
                None,
            ),
        );
        assert_eq!(tail.last_message.as_deref(), Some("pronto"));
    }

    #[test]
    fn turn_tail_keeps_only_the_main_thread() {
        let mut tail = TurnTail::default();
        note_turn_tail(
            &mut tail,
            &hook(
                serde_json::json!({"hook_event_name": "Stop", "transcript_path": "/t/a.jsonl",
                    "last_assistant_message": "pronto"}),
                None,
            ),
        );
        note_turn_tail(
            &mut tail,
            &hook(
                serde_json::json!({"hook_event_name": "Stop", "transcript_path": "/t/sub.jsonl",
                    "last_assistant_message": "do subagente"}),
                Some("sub-1"),
            ),
        );
        assert_eq!(tail.transcript_path, Some(PathBuf::from("/t/a.jsonl")));
        assert_eq!(tail.last_message.as_deref(), Some("pronto"));
        assert!(tail.failure.is_none());
        note_turn_tail(
            &mut tail,
            &hook(serde_json::json!({"hook_event_name": "StopFailure"}), None),
        );
        assert!(tail.failure.is_some());
    }

    /// O `claude` digitado no shell de um nó Terminal aberto do Orbit: o core
    /// escreve o `orbit-mcp.json` (0600) no runtime dir da sessão e põe o
    /// `--mcp-config=` e o prompt de orquestrador no argv, antes dos args do
    /// dono. As ferramentas são as que o `HandlerCtx` recebe.
    #[test]
    fn the_typed_claude_in_an_orbit_terminal_gets_the_orbit_mcp() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let socket = runtime.path().join(HOOK_SOCKET_FILE);
        let tools = crate::orbit::orchestrator::ToolHandler {
            call: Arc::new(|_| Ok(serde_json::json!({}))),
            can_create: true,
        };
        let orbit = hosted_orbit_args(runtime.path(), &exe, &socket, Some(&tools)).unwrap();
        let user = vec!["-c".to_string(), "conserte o teste".to_string()];
        let hosted = build_hosted_command(
            &ClaudeCodeRunner,
            cwd.path(),
            &hook_setup(runtime.path()),
            &socket,
            runtime.path(),
            &exe,
            &orbit,
            &user,
            Some(Path::new("/h")),
        )
        .unwrap();
        let plan = hosted_plan_from(&hosted.cmd, cwd.path());
        let config = runtime.path().join(crate::orbit::mcp::CLAUDE_CONFIG_FILE);
        let mcp = format!("--mcp-config={}", config.display());
        let at = |want: &str| plan.argv.iter().position(|a| a == want);
        let mcp_at = at(&mcp).unwrap_or_else(|| panic!("sem {mcp}: {:?}", plan.argv));
        let prompt_at = plan
            .argv
            .iter()
            .position(|a| a.starts_with("--append-system-prompt="))
            .expect("sem o prompt de orquestrador");
        assert!(
            plan.argv[prompt_at].contains("orbit_create_"),
            "{:?}",
            plan.argv
        );
        // O prompt do Terminal: sem orbit_finish nem $BROWSER.
        assert!(!plan.argv[prompt_at].contains("orbit_finish"));
        assert!(!plan.argv[prompt_at].contains("$BROWSER"));
        let user_at = at("-c").unwrap();
        assert!(mcp_at < user_at && prompt_at < user_at, "{:?}", plan.argv);
        assert_eq!(
            plan.argv.last().map(String::as_str),
            Some("conserte o teste")
        );

        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let server = &body["mcpServers"][crate::orbit::mcp::SERVER_NAME];
        assert_eq!(
            server["args"],
            serde_json::json!([crate::orbit::mcp::MODE, crate::orbit::mcp::TERMINAL_ARG])
        );
        assert_eq!(
            server["env"]["TYBA_HOOK_SOCKET"],
            socket.to_string_lossy().as_ref()
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// Qualquer outro shell (a aba Terminal, uma sessão de outra janela): o
    /// argv é o de sempre, sem MCP, e nada é escrito.
    #[test]
    fn the_typed_claude_anywhere_else_stays_without_orbit_tools() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let socket = runtime.path().join(HOOK_SOCKET_FILE);
        let orbit = hosted_orbit_args(runtime.path(), &exe, &socket, None).unwrap();
        assert!(orbit.is_empty());
        let user = vec!["-c".to_string()];
        let with = build_hosted_command(
            &ClaudeCodeRunner,
            cwd.path(),
            &hook_setup(runtime.path()),
            &socket,
            runtime.path(),
            &exe,
            &orbit,
            &user,
            Some(Path::new("/h")),
        )
        .unwrap();
        let plan = hosted_plan_from(&with.cmd, cwd.path());
        let before = hosted_plan_from(&build(cwd.path(), runtime.path(), &user).cmd, cwd.path());
        assert_eq!(plan.argv, before.argv);
        assert!(
            !plan
                .argv
                .iter()
                .any(|a| a.starts_with("--mcp-config") || a.starts_with("--append-system-prompt")),
            "{:?}",
            plan.argv
        );
        assert!(!runtime
            .path()
            .join(crate::orbit::mcp::CLAUDE_CONFIG_FILE)
            .exists());
    }

    /// Fatia 4: o `codex` digitado no shell de um nó Terminal aberto. O argv
    /// é `codex`, as `--config mcp_servers.orbit.*` + `developer_instructions`
    /// apontando para o socket desta sessão, e os args do dono por último —
    /// sem o `--sandbox`/`--ask-for-approval` nem os `hooks.*` do runner do
    /// nó de agente (o Codex do dono segue com os dele).
    #[test]
    fn the_typed_codex_in_an_orbit_terminal_gets_the_orbit_mcp() {
        let cwd = tempfile::tempdir().unwrap();
        let runtime = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let socket = runtime.path().join(HOOK_SOCKET_FILE);
        let orbit = hosted_codex_orbit_args(&exe, &socket);
        let user = vec![
            "--sandbox".to_string(),
            "read-only".to_string(),
            "conserte o teste".to_string(),
        ];
        let hooks = runtime.path().join("git-hooks");
        let hosted = build_hosted_codex_command(
            cwd.path(),
            &socket,
            runtime.path(),
            &exe,
            &orbit,
            &user,
            Some(&hooks),
        )
        .unwrap();
        let plan = hosted_plan_from(&hosted.cmd, cwd.path());
        // O guarda-corpo vai junto: o shim soma o `core.hooksPath` ao env.
        assert!(plan.env.iter().any(|(k, v)| {
            k == crate::agent::git_hooks::HOOKS_DIR_ENV && v == &*hooks.to_string_lossy()
        }));

        assert_eq!(plan.argv.first().map(String::as_str), Some("codex"));
        let key = format!("mcp_servers.{}", crate::orbit::mcp::SERVER_NAME);
        let at = |prefix: &str| {
            plan.argv
                .iter()
                .position(|a| a.starts_with(prefix))
                .unwrap_or_else(|| panic!("sem {prefix}: {:?}", plan.argv))
        };
        let command_at = at(&format!("{key}.command="));
        assert!(plan.argv[command_at].contains(&*exe.to_string_lossy()));
        let env_at = at(&format!("{key}.env="));
        assert!(
            plan.argv[env_at].contains(&*socket.to_string_lossy()),
            "{:?}",
            plan.argv
        );
        let prompt_at = at("developer_instructions=");
        assert!(plan.argv[prompt_at].contains("orbit_create_"));
        // O prompt do Terminal: sem orbit_finish (o core recusa) nem $BROWSER
        // (o shell do dono não tem o shim); o servidor com --terminal.
        assert!(!plan.argv[prompt_at].contains("orbit_finish"));
        assert!(!plan.argv[prompt_at].contains("$BROWSER"));
        let args_at = at(&format!("{key}.args="));
        assert!(
            plan.argv[args_at].contains(crate::orbit::mcp::TERMINAL_ARG),
            "{:?}",
            plan.argv
        );
        assert_eq!(plan.argv[command_at - 1], "--config");
        // As do Orbit antes das do dono, que chegam intactas e por último.
        let user_at = plan.argv.len() - user.len();
        assert_eq!(plan.argv[user_at..], user[..]);
        assert!(command_at < user_at && env_at < user_at && prompt_at < user_at);
        // Um só `--sandbox` (o do dono): o clap recusa repetido.
        assert_eq!(
            plan.argv.iter().filter(|a| *a == "--sandbox").count(),
            1,
            "{:?}",
            plan.argv
        );
        assert!(
            !plan.argv.iter().any(|a| a.starts_with("hooks.")
                || a == "--ask-for-approval"
                || a.starts_with("--settings")),
            "{:?}",
            plan.argv
        );
        assert_eq!(plan.cwd, cwd.path().to_string_lossy());
        let mut keys: Vec<&str> = plan.env.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                FORCE_HYPERLINK.0,
                crate::agent::git_hooks::HOOKS_DIR_ENV,
                "TYBA_HOOK_SOCKET",
                "TYBA_HOSTED",
                "TYBA_JAILED",
            ]
        );
    }
}

#[cfg(test)]
mod subagent_status_tests {
    use super::*;

    fn awaiting() -> SessionStatus {
        SessionStatus::AwaitingInput {
            hint: None,
            reason: Default::default(),
        }
    }

    #[test]
    fn subagent_start_wakes_only_an_idle_session() {
        let idle = SessionStatus::Idle { summary: None };
        assert_eq!(
            status_on_subagent_start(&idle, true),
            Some(SessionStatus::Running)
        );
        assert_eq!(status_on_subagent_start(&idle, false), None);
        for current in [
            SessionStatus::Running,
            awaiting(),
            SessionStatus::Exited { code: 0 },
            SessionStatus::Failed { reason: "x".into() },
        ] {
            assert_eq!(
                status_on_subagent_start(&current, true),
                None,
                "{current:?}"
            );
        }
    }

    #[test]
    fn held_label_needs_an_active_subagent() {
        assert!(held_by_subagents(true, &SessionStatus::Running, true));
        assert!(!held_by_subagents(true, &SessionStatus::Running, false));
        assert!(!held_by_subagents(false, &SessionStatus::Running, true));
        assert!(!held_by_subagents(true, &awaiting(), true));
    }

    #[test]
    fn held_label_returns_only_for_subagent_events_after_the_turn() {
        assert!(label_held_after_running(true, true));
        assert!(!label_held_after_running(true, false));
        assert!(!label_held_after_running(false, true));
    }

    #[test]
    fn held_stop_keeps_an_open_prompt() {
        assert_eq!(status_on_held_stop(&awaiting()), None);
        assert_eq!(
            status_on_held_stop(&SessionStatus::Running),
            Some(SessionStatus::Running)
        );
        assert_eq!(
            status_on_held_stop(&SessionStatus::Idle { summary: None }),
            Some(SessionStatus::Running)
        );
    }
}

#[cfg(test)]
mod stop_pending_tests {
    use super::{stop_outcome, StopOutcome};
    use serde_json::json;

    // Payloads sintéticos, escritos à mão.
    #[test]
    fn background_task_pending_pauses_the_turn() {
        let raw = json!({"hook_event_name": "Stop", "background_tasks": [{"id": "bg-1"}]});
        assert_eq!(stop_outcome(&raw), StopOutcome::Pause);
    }

    #[test]
    fn next_stop_with_empty_lists_ends_the_turn() {
        let raw = json!({"hook_event_name": "Stop", "background_tasks": [], "session_crons": []});
        assert_eq!(stop_outcome(&raw), StopOutcome::End);
    }

    #[test]
    fn session_cron_pending_pauses_the_turn() {
        let raw = json!({"hook_event_name": "Stop", "session_crons": [{"id": "cron-1"}]});
        assert_eq!(stop_outcome(&raw), StopOutcome::Pause);
        let raw = json!({"hook_event_name": "Stop", "session_crons": []});
        assert_eq!(stop_outcome(&raw), StopOutcome::End);
    }

    #[test]
    fn stop_hook_active_ends_the_turn_without_notifying() {
        let raw = json!({"hook_event_name": "Stop", "stop_hook_active": true});
        assert_eq!(stop_outcome(&raw), StopOutcome::EndQuiet);
        let raw = json!({"hook_event_name": "Stop", "stop_hook_active": false});
        assert_eq!(stop_outcome(&raw), StopOutcome::End);
        // Pendência vence: fechar soltaria a fila com o Claude ainda por acordar.
        let raw = json!({"hook_event_name": "Stop", "stop_hook_active": true,
            "background_tasks": [{"id": "bg-1"}]});
        assert_eq!(stop_outcome(&raw), StopOutcome::Pause);
    }

    #[test]
    fn missing_fields_keep_todays_behavior() {
        let raw = json!({"hook_event_name": "Stop", "transcript_path": "/t/a.jsonl"});
        assert_eq!(stop_outcome(&raw), StopOutcome::End);
    }
}

#[cfg(test)]
mod session_end_tests {
    use super::session_end_ends_subagents;
    use serde_json::json;

    #[test]
    fn clear_keeps_background_subagents_running() {
        // Payload sintético, escrito à mão no formato do hook SessionEnd.
        let raw = json!({"hook_event_name": "SessionEnd", "reason": "clear"});
        assert!(!session_end_ends_subagents(&raw));
    }

    #[test]
    fn exit_and_unknown_reasons_end_subagents() {
        for reason in ["prompt_input_exit", "logout", "other"] {
            let raw = json!({"hook_event_name": "SessionEnd", "reason": reason});
            assert!(session_end_ends_subagents(&raw), "{reason}");
        }
        assert!(session_end_ends_subagents(
            &json!({"hook_event_name": "SessionEnd"})
        ));
    }
}

/// Onde o agente da grade abre. O spawn em si pede `AppHandle`; aqui se cobra
/// a decisão que ele consome, sem abrir agente nenhum.
#[cfg(test)]
mod agent_place_tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} falhou");
    }

    fn init(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "test"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
    }

    #[test]
    fn a_folder_without_git_opens_with_no_repo_state() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("notas");
        std::fs::create_dir(&folder).unwrap();

        let place = place_in(&folder).unwrap();

        assert_eq!(place.cwd, crate::repo::canonicalize_or(&folder));
        assert!(place.repo_root.is_none());
        assert!(place.worktree.is_none());
        assert_eq!(place.default_task(), "notas");
        assert_eq!(
            std::fs::read_dir(&folder).unwrap().count(),
            0,
            "abrir o agente não cria repositório na pasta do usuário"
        );
    }

    #[test]
    fn a_folder_that_became_a_repo_gets_its_state_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        assert!(place_in(dir.path()).unwrap().worktree.is_none());
        init(dir.path());
        assert!(place_in(dir.path()).unwrap().worktree.is_some());
    }

    #[test]
    fn a_repo_without_commits_opens_and_its_diff_does_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path());
        std::fs::write(dir.path().join("solto.txt"), "x\n").unwrap();

        let place = place_in(dir.path()).unwrap();

        let root = crate::repo::canonicalize_or(dir.path());
        assert_eq!(place.repo_root.as_deref(), Some(root.as_path()));
        assert!(!place.default_task().is_empty());
        let wt = place.worktree.unwrap();
        assert_eq!(wt.base_ref, "", "sem commit não há base para congelar");
        let diff = crate::worktree::diff::session_diff(&wt.path, &wt.base_ref).unwrap();
        assert!(diff.commits.is_empty());
        assert!(diff.unstaged_files.iter().any(|f| f.path == "solto.txt"));
    }

    #[test]
    fn a_repo_subfolder_keeps_the_folder_the_root_and_the_frozen_base() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path());
        let sub = dir.path().join("src");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), "x\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "init"]);

        let place = place_in(&sub).unwrap();

        assert_eq!(place.cwd, crate::repo::canonicalize_or(&sub));
        assert_eq!(
            place.repo_root,
            Some(crate::repo::canonicalize_or(dir.path()))
        );
        assert_eq!(place.default_task(), "main");
        let wt = place.worktree.unwrap();
        assert_eq!(wt.path, place.cwd);
        assert_eq!(wt.branch, "main");
        assert_eq!(wt.base_ref, crate::worktree::head_sha(dir.path()).unwrap());
    }

    #[test]
    fn a_missing_folder_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = place_in(&dir.path().join("sumiu")).unwrap_err();
        assert_eq!(err, "a pasta da sessão não existe");
    }

    /// Um worktree de verdade cujo repositório principal mudou de lugar (ou
    /// está num volume desmontado): o `.git` é um arquivo que aponta para nada.
    fn worktree_without_its_main(dir: &Path) -> PathBuf {
        let main = dir.join("principal");
        std::fs::create_dir(&main).unwrap();
        init(&main);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let wt = dir.join("wt");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tyba/x",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::rename(&main, dir.join("movido")).unwrap();
        assert!(wt.join(".git").is_file());
        wt
    }

    #[test]
    fn a_worktree_whose_main_repo_is_gone_is_an_error_not_a_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        let wt = worktree_without_its_main(dir.path());
        assert_eq!(place_in(&wt).unwrap_err(), REPO_UNAVAILABLE);
        // A subpasta dele também está dentro do repositório.
        let sub = wt.join("src");
        std::fs::create_dir(&sub).unwrap();
        assert_eq!(place_in(&sub).unwrap_err(), REPO_UNAVAILABLE);
    }

    #[test]
    fn a_corrupt_git_dir_is_an_error_not_a_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path());
        std::fs::remove_file(dir.path().join(".git").join("HEAD")).unwrap();
        assert_eq!(place_in(dir.path()).unwrap_err(), REPO_UNAVAILABLE);
    }

    /// Retomar grava no banco o lugar que `resume_place` devolve; no erro não
    /// grava nada, e a linha segue com a base e a branch.
    #[test]
    fn resuming_never_drops_a_recorded_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let broken = worktree_without_its_main(dir.path());
        // O `.git` sumiu de vez: a pasta está mesmo fora de qualquer repo.
        let bare = dir.path().join("sem-git");
        std::fs::create_dir(&bare).unwrap();

        for path in [broken, bare] {
            let recorded = crate::worktree::Worktree {
                path: path.clone(),
                branch: "tyba/x".into(),
                base_ref: "a".repeat(40),
                dirty: false,
                ahead: 0,
            };
            let store = crate::session::store::Store::open_in_memory().unwrap();
            let mut session = crate::session::tests::make(
                SessionKind::Agent {
                    runner: AgentRunnerKind::ClaudeCode,
                },
                crate::session::SessionStatus::Exited { code: 0 },
            );
            session.worktree = Some(recorded);
            store.upsert_session(&session).unwrap();

            let place = resume_place(session.worktree.as_ref(), &path);
            // O que o spawn faria com um lugar aceito.
            if let Ok(place) = &place {
                session.worktree = place.worktree.clone();
                store.upsert_session(&session).unwrap();
            }

            let row = store.load_sessions().unwrap().remove(0);
            let kept = row.worktree.expect("o worktree gravado sumiu do banco");
            assert_eq!(kept.branch, "tyba/x");
            assert_eq!(kept.base_ref, "a".repeat(40));
            assert!(place.is_err(), "{path:?} retomou sem o worktree");
        }
    }

    #[test]
    fn resuming_a_session_born_outside_git_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resume_place(None, dir.path()).unwrap().worktree.is_none());
    }
}

#[cfg(test)]
mod free_session_tests {
    use super::*;

    /// Novo em worktree, attach e retomar passam todos por `spawn_prepared`,
    /// que decide por aqui: o claude roda livre, o codex segue no gate.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn plugin_request_closes_without_a_verdict() {
        let store = Store::open_in_memory().unwrap();
        let id = SessionId::new_v4();
        store
            .insert_pending_inferred(&id.to_string(), "Bash: ls", None, "yellow", "plugin:k", 1)
            .unwrap();
        assert!(settle_plugin_inferred(&store, id, "plugin:k"));
        let rows = store
            .list_approval_history(Some(&id.to_string()), 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision, PLUGIN_SETTLED_DECISION);
        assert_ne!(rows[0].decision, "approved");
    }

    #[test]
    fn claude_codex_and_opencode_run_free() {
        assert!(runs_free(&AgentRunnerKind::ClaudeCode));
        assert!(runs_free(&AgentRunnerKind::Codex));
        assert!(runs_free(&AgentRunnerKind::Opencode));
    }

    /// `create_agent_session` e `attach_agent_session` (a grade) e o agente
    /// do Orbit sobem o runner por `build_runner`: liberado, o OpenCode só
    /// esbarra no PATH (como Claude e Codex), nunca na trava.
    #[test]
    fn opencode_session_passes_the_release_gate() {
        if let Err(e) = build_runner(&AgentRunnerKind::Opencode) {
            assert_ne!(e, crate::orbit::OPENCODE_NOT_RELEASED);
            assert_eq!(e, "binário `opencode` não encontrado no PATH");
        }
    }

    #[test]
    fn free_env_is_a_new_pane_env_without_what_turns_hooks_off() {
        let base: HashMap<String, String> = [
            ("HOME", "/Users/x"),
            ("AWS_PROFILE", "dev"),
            ("PATH", "/usr/bin"),
            ("CLAUDE_CODE_SIMPLE", "1"),
            ("CLAUDE_CODE_SAFE_MODE", "1"),
            ("TYBA_SHIM", "fallback"),
            ("PWD", "/onde/o/tyba/rodou"),
            ("OLDPWD", "/antes"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let env = free_agent_env(base, "/opt/homebrew/bin:/usr/bin".into(), None, None, None);
        assert_eq!(env["PATH"], "/opt/homebrew/bin:/usr/bin");
        // O env do dono passa inteiro, sem allowlist.
        assert_eq!(env["AWS_PROFILE"], "dev");
        assert_eq!(env["HOME"], "/Users/x");
        assert_eq!(env["TERM"], "xterm-256color");
        for gone in crate::agent::claude_cli::HOOK_DISABLING_ENV
            .iter()
            .chain(FREE_ENV_REMOVE)
        {
            assert!(!env.contains_key(*gone), "{gone}");
        }
        // Sem override de git (gpgsign etc.); o único `GIT_CONFIG_*` é o
        // `core.hooksPath` do pre-push do TYBA.
        let keys: Vec<&String> = env
            .iter()
            .filter(|(k, _)| k.starts_with("GIT_CONFIG_KEY_"))
            .map(|(_, v)| v)
            .collect();
        assert!(keys.iter().all(|k| *k == "core.hooksPath"), "{keys:?}");
        assert_eq!(env["FORCE_HYPERLINK"], "1");
        assert!(!env.contains_key("TYBA_HOSTED"));
    }

    /// Com o wrapper: ele vai na frente do PATH e o `TYBA_HOSTED=1` faz o
    /// claude aberto de dentro do agente sair com o guarda-corpo. Marcador de
    /// sessão herdado nunca passa.
    #[test]
    fn free_env_puts_the_nested_guard_in_front() {
        let base: HashMap<String, String> = [
            ("CLAUDE_CODE_SESSION_ID", "de-fora"),
            ("TYBA_HOOK_SOCKET", "/tmp/velho"),
            ("ANTHROPIC_API_KEY", "sintetica"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let env = free_agent_env(
            base,
            "/usr/bin".into(),
            Some(Path::new("/w/bin")),
            None,
            None,
        );
        let dirs: Vec<PathBuf> = std::env::split_paths(&env["PATH"]).collect();
        assert_eq!(dirs, [PathBuf::from("/w/bin"), PathBuf::from("/usr/bin")]);
        assert_eq!(env["TYBA_HOSTED"], "1");
        assert_eq!(env["ANTHROPIC_API_KEY"], "sintetica");
        assert!(!env.contains_key("CLAUDE_CODE_SESSION_ID"));
        assert!(!env.contains_key("TYBA_HOOK_SOCKET"));
    }
}

#[cfg(test)]
mod hook_route_tests {
    use super::*;

    const CLAUDE: AgentRunnerKind = AgentRunnerKind::ClaudeCode;
    const CODEX: AgentRunnerKind = AgentRunnerKind::Codex;

    /// Invariante 4: o `PermissionRequest` do Claude só sinaliza. Se fosse ao
    /// gate, um verde sairia `allow` — aprovando o prompt nativo pelo usuário.
    #[test]
    fn permission_request_do_claude_nunca_vai_ao_gate() {
        assert_eq!(
            hook_route(&CLAUDE, "PermissionRequest"),
            HookRoute::NativePrompt
        );
    }

    #[test]
    fn permission_request_do_codex_continua_no_gate() {
        assert_eq!(hook_route(&CODEX, "PermissionRequest"), HookRoute::ToolUse);
        assert_eq!(
            hook_route(&AgentRunnerKind::Custom("x".into()), "PermissionRequest"),
            HookRoute::ToolUse
        );
    }

    #[test]
    fn pre_tool_use_vai_ao_gate_em_qualquer_runner() {
        assert_eq!(hook_route(&CLAUDE, "PreToolUse"), HookRoute::ToolUse);
        assert_eq!(hook_route(&CODEX, "PreToolUse"), HookRoute::ToolUse);
    }

    /// Agente livre (claude digitado): o `PreToolUse` nunca chega ao gate —
    /// sem card, sem espera —, o `PermissionRequest` só avisa, e o resto do
    /// monitor segue igual. Sessão gerenciada continua no gate.
    #[test]
    fn notify_is_silent_only_when_the_session_is_on_screen() {
        let here = SessionId::new_v4();
        let other = SessionId::new_v4();
        assert!(notify_suppressed(true, Some(here), here));
        assert!(!notify_suppressed(true, Some(other), here));
        assert!(!notify_suppressed(true, None, here));
        assert!(!notify_suppressed(false, Some(here), here));
    }

    #[test]
    fn detached_head_shows_the_short_sha() {
        assert_eq!(
            branch_label(Some("feat/x".into()), || Some("abc1234".into())).as_deref(),
            Some("feat/x")
        );
        assert_eq!(
            branch_label(Some("HEAD".into()), || Some("abc1234".into())).as_deref(),
            Some("abc1234")
        );
        assert_eq!(branch_label(None, || None), None);
    }

    /// Repo sintético: o worktree mostra o nome do repo de origem e a branch
    /// dele; com HEAD destacado, o sha curto.
    #[test]
    fn place_of_names_the_origin_repo_and_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("origem");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let wt = tmp.path().join("tyba-slug-123");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/y",
                wt.to_str().unwrap(),
            ],
        );

        assert_eq!(
            place_of(&wt),
            (Some("origem".to_string()), Some("feat/y".to_string()))
        );
        git(&repo, &["checkout", "-q", "--detach"]);
        let (project, branch) = place_of(&repo);
        assert_eq!(project.as_deref(), Some("origem"));
        let sha = branch.unwrap();
        assert!(
            sha != "HEAD" && sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{sha}"
        );
    }

    #[test]
    fn observe_only_never_routes_to_the_gate() {
        assert_eq!(
            session_route(&CLAUDE, "PreToolUse", true),
            HookRoute::Observe
        );
        assert_eq!(
            session_route(&CLAUDE, "PermissionRequest", true),
            HookRoute::NativePrompt
        );
        for name in ["PostToolUse", "Stop", "SubagentStart", "SessionEnd"] {
            assert_eq!(session_route(&CLAUDE, name, true), HookRoute::Ack, "{name}");
        }
        assert_eq!(
            session_route(&CLAUDE, "TybaStatusline", true),
            HookRoute::Usage
        );
        assert_eq!(
            session_route(&CLAUDE, "PreToolUse", false),
            HookRoute::ToolUse
        );
    }

    #[test]
    fn eventos_de_sinal_so_recebem_ack() {
        for name in [
            "PostToolUse",
            "UserPromptSubmit",
            "SessionStart",
            "SessionEnd",
            "Stop",
            "Notification",
            "SubagentStart",
            "SubagentStop",
        ] {
            assert_eq!(hook_route(&CLAUDE, name), HookRoute::Ack, "{name}");
        }
        assert_eq!(hook_route(&CLAUDE, "TybaOpenUrl"), HookRoute::OpenUrl);
        assert_eq!(hook_route(&CLAUDE, "TybaStatusline"), HookRoute::Usage);
        assert_eq!(hook_route(&CLAUDE, "StopFailure"), HookRoute::Ack);
    }

    /// O status que `handle_event` deixa depois de uma sequência de eventos,
    /// na mesma ordem que ele usa: primeiro o sinal (`signal_for` →
    /// `status_for`, e `SessionEnd` → `status_on_session_end`), depois o
    /// roteamento (`hook_route` → `NativePrompt`).
    fn status_after(runner: &AgentRunnerKind, events: &[&str]) -> SessionStatus {
        let mut status = SessionStatus::Idle { summary: None };
        for name in events {
            match signal_for(name, None) {
                Some(AgentSignal::Ended) => {
                    if let Some(next) = status_on_session_end(&status) {
                        status = next;
                    }
                }
                Some(signal) => {
                    if let Some(next) = status_for(&signal) {
                        status = next;
                    }
                }
                None => {}
            }
            if hook_route(runner, name) == HookRoute::NativePrompt {
                status = native_prompt_status(None);
            }
        }
        status
    }

    /// Subagente irmão rodando ferramenta não fecha o prompt nativo do
    /// principal; o principal voltando a trabalhar fecha.
    #[test]
    fn ferramenta_de_subagente_nao_tira_do_prompt_nativo() {
        let open = native_prompt_status(Some("bun test".into()));
        assert!(subagent_keeps_native_prompt(true, Some(&open)));
        assert!(!subagent_keeps_native_prompt(false, Some(&open)));
        for other in [
            SessionStatus::Idle { summary: None },
            SessionStatus::Running,
            SessionStatus::AwaitingInput {
                hint: None,
                reason: AwaitingReason::Approval,
            },
        ] {
            assert!(
                !subagent_keeps_native_prompt(true, Some(&other)),
                "{other:?}"
            );
        }
        assert!(!subagent_keeps_native_prompt(true, None));
    }

    fn is_native_prompt(status: &SessionStatus) -> bool {
        matches!(
            status,
            SessionStatus::AwaitingInput {
                reason: AwaitingReason::NativePrompt,
                ..
            }
        )
    }

    /// O `PermissionRequest` chega logo depois do `PreToolUse` da mesma
    /// chamada; o `Running` do `PreToolUse` não pode ficar por cima.
    #[test]
    fn pre_tool_use_seguido_de_permission_request_termina_no_prompt_nativo() {
        let status = status_after(
            &CLAUDE,
            &["UserPromptSubmit", "PreToolUse", "PermissionRequest"],
        );
        assert!(is_native_prompt(&status), "{status:?}");
    }

    #[test]
    fn cada_saida_tira_do_prompt_nativo() {
        for exit in ["PostToolUse", "PreToolUse", "UserPromptSubmit"] {
            let status = status_after(&CLAUDE, &["PreToolUse", "PermissionRequest", exit]);
            assert_eq!(status, SessionStatus::Running, "{exit}");
        }
        let status = status_after(&CLAUDE, &["PreToolUse", "PermissionRequest", "SessionEnd"]);
        assert!(!is_native_prompt(&status), "SessionEnd: {status:?}");
    }

    /// O que `on_native_prompt` responde (`Ack`) chega ao Claude como stdout
    /// vazio, exit 0 — o prompt nativo segue com o usuário. Round-trip real
    /// pelo socket e pelo cliente `_hook`.
    #[cfg(unix)]
    #[test]
    fn ack_do_prompt_nativo_sai_vazio_para_o_claude() {
        use crate::hook_ipc::run_client;
        use crate::hook_ipc::HookServer;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook.sock");
        let server = HookServer::bind(
            &path,
            Arc::new(
                |e: HookEvent| match hook_route(&CLAUDE, &e.hook_event_name) {
                    HookRoute::NativePrompt => HookAction::Ack,
                    // Qualquer outro roteamento é o gate, que pode sair `allow`:
                    // é isso que o teste tem de pegar.
                    _ => HookAction::Allow { reason: None },
                },
            ),
        )
        .unwrap();
        let event = serde_json::json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"},
            "cwd": "/work"
        });
        let mut out = Vec::new();
        let code = run_client(
            std::io::Cursor::new(serde_json::to_vec(&event).unwrap()),
            &mut out,
            Some(&path),
        );
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8(out).unwrap(), "");
        server.shutdown();
    }

    #[test]
    fn codex_nunca_entra_no_prompt_nativo() {
        let status = status_after(&CODEX, &["PreToolUse", "PermissionRequest"]);
        assert!(!is_native_prompt(&status), "{status:?}");
    }
}

/// Os hooks de observação do Codex, com payloads sintéticos no formato da doc
/// (learn.chatgpt.com/docs/hooks): campos comuns + os de cada evento.
#[cfg(test)]
mod codex_hook_events_tests {
    use super::*;
    use crate::hook_ipc::{hook_event_from_value, run_client, HookServer};
    use serde_json::{json, Value};

    const CODEX: AgentRunnerKind = AgentRunnerKind::Codex;
    const AGENT_ID: &str = "019a3f2e-7c1b-7d40-9f3e-5b2c8a1d4e6f";

    fn payload(name: &str, extra: Value) -> Value {
        let mut base = json!({
            "session_id": "thr_sintetico",
            "transcript_path": "/tmp/sintetico/rollout-2026-10-12T10-00-00-thr.jsonl",
            "cwd": "/work/wt",
            "hook_event_name": name,
            "model": "gpt-5.5-codex",
            "permission_mode": "default",
        });
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    fn fixtures() -> Vec<Value> {
        vec![
            payload(
                "UserPromptSubmit",
                json!({"turn_id": "t1", "prompt": "rode os testes"}),
            ),
            payload(
                "PostToolUse",
                json!({
                    "turn_id": "t1",
                    "tool_name": "Bash",
                    "tool_use_id": "call_1",
                    "tool_input": {"command": "cargo test"},
                    "tool_response": "ok"
                }),
            ),
            payload("PreCompact", json!({"turn_id": "t1", "trigger": "auto"})),
            payload("PostCompact", json!({"turn_id": "t1", "trigger": "auto"})),
            payload(
                "SubagentStart",
                json!({"turn_id": "t1", "agent_id": AGENT_ID, "agent_type": "worker"}),
            ),
            payload(
                "SubagentStop",
                json!({
                    "turn_id": "t1",
                    "agent_id": AGENT_ID,
                    "agent_type": "worker",
                    "agent_transcript_path": null,
                    "stop_hook_active": false,
                    "last_assistant_message": "Testes verdes."
                }),
            ),
            payload("Interrupt", json!({"turn_id": "t1"})),
            payload("SessionEnd", json!({"reason": "other"})),
        ]
    }

    #[test]
    fn cada_evento_novo_vira_o_sinal_do_caminho_do_claude() {
        let expected = [
            Some(AgentSignal::Working),
            Some(AgentSignal::Working),
            Some(AgentSignal::Compacting),
            None,
            Some(AgentSignal::SubagentStarted),
            Some(AgentSignal::SubagentEnded),
            Some(AgentSignal::Interrupted),
            Some(AgentSignal::Ended),
        ];
        for (raw, want) in fixtures().into_iter().zip(expected) {
            let event = hook_event_from_value(raw);
            assert_eq!(
                signal_for(&event.hook_event_name, event.notification_type.as_deref()),
                want,
                "{}",
                event.hook_event_name
            );
        }
    }

    /// Observação nunca passa pelo gate: só `PreToolUse`/`PermissionRequest`.
    #[test]
    fn eventos_novos_do_codex_so_recebem_ack() {
        for raw in fixtures() {
            let event = hook_event_from_value(raw);
            assert_eq!(
                hook_route(&CODEX, &event.hook_event_name),
                HookRoute::Ack,
                "{}",
                event.hook_event_name
            );
        }
    }

    #[test]
    fn subagente_do_codex_traz_id_tipo_e_fala_final() {
        let all = fixtures();
        let start = hook_event_from_value(all[4].clone());
        assert_eq!(start.agent_id.as_deref(), Some(AGENT_ID));
        assert_eq!(start.agent_type.as_deref(), Some("worker"));
        let stop = hook_event_from_value(all[5].clone());
        assert_eq!(stop.agent_id.as_deref(), Some(AGENT_ID));
        assert_eq!(stop.raw["last_assistant_message"], "Testes verdes.");
    }

    #[test]
    fn modelo_vem_do_fio_principal_e_nunca_do_subagente() {
        let all = fixtures();
        let prompt = hook_event_from_value(all[0].clone());
        assert_eq!(model_of(&prompt), Some("gpt-5.5-codex"));
        let sub = hook_event_from_value(all[4].clone());
        assert_eq!(model_of(&sub), None);
        let sem_modelo = hook_event_from_value(json!({"hook_event_name": "Stop"}));
        assert_eq!(model_of(&sem_modelo), None);
    }

    #[test]
    fn um_turno_do_codex_comeca_trabalhando_e_termina_parado() {
        let mut status = SessionStatus::Idle { summary: None };
        for name in [
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PreCompact",
        ] {
            if let Some(next) = signal_for(name, None).as_ref().and_then(status_for) {
                status = next;
            }
        }
        assert_eq!(
            status,
            SessionStatus::Running,
            "PreCompact não para o turno"
        );
        assert_eq!(
            status_on_interrupt(&status),
            Some(SessionStatus::Idle {
                summary: Some(INTERRUPTED_SUMMARY.into())
            })
        );
    }

    /// `Stop`, `SubagentStop` e `Interrupt` do Codex só aceitam JSON ou nada
    /// no stdout; `ack` tem de sair vazio para todo evento de observação.
    #[test]
    fn ack_sai_vazio_para_todo_evento_de_observacao() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook.sock");
        let server = HookServer::bind(&path, Arc::new(|_e: HookEvent| HookAction::Ack)).unwrap();
        let mut all = fixtures();
        all.push(payload(
            "Stop",
            json!({"turn_id": "t1", "stop_hook_active": false, "last_assistant_message": "pronto"}),
        ));
        for raw in all {
            let name = raw["hook_event_name"].as_str().unwrap().to_string();
            let mut out = Vec::new();
            let code = run_client(
                std::io::Cursor::new(serde_json::to_vec(&raw).unwrap()),
                &mut out,
                Some(&path),
            );
            assert_eq!(code, 0, "{name}");
            assert_eq!(String::from_utf8(out).unwrap(), "", "{name}");
        }
        server.shutdown();
    }

    /// Socket fora do ar: observação segue sem o hook (fail-open, stdout
    /// vazio); só o `PreToolUse` nega.
    #[test]
    fn sem_transporte_observacao_e_fail_open() {
        for raw in fixtures() {
            let name = raw["hook_event_name"].as_str().unwrap().to_string();
            let mut out = Vec::new();
            let code = run_client(
                std::io::Cursor::new(serde_json::to_vec(&raw).unwrap()),
                &mut out,
                None,
            );
            assert_eq!(code, 0, "{name}");
            assert_eq!(String::from_utf8(out).unwrap(), "", "{name}");
        }
    }
}

#[cfg(test)]
mod inferred_history_tests {
    use super::*;
    use serde_json::json;

    const CLAUDE: AgentRunnerKind = AgentRunnerKind::ClaudeCode;

    /// Payloads sintéticos com as chaves que o Claude 2.1.281 manda em cada
    /// evento (medicao-claude.md, pergunta 3). Nenhum sai de sessão real.
    fn permission_request(prompt_id: &str, command: &str) -> serde_json::Value {
        json!({
            "cwd": "/wt",
            "hook_event_name": "PermissionRequest",
            "permission_mode": "default",
            "permission_suggestions": [{
                "type": "addRules",
                "rules": [{"toolName": "Bash", "ruleContent": "python3 *"}],
                "behavior": "allow",
                "destination": "localSettings"
            }],
            "prompt_id": prompt_id,
            "scratchpad_dir": "/tmp/scratch",
            "session_id": "claude-sessao-1",
            "tool_input": {"command": command},
            "tool_name": "Bash",
            "transcript_path": "/tmp/transcript.jsonl"
        })
    }

    fn post_tool_use(prompt_id: &str, command: &str) -> serde_json::Value {
        json!({
            "cwd": "/wt",
            "duration_ms": 42,
            "hook_event_name": "PostToolUse",
            "permission_mode": "default",
            "prompt_id": prompt_id,
            "scratchpad_dir": "/tmp/scratch",
            "session_id": "claude-sessao-1",
            "tool_input": {"command": command},
            "tool_name": "Bash",
            "tool_response": {"stdout": "ok", "stderr": "", "interrupted": false},
            "tool_use_id": "toolu_sintetico_01",
            "transcript_path": "/tmp/transcript.jsonl"
        })
    }

    fn pre_tool_use(prompt_id: &str, command: &str) -> serde_json::Value {
        json!({
            "cwd": "/wt",
            "hook_event_name": "PreToolUse",
            "permission_mode": "default",
            "prompt_id": prompt_id,
            "scratchpad_dir": "/tmp/scratch",
            "session_id": "claude-sessao-1",
            "tool_input": {"command": command},
            "tool_name": "Bash",
            "tool_use_id": "toolu_sintetico_02",
            "transcript_path": "/tmp/transcript.jsonl"
        })
    }

    fn named(name: &str) -> serde_json::Value {
        json!({
            "hook_event_name": name,
            "prompt_id": "p2",
            "session_id": "claude-sessao-1",
            "cwd": "/wt"
        })
    }

    fn event(raw: serde_json::Value) -> HookEvent {
        let s = |k: &str| raw.get(k).and_then(|v| v.as_str()).map(str::to_string);
        HookEvent {
            hook_event_name: s("hook_event_name").unwrap_or_default(),
            tool_name: s("tool_name"),
            tool_input: raw.get("tool_input").cloned(),
            notification_type: s("notification_type"),
            cwd: s("cwd"),
            agent_id: None,
            agent_type: None,
            raw,
        }
    }

    fn feed(store: &Store, session: SessionId, raws: Vec<serde_json::Value>) {
        for (i, raw) in raws.into_iter().enumerate() {
            record_inferred(
                store,
                &CLAUDE,
                Path::new("/wt"),
                session,
                &event(raw),
                1_000 + i as u64,
            );
        }
    }

    /// A decisão de cada linha da sessão, na ordem de inserção.
    fn decisions(store: &Store, session: SessionId) -> Vec<String> {
        store
            .list_approval_history(Some(&session.to_string()), 100)
            .unwrap()
            .into_iter()
            .rev()
            .map(|e| e.decision)
            .collect()
    }

    /// A mesma chamada vista no `PermissionRequest` e no `PostToolUse` dá a
    /// mesma chave — embora os dois payloads tenham chaves diferentes
    /// (`permission_suggestions` num, `tool_use_id`/`tool_response` no outro).
    #[test]
    fn call_key_casa_permission_request_com_post_tool_use() {
        assert_eq!(
            call_key(&permission_request("p1", "cargo test")),
            call_key(&post_tool_use("p1", "cargo test"))
        );
        assert_eq!(
            call_key(&permission_request("p1", "cargo test")),
            call_key(&pre_tool_use("p1", "cargo test"))
        );
    }

    #[test]
    fn call_key_separa_chamadas_diferentes() {
        let base = call_key(&permission_request("p1", "cargo test"));
        assert_ne!(base, call_key(&permission_request("p2", "cargo test")));
        assert_ne!(base, call_key(&permission_request("p1", "cargo build")));
        let mut outra_sessao = permission_request("p1", "cargo test");
        outra_sessao["session_id"] = json!("claude-sessao-2");
        assert_ne!(base, call_key(&outra_sessao));
        let mut outra_ferramenta = permission_request("p1", "cargo test");
        outra_ferramenta["tool_name"] = json!("Write");
        assert_ne!(base, call_key(&outra_ferramenta));
    }

    /// A ordem das chaves do `tool_input` não é contrato do Claude: o mesmo
    /// input com as chaves em outra ordem (e aninhado) dá a mesma chave. O
    /// texto é parseado com `from_str` para a ordem de origem ser a do texto.
    #[test]
    fn call_key_nao_depende_da_ordem_das_chaves_do_tool_input() {
        let a: serde_json::Value = serde_json::from_str(
            r#"{"session_id":"s","prompt_id":"p","tool_name":"Edit",
                "tool_input":{"file_path":"/wt/a.rs","old_string":"x","new_string":"y",
                              "opts":{"b":1,"a":[{"z":1,"y":2}]}}}"#,
        )
        .unwrap();
        let b: serde_json::Value = serde_json::from_str(
            r#"{"tool_input":{"opts":{"a":[{"y":2,"z":1}],"b":1},"new_string":"y",
                              "old_string":"x","file_path":"/wt/a.rs"},
                "tool_name":"Edit","prompt_id":"p","session_id":"s"}"#,
        )
        .unwrap();
        assert_eq!(call_key(&a), call_key(&b));
    }

    #[test]
    fn json_canonico_ordena_chaves_em_toda_profundidade() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"b":{"d":1,"c":[{"f":null,"e":"é\"x"}]},"a":true}"#).unwrap();
        let mut out = String::new();
        write_canonical_json(&v, &mut out);
        assert_eq!(out, r#"{"a":true,"b":{"c":[{"e":"é\"x","f":null}],"d":1}}"#);
    }

    #[test]
    fn campos_ausentes_ainda_dao_chave_estavel() {
        let raw = json!({"hook_event_name": "PermissionRequest"});
        assert_eq!(call_key(&raw), call_key(&raw.clone()));
        assert_eq!(call_key(&raw).len(), 64);
    }

    #[test]
    fn passo_deduzido_de_cada_evento() {
        assert_eq!(
            inferred_step(&CLAUDE, "PermissionRequest"),
            InferredStep::Open
        );
        assert_eq!(inferred_step(&CLAUDE, "PostToolUse"), InferredStep::Approve);
        assert_eq!(
            inferred_step(&CLAUDE, "PostToolUseFailure"),
            InferredStep::Approve
        );
        for name in ["PreToolUse", "UserPromptSubmit", "SessionEnd"] {
            assert_eq!(
                inferred_step(&CLAUDE, name),
                InferredStep::DenyPending,
                "{name}"
            );
        }
        // Negar não dispara `Stop` (B0); e ele pode chegar com o prompt aberto.
        for name in ["Stop", "Notification", "SessionStart", "SubagentStop"] {
            assert_eq!(inferred_step(&CLAUDE, name), InferredStep::None, "{name}");
        }
        // Codex livre: o `PermissionRequest` dele entra no histórico como o do
        // Claude.
        assert_eq!(
            inferred_step(&AgentRunnerKind::Codex, "PermissionRequest"),
            InferredStep::Open
        );
    }

    /// CA-15: pedido → a ferramenta rodou → aprovado (deduzido).
    #[test]
    fn ciclo_pendente_aprovado() {
        let store = Store::open_in_memory().unwrap();
        let session = SessionId::new_v4();
        feed(
            &store,
            session,
            vec![
                pre_tool_use("p1", "cargo test"),
                permission_request("p1", "cargo test"),
            ],
        );
        assert_eq!(decisions(&store, session), vec!["pending"]);

        feed(&store, session, vec![post_tool_use("p1", "cargo test")]);
        assert_eq!(decisions(&store, session), vec!["approved"]);
        let stats = store.agent_stats(0, None).unwrap();
        assert_eq!(stats.totals.requested, 1);
        assert_eq!(stats.totals.human_decided, 0);
    }

    /// CA-15: pedido → o turno segue sem o `PostToolUse` → negado (deduzido),
    /// por cada gatilho de fechamento.
    #[test]
    fn ciclo_pendente_negado_por_cada_gatilho() {
        for closer in [
            pre_tool_use("p1", "ls"),
            named("UserPromptSubmit"),
            named("SessionEnd"),
        ] {
            let store = Store::open_in_memory().unwrap();
            let session = SessionId::new_v4();
            let name = closer["hook_event_name"].clone();
            feed(
                &store,
                session,
                vec![
                    pre_tool_use("p1", "cargo test"),
                    permission_request("p1", "cargo test"),
                    closer,
                ],
            );
            assert_eq!(decisions(&store, session), vec!["denied"], "{name}");
        }
    }

    /// O fechamento do `teardown_agent_session` (lib.rs) é esta mesma chamada
    /// do store, com a sessão que acabou.
    #[test]
    fn teardown_fecha_a_pendente_como_negada() {
        let store = Store::open_in_memory().unwrap();
        let session = SessionId::new_v4();
        feed(
            &store,
            session,
            vec![permission_request("p1", "cargo test")],
        );
        store
            .deny_pending_inferred_for_session(&session.to_string(), 9_000)
            .unwrap();
        assert_eq!(decisions(&store, session), vec!["denied"]);
    }

    /// `Stop` não fecha: a pendente segue esperando o `PostToolUse`.
    #[test]
    fn stop_nao_fecha_a_pendente() {
        let store = Store::open_in_memory().unwrap();
        let session = SessionId::new_v4();
        feed(
            &store,
            session,
            vec![permission_request("p1", "cargo test"), named("Stop")],
        );
        assert_eq!(decisions(&store, session), vec!["pending"]);
        feed(&store, session, vec![post_tool_use("p1", "cargo test")]);
        assert_eq!(decisions(&store, session), vec!["approved"]);
    }

    fn outcome(store: &Store, session: SessionId, raw: serde_json::Value) -> InferredOutcome {
        record_inferred(
            store,
            &CLAUDE,
            Path::new("/wt"),
            session,
            &event(raw),
            1_000,
        )
    }

    /// O desfecho leva o id da linha deduzida: é por ele que a entrada do
    /// histórico de notificações acompanha a mesma linha.
    #[test]
    fn desfecho_da_deducao_leva_o_id_da_linha() {
        let store = Store::open_in_memory().unwrap();
        let session = SessionId::new_v4();
        let opened = outcome(&store, session, permission_request("p1", "cargo test"));
        let InferredOutcome::Opened { id, risk, command } = opened else {
            panic!("{opened:?}");
        };
        assert_eq!(risk, RiskLevel::Yellow);
        assert!(command.contains("cargo test"), "{command}");
        assert_eq!(
            outcome(&store, session, post_tool_use("p1", "cargo test")),
            InferredOutcome::Approved { id }
        );
        // Sem pendente, fechar não é desfecho.
        assert_eq!(
            outcome(&store, session, named("UserPromptSubmit")),
            InferredOutcome::None
        );
        outcome(&store, session, permission_request("p2", "npm i"));
        assert_eq!(
            outcome(&store, session, named("UserPromptSubmit")),
            InferredOutcome::Denied
        );
        assert_eq!(
            outcome(&store, session, named("Stop")),
            InferredOutcome::None
        );
    }

    /// Do hook ao histórico de notificações: o amarelo do prompt nativo entra
    /// pendente e sai com a decisão deduzida, na mesma entrada.
    #[test]
    fn amarelo_do_prompt_nativo_entra_no_historico_de_notificacoes() {
        use crate::notifications::{NotificationKind, Notifications};
        use crate::session::SessionManager;

        let store = Arc::new(Store::open_in_memory().unwrap());
        let sessions: crate::session::SharedSessionManager =
            Arc::new(SessionManager::new(Arc::clone(&store)));
        let n = Notifications::new(Arc::clone(&store), sessions);
        let session = SessionId::new_v4();
        let step = |raw: serde_json::Value| {
            let o = outcome(&store, session, raw);
            record_inferred_notification(&n, session, &o)
        };
        assert!(step(permission_request("p1", "cargo test")));
        assert!(step(post_tool_use("p1", "cargo test")));
        assert!(step(permission_request("p2", "npm i")));
        assert!(step(named("UserPromptSubmit")));
        assert!(!step(named("Stop")));

        let all = store
            .list_notifications(crate::approvals::now_ms() as i64)
            .unwrap();
        let mut decisions: Vec<(Option<String>, Option<Decision>, bool)> = all
            .iter()
            .filter(|e| e.kind == NotificationKind::NativeApproval)
            .map(|e| (e.command.clone(), e.decision, e.pending))
            .collect();
        decisions.reverse();
        assert_eq!(decisions.len(), 2);
        assert!(decisions[0].0.as_deref().unwrap().contains("cargo test"));
        assert_eq!(decisions[0].1, Some(Decision::Approved));
        assert!(decisions[1].0.as_deref().unwrap().contains("npm i"));
        assert_eq!(decisions[1].1, Some(Decision::Denied));
        assert!(decisions.iter().all(|d| !d.2));
    }

    /// Codex livre: o `PermissionRequest` dele abre a linha deduzida, como o
    /// do Claude.
    #[test]
    fn codex_livre_grava_linha_deduzida() {
        let store = Store::open_in_memory().unwrap();
        let session = SessionId::new_v4();
        record_inferred(
            &store,
            &AgentRunnerKind::Codex,
            Path::new("/wt"),
            session,
            &event(permission_request("p1", "cargo test")),
            1_000,
        );
        assert_eq!(decisions(&store, session).len(), 1);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod rebind_tests {
    use super::*;

    #[test]
    fn only_a_hosted_agent_pointing_at_this_sessions_socket_gets_it_back() {
        let id = SessionId::new_v4();
        let ours = runtime_dir_path(id).join(HOOK_SOCKET_FILE);
        let ours_str = ours.to_str().unwrap();
        assert_eq!(
            hosted_socket_to_rebind(id, true, Some(ours_str)),
            Some(ours.clone())
        );
        // Claude cru (plugin, sem socket da sessão): nada a religar.
        assert_eq!(hosted_socket_to_rebind(id, false, Some(ours_str)), None);
        assert_eq!(hosted_socket_to_rebind(id, true, None), None);
        // O env só confirma: um caminho de outra sessão ou inventado nunca
        // vira lugar de ouvir.
        let other = runtime_dir_path(SessionId::new_v4()).join(HOOK_SOCKET_FILE);
        assert_eq!(
            hosted_socket_to_rebind(id, true, Some(other.to_str().unwrap())),
            None
        );
        assert_eq!(hosted_socket_to_rebind(id, true, Some("/tmp/x.sock")), None);
    }

    #[test]
    fn grid_agents_and_shells_get_their_hooks_back_and_orbit_never_does() {
        use crate::session::SessionOwner::{Grid, Orbit};
        let agent = SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        };
        assert_eq!(
            hook_rebind_for(&SessionKind::Shell, Grid, false),
            Some(HookRebind::HostedInShell)
        );
        assert_eq!(
            hook_rebind_for(&agent, Grid, true),
            Some(HookRebind::GridAgent)
        );
        let codex = SessionKind::Agent {
            runner: AgentRunnerKind::Codex,
        };
        assert_eq!(
            hook_rebind_for(&codex, Grid, true),
            Some(HookRebind::GridAgent)
        );
        // Do Orbit (efêmeras incluídas): nunca nasce no daemon nem religa aqui.
        assert_eq!(hook_rebind_for(&agent, Orbit, true), None);
        assert_eq!(hook_rebind_for(&SessionKind::Shell, Orbit, false), None);
        // Agente da grade sempre tem a pasta dele; sem ela não há o que montar.
        assert_eq!(hook_rebind_for(&agent, Grid, false), None);
        let ssh = SessionKind::Ssh {
            host_id: "host-sintetico".into(),
        };
        assert_eq!(hook_rebind_for(&ssh, Grid, false), None);
    }

    #[test]
    fn the_runtime_dir_is_the_same_for_the_same_session_across_processes() {
        let id = SessionId::new_v4();
        assert_eq!(runtime_dir_path(id), runtime_dir_path(id));
        let dir = runtime_dir(id).unwrap();
        assert_eq!(dir, runtime_dir_path(id));
        let _ = std::fs::remove_dir_all(dir);
    }
}
