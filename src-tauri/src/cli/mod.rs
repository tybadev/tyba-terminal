//! `tyba ls` e companhia: a CLI fina sobre o app ABERTO.
//!
//! O mesmo binário do app, num modo (como o `tyba _hook`): `tyba ls` fala com
//! o socket de controle do app que está rodando e imprime o que ele responde.
//! A CLI não fala com o daemon: com o app fechado ela sai com 4, mesmo com
//! os terminais vivos no daemon (macOS e Linux).
//!
//! Contrato (plano `tyba-cli`): alvo por ID → rótulo → posição → sufixo
//! ([`target`]); `--json` estável; códigos de saída abaixo; `TYBA_SESSION` e
//! `TYBA_PANE` no env de todo pane.

pub mod events;
pub mod idempotency;
pub mod target;
pub mod waiters;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod server;

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::layout::LayoutState;
use crate::session::{
    redact, AgentRunnerKind, ObservedState, Session, SessionId, SessionKind, SessionStatus,
};

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_TARGET: i32 = 3;
pub const EXIT_NOT_RUNNING: i32 = 4;
/// `tyba wait --for`: o prazo acabou com o comando ainda rodando. O mesmo
/// código do `timeout(1)`.
pub const EXIT_TIMEOUT: i32 = 124;
/// Ctrl-C: o shell já reporta 128+SIGINT quando o sinal mata o processo.
pub const EXIT_INTERRUPTED: i32 = 130;

pub const PROTOCOL_VERSION: u32 = 1;
const CONTROL_SOCKET_FILE: &str = "control.sock";
const SUBCOMMANDS: &[&str] = &[
    "ls", "capture", "run", "events", "send", "skill", "focus", "close", "resize", "zoom", "swap",
    "move", "whoami", "wait", "help", "--help", "-h",
];
const CLI_MODE: &str = "_cli";
/// A skill que ensina o Claude Code a usar a CLI (`tyba skill`).
const SKILL: &str = include_str!("skill.md");
/// A linha que marca um `SKILL.md` como nosso: só esse o `install` sobrescreve.
const SKILL_MARKER: &str = "<!-- Gerado por `tyba skill`.";

const USAGE: &str = "\
uso:
  tyba ls [--json]       sessões e panes do TYBA aberto, com o estado do agente
  tyba whoami [--json]   o pane de onde você chama (TYBA_PANE): sessão,
                         workspace, pasta e se ele ainda existe no TYBA; pane
                         que não existe mais sai com 3
  tyba capture <pane> [--lines N] [--trim] [--unwrap] [--json]
                         o scrollback do pane, já redigido (sem segredos),
                         linha por linha como na tela; --trim tira as linhas
                         em branco do fim; --unwrap junta as linhas que o
                         terminal quebrou por largura
  tyba run [--wait] [--split] [--cwd DIR] [--idempotency-key K] [--json] -- <comando>
                         abre uma aba com um shell e digita o comando nela;
                         com --split, divide o seu pane (lado a lado) em vez
                         de abrir aba, e o foco fica com você; com --wait,
                         espera o fim e devolve a saída (redigida) e sai com
                         o código do comando
  tyba wait <pane> [--for DURAÇÃO] [--json]
                         espera o comando que está rodando no pane terminar e
                         sai com o código dele; sem comando rodando, sai na
                         hora com o código do último (0 se nenhum rodou);
                         --for (30s, 5m, 1h, 500ms; número = segundos) limita
                         a espera: passou do prazo, sai com 124
  tyba send <pane> [--idempotency-key K] [--json] [--] <texto>
                         manda o texto ao agente (claude, codex) do pane, só
                         com ele parado esperando você; nunca a um shell nem
                         a um prompt de permissão
  tyba focus <pane>      leva o foco (workspace, aba e pane) para o pane
  tyba focus --left|--right|--up|--down
                         foca o vizinho do pane com foco naquela direção
  tyba focus --back      volta ao pane que tinha o foco antes
  tyba zoom <pane>       marca o pane como maximizado na aba (de novo desfaz)
                         e foca nele; por enquanto só no estado do app: a
                         tela ainda não desenha o zoom (chega com a UI)
  tyba swap <pane> <pane>
                         troca os dois de lugar; o foco fica na mesma aba
  tyba move <pane> <left|right|up|down> <outro> [N]
                         leva o pane para aquele lado do outro (até em outra
                         aba), com o mesmo processo; N = % (10–90) que ele
                         ocupa ali; recusa tirar o último pane de um
                         workspace
  tyba close <pane>      fecha o pane, como o × do app; recusa agente
                         rodando ou esperando você (feche pelo app)
  tyba resize <pane> <N> o pane passa a ocupar N% (10–90) do split em volta
  tyba skill             imprime a skill do Claude Code para esta CLI
  tyba skill install     instala (ou atualiza) a skill no Claude Code e no
                         Codex: <home>/skills/tyba/SKILL.md, para cada um que
                         existir (CLAUDE_CONFIG_DIR ou ~/.claude, CODEX_HOME
                         ou ~/.codex); nunca sobrescreve um SKILL.md que não
                         seja do tyba
  tyba events [--json]   o que muda no TYBA aberto (pane abriu/fechou, estado
                         do agente), uma linha por mudança, até o app fechar;
                         o app empurra cada mudança na hora. Com --json, cada
                         linha leva `seq` (sem buraco na conexão) e
                         `revision` (sobe a cada mudança no app); se a CLI
                         não acompanhar, ela relê o estado e segue, e as
                         linhas da releitura vêm sem `seq`

--idempotency-key K (run e send): repetir o mesmo pedido com a mesma chave
devolve a resposta da primeira vez em vez de rodar de novo (até 10 min;
chave de 1 a 128 caracteres de A-Z a-z 0-9 . _ : -).

<pane>: id, rótulo, posição no `tyba ls` ou sufixo do id, nessa ordem.
<comando>: uma linha de shell (`tyba run -- 'cargo test | tail'`). Passa
pelo guarda-corpo do TYBA, e o shell nasce com o hook pre-push dele.

A CLI fala com o app aberto: com o TYBA fechado, ela sai com 4. No macOS e
no Linux, com o processo das sessões de pé, os terminais seguem rodando e
voltam quando o app abre; sem ele, fecham com o app.
Saída: 0 ok, 1 falha, 2 uso inválido, 3 alvo não achado/ambíguo,
       4 TYBA não está aberto, 124 prazo do `wait --for` acabou,
       130 interrompido. `run --wait` e `wait` saem com o código do comando.";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    pub v: u32,
    pub op: String,
    /// `capture`: o alvo, como o dono digitou (ver [`target`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// `capture --lines N`: só as últimas N linhas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    /// `capture --trim`: sem as linhas em branco do fim.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trim: bool,
    /// `capture --unwrap`: as linhas que o terminal quebrou por largura voltam
    /// inteiras.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unwrap: bool,
    /// `wait --for`: quanto esperar, em ms. Sem ele, até o comando acabar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// `run`: a linha de shell a digitar no pane novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// `run --cwd`: a pasta do pane novo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `run --wait`: responde só quando o comando termina.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait: bool,
    /// `run --split`: o pane de quem chamou (`TYBA_PANE`), que o pane novo
    /// divide lado a lado. Sem ele, o `run` abre uma aba.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_of: Option<String>,
    /// `resize`: a parte do split, em %, que o pane passa a ocupar (10–90).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// `send`: o texto a entregar ao agente do pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `swap`: o segundo pane; `move`: a âncora. Como o dono digitou.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
    /// `move`: o lado da âncora; `focus --<direção>`: a direção, ou `back`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// `run`/`send --idempotency-key`: repetir a chave com o mesmo pedido
    /// devolve a resposta anterior em vez de rodar de novo
    /// ([`idempotency`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlResponse {
    pub v: u32,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl ControlResponse {
    pub fn ok(result: serde_json::Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            code: None,
            error: None,
            result: Some(result),
        }
    }

    pub fn error(code: i32, message: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            code: Some(code),
            error: Some(message.into()),
            result: None,
        }
    }
}

// ================================ `tyba ls` ================================

/// A saída do `tyba ls --json`. Campos estáveis: só se acrescenta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub workspaces: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub id: String,
    pub name: String,
    pub active: bool,
    pub panes: Vec<PaneEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneEntry {
    /// O mesmo valor de `TYBA_PANE` no env do pane.
    pub id: String,
    /// 1-based, contando todos os panes na ordem desta lista.
    pub position: usize,
    /// O título do pane, redigido.
    pub label: String,
    /// `shell`, `agent`, `ssh` ou `container`.
    pub kind: String,
    pub agent: Option<AgentEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEntry {
    /// `claude`, `codex`, ou o id do manifesto que reconheceu a tela.
    pub name: String,
    /// `running`, `awaiting_input`, `idle`, `exited`, `failed`; `null` quando
    /// o sinal não diz.
    pub state: Option<String>,
    /// `true` = palpite de tela (agente que o TYBA não abriu), sem hook.
    pub observed: bool,
}

/// O layout na ordem da tela: workspaces, abas, panes da esquerda para a
/// direita. Pane de sessão que o core não conhece fica de fora.
pub fn build_listing(layout: &LayoutState, sessions: &[Session]) -> Listing {
    let mut position = 0;
    let workspaces = layout
        .workspaces
        .iter()
        .map(|ws| {
            let mut ids = Vec::new();
            for tab in &ws.tabs {
                if let Some(root) = &tab.root {
                    root.leaf_sessions(&mut ids);
                }
            }
            let panes = ids
                .iter()
                .filter_map(|id| sessions.iter().find(|s| s.id == *id))
                .map(|s| {
                    position += 1;
                    PaneEntry {
                        id: s.id.to_string(),
                        position,
                        label: redact::redact(&s.title).into_owned(),
                        kind: kind_name(&s.kind).into(),
                        agent: agent_of(s),
                    }
                })
                .collect();
            WorkspaceEntry {
                id: ws.id.to_string(),
                name: redact::redact(&ws.name).into_owned(),
                active: layout.active_workspace == Some(ws.id),
                panes,
            }
        })
        .collect();
    Listing { workspaces }
}

fn kind_name(kind: &SessionKind) -> &'static str {
    match kind {
        SessionKind::Shell => "shell",
        SessionKind::Agent { .. } => "agent",
        SessionKind::Ssh { .. } => "ssh",
        SessionKind::Container { .. } => "container",
        SessionKind::Remote { .. } => "remote",
    }
}

/// O agente que o quadro de agentes mostraria: o gerenciado pelo `status`;
/// o deduzido da tela pelo palpite (`observed`), nunca pelo `status` do
/// shell, que está sempre "rodando".
fn agent_of(session: &Session) -> Option<AgentEntry> {
    match &session.kind {
        SessionKind::Agent { runner } => Some(AgentEntry {
            name: match runner {
                AgentRunnerKind::ClaudeCode => "claude".into(),
                AgentRunnerKind::Codex => "codex".into(),
                AgentRunnerKind::Opencode => "opencode".into(),
                AgentRunnerKind::Custom(name) => redact::redact(name).into_owned(),
            },
            state: Some(
                match session.status {
                    SessionStatus::Running => "running",
                    SessionStatus::AwaitingInput { .. } => "awaiting_input",
                    SessionStatus::Idle { .. } => "idle",
                    SessionStatus::Exited { .. } => "exited",
                    SessionStatus::Failed { .. } => "failed",
                }
                .into(),
            ),
            observed: false,
        }),
        _ => session.observed.as_ref().map(|seen| AgentEntry {
            name: seen.agent.clone(),
            state: seen.state.map(|s| {
                match s {
                    ObservedState::Running => "running",
                    ObservedState::AwaitingInput => "awaiting_input",
                    ObservedState::Idle => "idle",
                }
                .into()
            }),
            observed: true,
        }),
    }
}

/// A saída do `tyba capture --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureResult {
    pub pane: String,
    /// Já redigidas: o texto cru nunca sai do app.
    pub lines: Vec<String>,
}

/// A saída do `tyba whoami --json`. Campos estáveis: só se acrescenta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoamiResult {
    /// O `TYBA_PANE` de quem perguntou.
    pub pane: String,
    /// A sessão do core (`TYBA_SESSION`): hoje o mesmo id do pane.
    pub session: String,
    /// A sessão ainda existe no TYBA aberto.
    pub exists: bool,
    /// O workspace onde o pane está na tela; `null` fora do layout.
    pub workspace: Option<String>,
    /// O título do pane, redigido.
    pub label: Option<String>,
    /// A pasta da sessão, redigida; `null` quando o core não sabe.
    pub cwd: Option<String>,
}

/// A saída do `tyba wait --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitResult {
    pub pane: String,
    /// O código do comando; `null` quando o shell não disse (ou, sem
    /// `waited`, quando nenhum comando fechou ainda no pane).
    pub exit_code: Option<i32>,
    /// `true`: havia um comando rodando e ele terminou. `false`: o shell já
    /// estava no prompt, e `exit_code` é o do último comando.
    pub waited: bool,
}

/// A saída de `tyba focus|close|resize|zoom|swap|move --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutResult {
    /// O pane mexido; no foco por direção ou `--back`, o que ganhou o foco.
    pub pane: String,
    /// `zoom`: se o pane ficou maximizado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed: Option<bool>,
}

/// `tyba close` recusa o que o × do app perguntaria antes: agente rodando
/// ou esperando você. A CLI não tem como perguntar ao dono.
pub fn close_refusal(session: &Session) -> Option<&'static str> {
    match (&session.kind, &session.status) {
        (
            SessionKind::Agent { .. },
            SessionStatus::Running | SessionStatus::AwaitingInput { .. },
        ) => Some("o agente do pane está rodando ou esperando você; feche pelo app"),
        _ => None,
    }
}

/// A saída do `tyba run --json`. Sem `--wait`, só o `pane`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    pub pane: String,
    /// O código do comando; `null` quando o shell não disse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// A saída do comando, já redigida.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
}

/// A saída do `tyba send --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendResult {
    pub pane: String,
    /// O agente começou o turno com o texto (o hook disse), dentro do prazo.
    pub delivered: bool,
}

/// O texto do `send`, conferido antes de olhar o pane. Recusa o mesmo que o
/// `run` (vazio, caractere de controle, o que o guarda-corpo recusa) e mais:
/// - comando de barra (`/exit`, `/quit`…) e `exit`/`quit` soltos: fecham o
///   agente, e o que vier depois cairia no shell de trás, sem o hook;
/// - qualquer `/…`, porque o dono instala comandos próprios e a CLI não sabe
///   o que cada um faz.
pub fn checked_send_text(request: &ControlRequest) -> Result<String, ControlResponse> {
    let raw = request.text.as_deref().unwrap_or("");
    let text = raw.trim();
    if text.is_empty() {
        return Err(ControlResponse::error(EXIT_USAGE, "falta o texto"));
    }
    if raw.chars().any(char::is_control) {
        return Err(ControlResponse::error(
            EXIT_USAGE,
            "o texto tem quebra de linha, TAB ou caractere de controle; mande uma linha só",
        ));
    }
    // `!…` é o modo shell do Claude Code e do Codex: roda direto, sem
    // ferramenta, e o hook do guarda-corpo (`PreToolUse`) nunca vê.
    if text.starts_with('!') {
        return Err(ControlResponse::error(
            EXIT_FAILURE,
            "texto que começa com `!` vira comando de shell no agente; use `tyba run`",
        ));
    }
    if text.starts_with('/') || ["exit", "quit"].contains(&text.to_lowercase().as_str()) {
        return Err(ControlResponse::error(
            EXIT_FAILURE,
            "comando de barra e exit/quit não passam pelo `tyba send`; digite no pane",
        ));
    }
    if let Some(reason) = crate::agent::guard_rail::guard_rail(text) {
        return Err(ControlResponse::error(EXIT_FAILURE, reason));
    }
    Ok(text.to_string())
}

/// O que vai ser escrito no pane de um agente.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendInput {
    /// O texto do `tyba send` (e da fila de prompts).
    Text,
    /// A ação "Negar" do aviso do sistema: só `Esc`, nunca outro byte.
    NotificationDeny,
}

impl SendInput {
    /// Os bytes que a entrada escreve, quando são fixos. O `Esc` do "Negar"
    /// mora aqui, e não em quem chama, para a exceção não virar canal de
    /// texto.
    pub const fn fixed_bytes(self) -> Option<&'static [u8]> {
        match self {
            SendInput::Text => None,
            SendInput::NotificationDeny => Some(b"\x1b"),
        }
    }
}

/// Por que o `send` NÃO escreve neste pane (`None` = pode). Só entrega a um
/// agente parado esperando o próximo prompt:
/// - `agent_in_front`: o agente é quem está na frente do terminal (sessão de
///   agente, ou o claude/codex digitado no shell como grupo em primeiro
///   plano). Sem isso o texto viraria comando de um shell sem o hook
///   pre-push, ou entrada de outro programa;
/// - `status` `Idle`, que só vem de hook (fim de turno). Trabalhando, o
///   agente pode abrir um prompt de permissão a qualquer instante, e um
///   texto que começa com `1` o aprovaria; esperando aprovação, é o próprio
///   prompt. A fila de prompts usa a mesma régua;
/// - `at_prompt`: o shell do pane está no prompt (o agente saiu): recusa.
///
/// Exceção, estreita: [`SendInput::NotificationDeny`] escreve só `Esc`
/// ([`SendInput::fixed_bytes`]) e só com o prompt NATIVO de permissão aberto
/// (o contrário do `Idle`): o `Esc` ali nega o pedido, e em qualquer outro
/// estado poderia interromper o turno. Aprovar não tem exceção nenhuma.
pub fn send_refusal(
    input: SendInput,
    agent_in_front: bool,
    status: &crate::session::SessionStatus,
    at_prompt: Option<bool>,
) -> Option<&'static str> {
    if !agent_in_front || at_prompt == Some(true) {
        return Some("nenhum agente no pane; para rodar comando, use `tyba run`");
    }
    match input {
        SendInput::Text => {
            if !matches!(status, crate::session::SessionStatus::Idle { .. }) {
                return Some(
                    "o agente não está parado esperando você (trabalhando ou pedindo permissão); tente quando o turno acabar",
                );
            }
        }
        SendInput::NotificationDeny => {
            if !crate::status::agent_events::is_native_prompt(status) {
                return Some("o agente não está mais no prompt de permissão");
            }
        }
    }
    None
}

/// A resposta do `run --wait` cujo cliente parou de esperar depois de o
/// comando já ter sido digitado. É ela que a idempotência guarda: quem repetir
/// com a mesma chave fica sabendo do pane, e nunca roda de novo às cegas.
pub fn abandoned_run(pane: &str) -> ControlResponse {
    ControlResponse {
        result: Some(serde_json::json!({ "pane": pane })),
        ..ControlResponse::error(
            EXIT_FAILURE,
            format!(
                "o comando já foi digitado no pane {pane} e segue rodando; quem pediu parou de esperar. Veja com `tyba capture {pane}`"
            ),
        )
    }
}

/// Espera o agente começar o turno (`started`) até `deadline`. De propósito
/// sem olhar se o cliente ainda está lá: o texto já foi enviado, e a resposta
/// (que a idempotência guarda) tem de dizer se ele entrou, não que o cliente
/// saiu.
pub fn confirm_delivery(
    started: impl Fn() -> bool,
    deadline: std::time::Instant,
    step: std::time::Duration,
) -> bool {
    loop {
        if started() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(step);
    }
}

/// O comando do `run`, conferido antes de qualquer pane nascer. Recusa:
/// - linha vazia;
/// - caractere de controle (quebra de linha, TAB, `ESC`, `^C`…): o texto é
///   DIGITADO num shell, e o editor de linha age neles depois do guarda-corpo
///   ter olhado: um `\n` vira dois comandos, um TAB completa `unset GIT_CONFI`
///   para `GIT_CONFIG_COUNT` (no TAB, use `$'\t'`);
/// - o que o guarda-corpo fixo recusa (merge/aprovação de PR, desligar o
///   hook pre-push), com a mesma mensagem que o agente recebe.
pub fn checked_run_command(request: &ControlRequest) -> Result<String, ControlResponse> {
    let raw = request.command.as_deref().unwrap_or("");
    let command = raw.trim();
    if command.is_empty() {
        return Err(ControlResponse::error(EXIT_USAGE, "falta o comando"));
    }
    // No texto CRU: o `trim` também come TAB e quebra de linha das pontas.
    if raw.chars().any(char::is_control) {
        return Err(ControlResponse::error(
            EXIT_USAGE,
            "o comando tem quebra de linha, TAB ou caractere de controle; mande uma linha só",
        ));
    }
    if let Some(reason) = crate::agent::guard_rail::guard_rail(command) {
        return Err(ControlResponse::error(EXIT_FAILURE, reason));
    }
    Ok(command.to_string())
}

/// A linha que o `run` digita: o comando inteiro entre aspas simples, dentro
/// de um `eval`. O shell interativo expande histórico (`!#:1`, `!?texto?`)
/// na linha DIGITADA, antes de rodar — o guarda-corpo veria uma coisa e o
/// shell rodaria outra. Entre aspas simples nem o bash nem o zsh expandem `!`,
/// e o `eval` não expande histórico; funções e aliases do dono seguem valendo.
pub fn typed_run_line(command: &str) -> String {
    format!("eval '{}'", command.replace('\'', "'\\''"))
}

/// O bloco que fechou, já como resposta: texto extraído no tamanho da tela e
/// redigido antes de sair do app.
pub fn run_result(pane: String, done: waiters::Done) -> RunResult {
    let (lines, _) = crate::blocks::extract_lines(&done.bytes, done.cols, done.rows);
    let lines = crate::blocks::redact_lines(lines)
        .into_iter()
        .map(|l| l.text)
        .collect();
    RunResult {
        pane,
        exit_code: done.exit_code,
        lines: Some(lines),
    }
}

/// Lado do app: responde um pedido já autenticado (peer do mesmo usuário).
/// `scrollback` lê as linhas CRUAS de um pane (`PtyPool::scrollback_rows`);
/// a redação acontece aqui, antes de qualquer byte sair.
pub fn handle(
    request: &ControlRequest,
    layout: &LayoutState,
    sessions: &[Session],
    scrollback: impl Fn(SessionId) -> Option<Vec<ScreenRow>>,
) -> ControlResponse {
    let to_response = |value: Result<serde_json::Value, serde_json::Error>| match value {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    };
    match request.op.as_str() {
        "ls" => to_response(serde_json::to_value(build_listing(layout, sessions))),
        "capture" => {
            let listing = build_listing(layout, sessions);
            let pane = match resolve_pane(&listing, request.target.as_deref().unwrap_or("")) {
                Ok(pane) => pane,
                Err(response) => return response,
            };
            let Some(raw) = SessionId::parse_str(&pane).ok().and_then(&scrollback) else {
                return ControlResponse::error(EXIT_FAILURE, "o pane não tem terminal vivo");
            };
            to_response(serde_json::to_value(CaptureResult {
                pane,
                lines: capture_lines(raw, request),
            }))
        }
        "whoami" => {
            let pane = request.target.as_deref().unwrap_or("").trim();
            if pane.is_empty() {
                return ControlResponse::error(EXIT_USAGE, "falta o pane (TYBA_PANE)");
            }
            to_response(serde_json::to_value(whoami(layout, sessions, pane)))
        }
        other => ControlResponse::error(EXIT_USAGE, format!("operação desconhecida: {other}")),
    }
}

/// O id do pane que `target` nomeia, ou a resposta de erro do contrato.
/// O alvo, como o dono digitou, para o id do pane (o mesmo contrato do
/// `capture`).
pub fn resolve_target(
    layout: &LayoutState,
    sessions: &[Session],
    target: &str,
) -> Result<String, ControlResponse> {
    resolve_pane(&build_listing(layout, sessions), target)
}

fn resolve_pane(listing: &Listing, target: &str) -> Result<String, ControlResponse> {
    let panes: Vec<&PaneEntry> = listing.workspaces.iter().flat_map(|w| &w.panes).collect();
    let refs: Vec<target::PaneRef<'_>> = panes
        .iter()
        .map(|p| target::PaneRef {
            id: &p.id,
            label: &p.label,
            position: p.position,
        })
        .collect();
    match target::resolve(&refs, target) {
        Ok(i) => Ok(panes[i].id.clone()),
        Err(target::TargetError::Empty) => Err(ControlResponse::error(EXIT_USAGE, "falta o pane")),
        Err(target::TargetError::NotFound) => Err(ControlResponse::error(
            EXIT_TARGET,
            format!("nenhum pane chamado '{target}' (veja `tyba ls`)"),
        )),
        Err(target::TargetError::Ambiguous(ids)) => Err(ControlResponse::error(
            EXIT_TARGET,
            format!("'{target}' é ambíguo: {}", ids.join(", ")),
        )),
    }
}

pub use crate::pty::ScreenRow;

/// O `capture`, das linhas físicas do terminal ao que sai do app:
/// 1. junta as linhas que o terminal quebrou por largura (`wrapped`) numa
///    linha lógica e redige o scrollback INTEIRO por linha lógica: um
///    segredo partido pela largura só casa inteiro, e a chave PEM depende
///    das linhas de antes (o BEGIN);
/// 2. sem `--unwrap`, devolve as linhas como na tela; a lógica que a
///    redação mexeu sai inteira (já redigida), porque parti-la de novo
///    exigiria adivinhar a largura do que entrou no lugar;
/// 3. `--trim` tira as linhas em branco do fim (a tela abaixo do cursor);
/// 4. só então corta as últimas `lines`: cortar antes deixaria o corpo de
///    uma chave passar.
pub fn capture_lines(rows: Vec<ScreenRow>, request: &ControlRequest) -> Vec<String> {
    let mut logical: Vec<(String, Vec<String>)> = Vec::new();
    let mut text = String::new();
    let mut physical = Vec::new();
    for row in rows {
        physical.push(row.text.trim_end().to_string());
        if row.wrapped {
            text.push_str(&row.text);
        } else {
            text.push_str(row.text.trim_end());
            logical.push((std::mem::take(&mut text), std::mem::take(&mut physical)));
        }
    }
    if !physical.is_empty() {
        logical.push((text, physical));
    }
    let redacted = crate::blocks::redact_lines(
        logical
            .iter()
            .map(|(text, _)| crate::blocks::LogicalLine {
                text: text.clone(),
                runs: Vec::new(),
            })
            .collect(),
    );
    let mut out = Vec::new();
    for ((original, physical), redacted) in logical.into_iter().zip(redacted) {
        if request.unwrap || redacted.text != original {
            out.push(redacted.text);
        } else {
            out.extend(physical);
        }
    }
    if request.trim {
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
    }
    if let Some(n) = request.lines {
        out.drain(..out.len().saturating_sub(n));
    }
    out
}

/// O `whoami` do pane `pane` (o `TYBA_PANE` de quem chamou). Pane que o core
/// não conhece vem com `exists: false`; quem decide o código é o cliente.
pub fn whoami(layout: &LayoutState, sessions: &[Session], pane: &str) -> WhoamiResult {
    let session = SessionId::parse_str(pane)
        .ok()
        .and_then(|id| sessions.iter().find(|s| s.id == id));
    let listing = build_listing(layout, sessions);
    let placed = listing
        .workspaces
        .iter()
        .find_map(|w| w.panes.iter().find(|p| p.id == pane).map(|p| (w, p)));
    WhoamiResult {
        pane: pane.to_string(),
        session: pane.to_string(),
        exists: session.is_some(),
        workspace: placed.map(|(w, _)| w.name.clone()),
        label: placed.map(|(_, p)| p.label.clone()),
        cwd: session
            .and_then(|s| s.cwd.as_ref())
            .map(|dir| redact::redact(&dir.to_string_lossy()).into_owned()),
    }
}

/// `--for`: `500ms`, `30s`, `5m`, `1h`; número sozinho = segundos. Em ms,
/// maior que zero.
fn parse_duration(text: &str) -> Result<u64, String> {
    let bad = || format!("--for pede uma duração como 30s, 5m, 1h ou 500ms, veio '{text}'");
    let (number, unit_ms) = if let Some(n) = text.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = text.strip_suffix('s') {
        (n, 1_000)
    } else if let Some(n) = text.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = text.strip_suffix('h') {
        (n, 3_600_000)
    } else {
        (text, 1_000)
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit_ms))
        .filter(|ms| *ms > 0)
        .ok_or_else(bad)
}

// ================================ cliente ================================

/// Onde o app liga o socket de controle: a mesma pasta privada do canal
/// shim↔core (`tyba` ou `tyba-dev`, por usuário).
pub fn resolve_control_socket_path() -> PathBuf {
    crate::hook_ipc::channel::resolve_channel_socket_path().with_file_name(CONTROL_SOCKET_FILE)
}

/// `tyba ls …` no `main`, antes do app. Dois jeitos de entrar:
/// - `tyba _cli <sub> …` — o que o `tyba` do PATH do pane chama. Sempre CLI:
///   subcomando desconhecido sai com 2, nunca abre o app.
/// - `<binário> ls …` direto — só os subcomandos conhecidos; qualquer outro
///   primeiro argumento devolve `None` e o app sobe normalmente.
pub fn maybe_run_cli_mode() -> Option<i32> {
    let args = cli_args(std::env::args().skip(1).collect())?;
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    Some(run(
        &args,
        &resolve_control_socket_path(),
        &mut stdout.lock(),
        &mut stderr.lock(),
    ))
}

/// Os argumentos da CLI, ou `None` quando o binário deve subir o app. `help`,
/// `--help` e `-h` contam como subcomando: chamados direto no binário do app,
/// imprimem a ajuda em vez de abrir uma segunda instância.
fn cli_args(mut args: Vec<String>) -> Option<Vec<String>> {
    let first = args.first()?.as_str();
    if first == CLI_MODE {
        args.remove(0);
    } else if !SUBCOMMANDS.contains(&first) {
        return None;
    }
    Some(args)
}

/// Onde cada agente lê skills: o Claude Code em `CLAUDE_CONFIG_DIR` (senão
/// `~/.claude`), o Codex em `CODEX_HOME` (senão `~/.codex`).
fn skill_homes(
    env: impl Fn(&str) -> Option<String>,
    home: Option<PathBuf>,
) -> Vec<(&'static str, PathBuf)> {
    [
        ("claude", "CLAUDE_CONFIG_DIR", ".claude"),
        ("codex", "CODEX_HOME", ".codex"),
    ]
    .into_iter()
    .filter_map(|(agent, var, default)| {
        let dir = env(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(default)))?;
        Some((agent, dir))
    })
    .collect()
}

/// `tyba skill install`: grava a skill em `<home>/skills/tyba/SKILL.md` de
/// cada agente instalado (a pasta dele existe). Agente ausente é pulado; um
/// `SKILL.md` que não é nosso fica como está e a saída é 1.
fn install_skill(homes: &[(&str, PathBuf)], out: &mut impl Write, err: &mut impl Write) -> i32 {
    let mut installed = 0;
    let mut refused = false;
    for (agent, home) in homes {
        if !home.is_dir() {
            let _ = writeln!(out, "{agent}: {} não existe, pulado", home.display());
            continue;
        }
        let dir = home.join("skills").join("tyba");
        let file = dir.join("SKILL.md");
        if let Ok(existing) = std::fs::read_to_string(&file) {
            if !existing.contains(SKILL_MARKER) {
                let _ = writeln!(
                    err,
                    "tyba: {agent}: {} não foi gerado pelo tyba; não sobrescrevi",
                    file.display()
                );
                refused = true;
                continue;
            }
        }
        match std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, SKILL)) {
            Ok(()) => {
                installed += 1;
                let _ = writeln!(out, "{agent}: {}", file.display());
            }
            Err(e) => {
                let _ = writeln!(err, "tyba: {agent}: {}: {e}", file.display());
                refused = true;
            }
        }
    }
    if refused || installed == 0 {
        if installed == 0 && !refused {
            let _ = writeln!(err, "tyba: nem Claude Code nem Codex instalados");
        }
        return EXIT_FAILURE;
    }
    EXIT_OK
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    request: ControlRequest,
    json: bool,
    /// `run --split`: o pane de origem vem do env, no [`run`], não daqui.
    split: bool,
}

/// O pane que o `run --split` divide: o `TYBA_PANE` de quem chamou. Fora de
/// um pane do TYBA não há o que dividir — erro de uso, antes de conectar.
fn split_origin(pane: Option<String>) -> Result<String, String> {
    pane.filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "--split só funciona dentro de um pane do TYBA (falta TYBA_PANE)".into())
}

fn parse_args(args: &[String]) -> Result<Invocation, String> {
    let (op, rest) = args.split_first().ok_or("falta o subcomando")?;
    let mut json = false;
    let mut lines = None;
    let mut wait = false;
    let mut split = false;
    let mut trim = false;
    let mut unwrap = false;
    let mut timeout_ms = None;
    let mut direction: Option<String> = None;
    let mut idempotency_key = None;
    let mut cwd = None;
    let mut command = None;
    let mut positional = Vec::new();
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let value = match arg.as_str() {
            "--json" => {
                json = true;
                continue;
            }
            "--wait" if op == "run" => {
                wait = true;
                continue;
            }
            "--split" if op == "run" => {
                split = true;
                continue;
            }
            "--trim" if op == "capture" => {
                trim = true;
                continue;
            }
            "--unwrap" if op == "capture" => {
                unwrap = true;
                continue;
            }
            "--for" if op == "wait" => {
                timeout_ms = Some(parse_duration(
                    rest.next().ok_or("--for pede uma duração")?,
                )?);
                continue;
            }
            flag @ ("--left" | "--right" | "--up" | "--down" | "--back") if op == "focus" => {
                if direction.is_some() {
                    return Err("`tyba focus` recebe uma direção só".into());
                }
                direction = Some(flag.trim_start_matches('-').into());
                continue;
            }
            "--idempotency-key" if op == "run" || op == "send" => {
                let key = rest.next().ok_or("--idempotency-key pede uma chave")?;
                if !idempotency::valid_key(key) {
                    return Err(format!(
                        "a chave tem de ter 1 a {} caracteres de A-Z a-z 0-9 . _ : -",
                        idempotency::MAX_KEY_LEN
                    ));
                }
                idempotency_key = Some(key.clone());
                continue;
            }
            "--cwd" if op == "run" => {
                let dir = PathBuf::from(rest.next().ok_or("--cwd pede uma pasta")?);
                // Relativo vale a partir de quem chamou, não da pasta do app.
                let dir = if dir.is_absolute() {
                    dir
                } else {
                    std::env::current_dir()
                        .map_err(|e| format!("--cwd relativo sem pasta atual: {e}"))?
                        .join(dir)
                };
                cwd = Some(dir.to_string_lossy().into_owned());
                continue;
            }
            "--" if op == "run" || op == "send" => {
                let words: Vec<&str> = rest.by_ref().map(String::as_str).collect();
                command = Some(words.join(" "));
                continue;
            }
            "--lines" => Some(rest.next().ok_or("--lines pede um número")?.as_str()),
            other => other.strip_prefix("--lines="),
        };
        match value {
            Some(n) => {
                lines = Some(
                    n.parse::<usize>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or(format!("--lines pede um número maior que zero, veio '{n}'"))?,
                );
            }
            None if arg.starts_with('-') && arg.len() > 1 => {
                return Err(format!("argumento desconhecido: {arg}"))
            }
            None => positional.push(arg.clone()),
        }
    }
    let request = |op: &str, target: Option<String>| ControlRequest {
        v: PROTOCOL_VERSION,
        op: op.into(),
        target,
        lines,
        ..Default::default()
    };
    match (op.as_str(), positional.as_slice()) {
        ("ls", []) if lines.is_none() => Ok(Invocation {
            request: request("ls", None),
            json,
            split: false,
        }),
        ("ls", _) => Err("`tyba ls` não recebe pane nem --lines".into()),
        ("capture", [target]) => Ok(Invocation {
            request: ControlRequest {
                trim,
                unwrap,
                ..request("capture", Some(target.clone()))
            },
            json,
            split: false,
        }),
        ("capture", []) => Err("falta o pane: `tyba capture <pane>`".into()),
        ("capture", _) => Err("`tyba capture` recebe um pane só".into()),
        ("run", []) if lines.is_none() => match command {
            Some(command) if !command.trim().is_empty() => Ok(Invocation {
                request: ControlRequest {
                    command: Some(command),
                    cwd,
                    wait,
                    idempotency_key,
                    ..request("run", None)
                },
                json,
                split,
            }),
            _ => Err("falta o comando: `tyba run -- <comando>`".into()),
        },
        ("events", []) if lines.is_none() => Ok(Invocation {
            request: request("events", None),
            json,
            split: false,
        }),
        ("events", _) => Err("`tyba events` não recebe pane nem --lines".into()),
        // O pane vem do `TYBA_PANE`, no [`run`].
        ("whoami", []) if lines.is_none() => Ok(Invocation {
            request: request("whoami", None),
            json,
            split: false,
        }),
        ("whoami", _) => Err("`tyba whoami` não recebe pane: usa o TYBA_PANE".into()),
        ("wait", [target]) if lines.is_none() => Ok(Invocation {
            request: ControlRequest {
                timeout_ms,
                ..request("wait", Some(target.clone()))
            },
            json,
            split: false,
        }),
        ("wait", _) => Err("uso: `tyba wait <pane> [--for 30s]`".into()),
        ("send", [target, words @ ..]) if lines.is_none() => {
            let text = match (command, words.is_empty()) {
                (Some(text), true) => text,
                (None, false) => words.join(" "),
                _ => return Err("o texto vem depois do pane, com ou sem `--`".into()),
            };
            if text.trim().is_empty() {
                return Err("falta o texto: `tyba send <pane> <texto>`".into());
            }
            Ok(Invocation {
                request: ControlRequest {
                    text: Some(text),
                    idempotency_key,
                    ..request("send", Some(target.clone()))
                },
                json,
                split: false,
            })
        }
        ("send", _) => Err("uso: `tyba send <pane> <texto>`".into()),
        ("focus", []) if lines.is_none() && direction.is_some() => Ok(Invocation {
            request: ControlRequest {
                direction,
                ..request("focus", None)
            },
            json,
            split: false,
        }),
        ("focus", _) if direction.is_some() => {
            Err("`tyba focus --<direção>` não recebe pane: parte do pane com foco".into())
        }
        (op @ ("focus" | "close" | "zoom"), [target]) if lines.is_none() => Ok(Invocation {
            request: request(op, Some(target.clone())),
            json,
            split: false,
        }),
        (op @ ("focus" | "close" | "zoom"), _) => Err(format!("uso: `tyba {op} <pane>`")),
        ("swap", [a, b]) if lines.is_none() => Ok(Invocation {
            request: ControlRequest {
                other: Some(b.clone()),
                ..request("swap", Some(a.clone()))
            },
            json,
            split: false,
        }),
        ("swap", _) => Err("uso: `tyba swap <pane> <pane>`".into()),
        ("move", [pane, side, anchor, rest @ ..]) if lines.is_none() && rest.len() <= 1 => {
            if crate::layout::arrange::Direction::parse(side).is_none() {
                return Err(format!("o lado é left, right, up ou down, veio '{side}'"));
            }
            let percent = match rest.first() {
                None => None,
                Some(n) => Some(parse_percent(n)?),
            };
            Ok(Invocation {
                request: ControlRequest {
                    other: Some(anchor.clone()),
                    direction: Some(side.clone()),
                    percent,
                    ..request("move", Some(pane.clone()))
                },
                json,
                split: false,
            })
        }
        ("move", _) => Err("uso: `tyba move <pane> <left|right|up|down> <outro> [10–90]`".into()),
        ("resize", [target, percent]) if lines.is_none() => {
            let percent = parse_percent(percent)?;
            Ok(Invocation {
                request: ControlRequest {
                    percent: Some(percent),
                    ..request("resize", Some(target.clone()))
                },
                json,
                split: false,
            })
        }
        ("resize", _) => Err("uso: `tyba resize <pane> <10–90>`".into()),
        ("run", _) => {
            Err("`tyba run` não recebe pane nem --lines; o comando vem depois de `--`".into())
        }
        (other, _) => Err(format!("subcomando desconhecido: {other}")),
    }
}

/// `N` ou `N%`, de 10 a 90 (`resize`, `move`).
fn parse_percent(text: &str) -> Result<u8, String> {
    text.trim_end_matches('%')
        .parse::<u8>()
        .ok()
        .filter(|n| (10..=90).contains(n))
        .ok_or(format!("o tamanho é um número de 10 a 90, veio '{text}'"))
}

/// O cliente inteiro, com o endereço e as saídas na mão (o teste usa um
/// socket num tempdir).
pub fn run(args: &[String], socket: &Path, out: &mut impl Write, err: &mut impl Write) -> i32 {
    if matches!(
        args.first().map(String::as_str),
        Some("help" | "--help" | "-h")
    ) {
        let _ = writeln!(out, "{USAGE}");
        return EXIT_OK;
    }
    if args.first().map(String::as_str) == Some("skill") {
        if args.get(1).map(String::as_str) == Some("install") && args.len() == 2 {
            let homes = skill_homes(|k| std::env::var(k).ok(), crate::ssh::home_dir());
            return install_skill(&homes, out, err);
        }
        if args.len() > 1 {
            let _ = writeln!(
                err,
                "tyba: uso: `tyba skill` ou `tyba skill install`\n\n{USAGE}"
            );
            return EXIT_USAGE;
        }
        return match out.write_all(SKILL.as_bytes()) {
            Ok(()) => EXIT_OK,
            Err(_) => EXIT_FAILURE,
        };
    }
    let mut invocation = match parse_args(args) {
        Ok(i) => i,
        Err(message) => {
            let _ = writeln!(err, "tyba: {message}\n\n{USAGE}");
            return EXIT_USAGE;
        }
    };
    if invocation.split {
        match split_origin(std::env::var("TYBA_PANE").ok()) {
            Ok(pane) => invocation.request.split_of = Some(pane),
            Err(message) => {
                let _ = writeln!(err, "tyba: {message}");
                return EXIT_USAGE;
            }
        }
    }
    if invocation.request.op == "whoami" {
        match std::env::var("TYBA_PANE")
            .ok()
            .filter(|p| !p.trim().is_empty())
        {
            Some(pane) => invocation.request.target = Some(pane),
            None => {
                let _ = writeln!(
                    err,
                    "tyba: você não está num pane do TYBA (falta TYBA_PANE)"
                );
                return EXIT_USAGE;
            }
        }
    }
    if invocation.request.op == "events" {
        return events::watch(socket, invocation.json, out, err);
    }
    let response = match exchange(socket, &invocation.request) {
        Ok(r) => r,
        Err((code, message)) => {
            let _ = writeln!(err, "tyba: {message}");
            return code;
        }
    };
    if !response.ok {
        let _ = writeln!(
            err,
            "tyba: {}",
            response
                .error
                .as_deref()
                .unwrap_or("o TYBA recusou o pedido")
        );
        return response.code.unwrap_or(EXIT_FAILURE);
    }
    let result = response.result.unwrap_or(serde_json::Value::Null);
    let exit = command_exit_code(&invocation, &result);
    if invocation.request.op == "whoami" && exit == EXIT_TARGET {
        let pane = result.get("pane").and_then(|p| p.as_str()).unwrap_or("");
        let _ = writeln!(
            err,
            "tyba: o pane {pane} (TYBA_PANE) não existe mais no TYBA aberto"
        );
    }
    let rendered = if invocation.json {
        Ok(format!("{result}\n"))
    } else if invocation.request.op == "capture" {
        serde_json::from_value::<CaptureResult>(result)
            .map(|c| c.lines.iter().map(|l| format!("{l}\n")).collect::<String>())
    } else if invocation.request.op == "run" {
        serde_json::from_value::<RunResult>(result).map(|r| match r.lines {
            Some(lines) => lines.iter().map(|l| format!("{l}\n")).collect(),
            None => format!("{}\n", r.pane),
        })
    } else if invocation.request.op == "whoami" {
        serde_json::from_value::<WhoamiResult>(result).map(|w| render_whoami(&w))
    } else if invocation.request.op == "wait" {
        // Como o `wait` do shell: o código diz tudo.
        Ok(String::new())
    } else if invocation.request.op == "send" {
        serde_json::from_value::<SendResult>(result).map(|r| {
            if r.delivered {
                format!("entregue a {}\n", r.pane)
            } else {
                format!("escrito em {}, mas o agente não começou o turno\n", r.pane)
            }
        })
    } else if matches!(
        invocation.request.op.as_str(),
        "focus" | "close" | "resize" | "zoom" | "swap" | "move"
    ) {
        // Deu certo, nada a dizer (como o `mv`); o `--json` leva o pane.
        Ok(String::new())
    } else {
        serde_json::from_value::<Listing>(result).map(|l| render_listing(&l))
    };
    let written = match rendered {
        Ok(text) => out.write_all(text.as_bytes()),
        Err(e) => {
            let _ = writeln!(err, "tyba: resposta inesperada do TYBA: {e}");
            return EXIT_FAILURE;
        }
    };
    match written {
        Ok(()) => exit,
        Err(_) => EXIT_FAILURE,
    }
}

/// `run --wait` sai com o código do comando, como o `ssh` e o `docker run`;
/// fora do 0..=255 (ou sem código) vira falha. O resto sai com 0.
fn command_exit_code(invocation: &Invocation, result: &serde_json::Value) -> i32 {
    if invocation.request.op == "send" {
        return match result.get("delivered").and_then(serde_json::Value::as_bool) {
            Some(true) => EXIT_OK,
            _ => EXIT_FAILURE,
        };
    }
    if invocation.request.op == "whoami" {
        return match result.get("exists").and_then(serde_json::Value::as_bool) {
            Some(true) => EXIT_OK,
            _ => EXIT_TARGET,
        };
    }
    if invocation.request.op == "wait" {
        let waited = result.get("waited").and_then(serde_json::Value::as_bool);
        return match result.get("exit_code").and_then(serde_json::Value::as_i64) {
            Some(code @ 0..=255) => code as i32,
            // Shell no prompt e nenhum comando fechou ainda: nada a esperar.
            None if waited == Some(false) => EXIT_OK,
            _ => EXIT_FAILURE,
        };
    }
    if invocation.request.op != "run" || !invocation.request.wait {
        return EXIT_OK;
    }
    match result.get("exit_code").and_then(serde_json::Value::as_i64) {
        Some(code @ 0..=255) => code as i32,
        _ => EXIT_FAILURE,
    }
}

fn render_listing(listing: &Listing) -> String {
    let mut text = String::new();
    for ws in &listing.workspaces {
        let mark = if ws.active { " (ativa)" } else { "" };
        text.push_str(&format!("{}{mark}\n", ws.name));
        for pane in &ws.panes {
            let short: String = pane.id.chars().filter(|c| *c != '-').collect();
            let short = &short[short.len().saturating_sub(8)..];
            let agent = pane
                .agent
                .as_ref()
                .map(|a| format!("  {} · {}", a.name, state_label(a.state.as_deref())))
                .unwrap_or_default();
            text.push_str(&format!(
                "  {:>3}  {short}  {}  [{}]{agent}\n",
                pane.position, pane.label, pane.kind
            ));
        }
    }
    if listing.workspaces.is_empty() {
        text.push_str("nenhuma sessão aberta\n");
    }
    text
}

fn render_whoami(w: &WhoamiResult) -> String {
    let mut text = format!("pane       {}\nsessão     {}\n", w.pane, w.session);
    if !w.exists {
        text.push_str("estado     não existe mais no TYBA aberto\n");
        return text;
    }
    let or_dash = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
    text.push_str(&format!("workspace  {}\n", or_dash(&w.workspace)));
    text.push_str(&format!("rótulo     {}\n", or_dash(&w.label)));
    text.push_str(&format!("pasta      {}\n", or_dash(&w.cwd)));
    text
}

fn state_label(state: Option<&str>) -> &'static str {
    match state {
        Some("running") => "rodando",
        Some("awaiting_input") => "esperando você",
        Some("idle") => "parado",
        Some("exited") => "saiu",
        Some("failed") => "falhou",
        _ => "sem sinal",
    }
}

/// Teto de uma linha de resposta: um scrollback inteiro cabe com folga.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exchange(socket: &Path, request: &ControlRequest) -> Result<ControlResponse, (i32, String)> {
    use std::io::{BufRead, BufReader, Read};

    // `run --wait` e `wait` esperam o comando, que pode levar horas: sem
    // teto (o `--for` do `wait` corre no app). O resto é leitura de estado, e
    // 10 s é muito.
    let timeout =
        (!request.wait && request.op != "wait").then(|| std::time::Duration::from_secs(10));
    let stream = open_request(socket, request, timeout)?;
    let failure = |e: std::io::Error| (EXIT_FAILURE, format!("falha falando com o TYBA: {e}"));
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_RESPONSE_BYTES))
        .read_line(&mut line)
        .map_err(failure)?;
    if line.is_empty() {
        return Err((EXIT_FAILURE, "o TYBA fechou a conexão sem responder".into()));
    }
    serde_json::from_str(line.trim_end())
        .map_err(|e| (EXIT_FAILURE, format!("resposta inválida do TYBA: {e}")))
}

/// Conecta (com as mesmas recusas de sempre: pasta que não é privada, peer de
/// outro usuário) e manda o pedido. Quem chama lê a resposta.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_request(
    socket: &Path,
    request: &ControlRequest,
    timeout: Option<std::time::Duration>,
) -> Result<std::os::unix::net::UnixStream, (i32, String)> {
    use std::os::unix::net::UnixStream;

    const NOT_RUNNING: &str = "o TYBA não está aberto (a CLI fala com o app aberto)";
    // Pasta que não é do usuário, ou aberta para os outros: alguém pode ter
    // plantado o socket. Recusa antes de conectar.
    if socket.parent().is_some_and(|dir| dir.exists())
        && !crate::hook_ipc::channel::socket_dir_is_ours(socket)
    {
        return Err((
            EXIT_FAILURE,
            "a pasta do socket de controle não é privada deste usuário; recusado".into(),
        ));
    }
    let stream = UnixStream::connect(socket).map_err(|_| (EXIT_NOT_RUNNING, NOT_RUNNING.into()))?;
    // E quem respondeu é do mesmo usuário, pelo kernel.
    let ours = crate::hook_ipc::peercred::peer_cred(&stream).is_some_and(|cred| {
        crate::hook_ipc::peercred::is_trusted_peer(&cred, unsafe { libc::getuid() })
    });
    if !ours {
        return Err((
            EXIT_FAILURE,
            "o socket de controle não é de um TYBA deste usuário; recusado".into(),
        ));
    }
    let failure = |e: std::io::Error| (EXIT_FAILURE, format!("falha falando com o TYBA: {e}"));
    let _ = stream.set_read_timeout(timeout);
    let mut payload = serde_json::to_vec(request).map_err(|e| (EXIT_FAILURE, e.to_string()))?;
    payload.push(b'\n');
    (&stream).write_all(&payload).map_err(failure)?;
    Ok(stream)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exchange(_socket: &Path, _request: &ControlRequest) -> Result<ControlResponse, (i32, String)> {
    Err((
        EXIT_FAILURE,
        "a CLI do TYBA ainda não existe neste sistema (só Linux e macOS)".into(),
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
