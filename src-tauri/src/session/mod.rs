pub mod cano;
pub mod cwd;
pub mod prints;
pub mod redact;
pub mod store;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use portable_pty::CommandBuilder;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

use crate::pty::{PtyError, SharedPtyPool};
use crate::session::store::{Store, StoreError};
use crate::ssh::classify::CanoFailure;

pub const EDITOR_PREF_KEY: &str = "pref.editor";
use crate::worktree::Worktree;

pub type SessionId = Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionKind {
    Shell,
    Agent {
        runner: AgentRunnerKind,
    },
    Ssh {
        host_id: String,
    },
    /// Shell/logs de container. `host_id` presente = o container roda num Host
    /// remoto: sem isso a sessão parece um shell local qualquer e o split cai na
    /// máquina errada (o `sh` do container não fala OSC 133, então não dá pra
    /// derivar do comando como se faz com o `ssh` digitado à mão).
    Container {
        host_id: Option<String>,
        container_id: String,
    },
    /// Sessão no daemon do TYBA num host SSH (R2): o PTY mora lá, o id é o
    /// dele. O banco guarda só o tipo, o host e o id (decisão 14) — nunca
    /// socket, pid nem `meta`. Nenhum pid dela é desta máquina.
    Remote {
        host_id: String,
    },
}

/// Marca o shell de um nó Terminal do Orbit para o rc instalar a função
/// `codex` (fatia 4). Ver `create_shell_session_as`.
pub const ORBIT_TERMINAL_ENV: &str = "TYBA_ORBIT_TERMINAL";

/// De quem é a sessão. A da grade vai ao banco e volta no boot; a de um nó
/// do Orbit é do run: nunca vai ao banco, então nunca volta como shell ou
/// agente morto na grade depois de o app fechar com ela viva.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionOwner {
    #[default]
    Grid,
    Orbit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunnerKind {
    ClaudeCode,
    Codex,
    #[serde(rename = "opencode")]
    Opencode,
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AwaitingReason {
    Approval,
    #[default]
    Reply,
    /// O prompt de permissão do próprio agente (Claude) está aberto no
    /// terminal da sessão. Não é o gate do TYBA: quem decide é o usuário, no
    /// prompt nativo; o TYBA só sabe que o agente está parado esperando.
    NativePrompt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    AwaitingInput {
        hint: Option<String>,
        #[serde(default)]
        reason: AwaitingReason,
    },
    Idle {
        #[serde(default)]
        summary: Option<String>,
    },
    Exited {
        code: i32,
    },
    Failed {
        reason: String,
    },
}

impl SessionStatus {
    /// O estado para o log de diagnóstico: sem `hint` nem `summary`, que são
    /// texto do agente.
    fn diag_label(&self) -> String {
        match self {
            SessionStatus::Running => "running".into(),
            SessionStatus::AwaitingInput { reason, .. } => format!("awaiting_input({reason:?})"),
            SessionStatus::Idle { .. } => "idle".into(),
            SessionStatus::Exited { code } => format!("exited({code})"),
            SessionStatus::Failed { reason } => format!("failed({reason})"),
        }
    }

    fn redacted(self) -> Self {
        match self {
            SessionStatus::AwaitingInput { hint, reason } => SessionStatus::AwaitingInput {
                hint: hint.map(|h| redact::redact(&h).into_owned()),
                reason,
            },
            SessionStatus::Idle { summary } => SessionStatus::Idle {
                summary: summary.map(|s| redact::redact(&s).into_owned()),
            },
            SessionStatus::Failed { reason } => SessionStatus::Failed {
                reason: redact::redact(&reason).into_owned(),
            },
            other => other,
        }
    }

    fn wants_attention(&self) -> bool {
        matches!(
            self,
            SessionStatus::AwaitingInput { .. }
                | SessionStatus::Idle { .. }
                | SessionStatus::Failed { .. }
        )
    }
}

/// A instalação do agente do TYBA (a pasta `agent-<id>/`) que o connect de
/// uma aba de host faz quando ela falta (SSH fase 2, quadro S5). Só existe
/// enquanto instala ou depois de falhar; nunca persistido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RemoteInstall {
    Installing,
    /// `detail` já redigido; vazio quando o erro não traz texto do host.
    Failed {
        detail: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    #[default]
    Live,
    Connecting,
    Reconnecting,
    Dropped,
    Failed,
}

/// O que a tela sugere que um agente está fazendo.
///
/// Vocabulário deliberadamente menor que o de [`SessionStatus`]: não há `Failed`
/// nem `Exited` porque a tela não sabe disso — um agente que morreu deixa a
/// última tela dele parada, indistinguível de um que está pensando.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedState {
    Running,
    AwaitingInput,
    Idle,
}

/// Do que um agente parado está esperando, quando ele mesmo diz — hoje só pelo
/// OSC 7501 (`kind=`). A tela não sabe distinguir, então o palpite de manifesto
/// nunca preenche isto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedWait {
    Permission,
    Question,
    Auth,
}

/// Agente **deduzido** da tela, numa sessão que o TYBA não lançou.
///
/// Mora em campo próprio, e não em [`SessionStatus`], por decisão de
/// arquitetura — ADR `2026-08-24-palpite-de-tela-nao-divide-campo-com-fato-de-hook`.
/// O ganho não é organização: é que "vence o último a escrever" deixa de ser
/// possível, em vez de ser proibido por uma regra que um call site futuro pode
/// esquecer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAgent {
    /// Id do manifesto que reconheceu a sessão (`codex`, `gemini`, …).
    pub agent: String,
    /// `None` significa **presença sem estado**: há um agente ali, e o sinal não
    /// diz o que ele está fazendo. É o caso do opencode e do Copilot CLI, cujo
    /// título identifica mas não carrega estado. A UI mostra "sem sinal" — nunca
    /// um ponto colorido fingindo saber.
    pub state: Option<ObservedState>,
    /// Só com `state == AwaitingInput` e só quando o programa disse (OSC 7501).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ObservedWait>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    pub id: SessionId,
    pub kind: SessionKind,
    pub title: String,
    pub repo_root: Option<PathBuf>,
    pub worktree: Option<Worktree>,
    pub status: SessionStatus,
    pub attention: bool,
    pub created_at: DateTime<Utc>,
    /// Pasta onde o processo subiu. É o que permite reabrir a sessão no mesmo
    /// lugar depois de fechar o app — sem ela o PTY morre e o pane fica órfão.
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub connection: ConnectionState,
    /// Por que o Cano não chegou a autenticar. `Some` só com `connection`
    /// em `failed`; campo à parte para `connection` continuar uma string.
    #[serde(default)]
    pub connection_failure: Option<CanoFailure>,
    /// Id da conversa nativa do agente (`claude --resume <id>`, `codex resume
    /// <id>`), lido do transcript/rollout que a própria CLI escreve — ver
    /// [`crate::agent::conversation`]. `None` para sessão que não é de agente e
    /// para agente cuja conversa o TYBA não conseguiu identificar; nos dois
    /// casos não há convite de retomar.
    #[serde(default)]
    pub agent_conversation_id: Option<String>,
    /// Agente que a tela sugere, para sessão sem hook. **Nunca persistido**: é
    /// derivado do que está na tela agora, e ressuscitá-lo de um banco antigo
    /// afirmaria um agente que pode ter morrido enquanto o app estava fechado.
    #[serde(default, skip_deserializing)]
    pub observed: Option<ObservedAgent>,
    /// O agente de uma aba de host, pelo hook do `claude` no servidor (SSH
    /// fase 2, bloco 7, [`crate::status::remote_agent`]). Fato de hook, à
    /// parte do palpite de tela (`observed`). **Nunca persistido**: nem ao
    /// SQLite nem a scrollback; morre com a sessão em memória.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub remote_agent: Option<crate::status::remote_agent::RemoteAgent>,
    /// S5: o connect desta aba de host instala (ou não conseguiu instalar)
    /// o agente do TYBA. Só memória, como `remote_agent`.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub remote_install: Option<RemoteInstall>,
    /// Modelo ativo do agente, lido do campo `model` dos payloads de hook do
    /// fio principal. **Nunca persistido**: o modelo pode mudar no meio da
    /// sessão (`/model`) e vale o que o agente disse por último neste processo.
    #[serde(default, skip_deserializing)]
    pub agent_model: Option<String>,
    /// Nota curta sobre o que o agente faz agora, além do status (ex.:
    /// "compactando contexto" entre `PreCompact` e o próximo evento). Mesmo
    /// tratamento in-memory de `agent_model`.
    #[serde(default, skip_deserializing)]
    pub status_note: Option<String>,
    /// A sessão está `Running` só porque há subagente trabalhando: o turno do
    /// orquestrador acabou (decisão 4 revista da captura de subagentes). A UI
    /// mostra "subagentes trabalhando" no lugar de "em andamento". Vale com
    /// `status` em `Running` (com hook) ou com `observed` em `Running` (shell,
    /// palpite segurado pelo `ObservedHold`). Só memória.
    #[serde(default, skip_deserializing)]
    pub subagents_working: bool,
    /// Modelo, contexto, tokens, custo e limites que o `statusLine` do Claude
    /// reportou (ver [`crate::agent::usage`]). **Nunca persistido**: vai ao
    /// front com a sessão e morre com o processo, como `observed`.
    #[serde(default, skip_deserializing)]
    pub agent_usage: Option<crate::agent::usage::AgentUsage>,
    /// Resumo do último turno que terminou (ver [`crate::agent::turn`]).
    /// Continua aqui enquanto o turno seguinte roda e é trocado quando ele
    /// acaba. **Nunca persistido**, como `agent_usage`.
    #[serde(default, skip_deserializing)]
    pub last_turn: Option<crate::agent::turn::TurnDigest>,
    /// Há um turno aberto (o prompt chegou e o resumo dele ainda não): a UI
    /// esconde o resumo do turno anterior sem adivinhar pelo `status`. Só
    /// memória.
    #[serde(default, skip_deserializing)]
    pub turn_open: bool,
    /// Quando o turno aberto começou (ms desde a época), para a UI contar o
    /// tempo dele. Anda junto com `turn_open`. Só memória.
    #[serde(default, skip_deserializing)]
    pub turn_started_at_ms: Option<u64>,
    /// O prompt do turno aberto, redigido e cortado (o mesmo que vai ao
    /// resumo). Anda junto com `turn_started_at_ms`. Só memória.
    #[serde(default, skip_deserializing)]
    pub turn_prompt: Option<String>,
    /// O dono pausou o agente (SIGSTOP no grupo, ver
    /// [`SessionManager::apply_paused`]): desde quando. Só memória.
    #[serde(default, skip_deserializing)]
    pub paused_at_ms: Option<u64>,
    /// Quanto do turno aberto já ficou pausado, sem contar a pausa de agora:
    /// a UI tira isto do tempo do turno. Zera quando o turno troca. Só memória.
    #[serde(default, skip_deserializing)]
    pub paused_ms: u64,
    /// Desde quando a sessão espera o dono (status ou palpite em
    /// `AwaitingInput`); `None` fora disso. Só memória.
    #[serde(default, skip_deserializing)]
    pub waiting_since_ms: Option<u64>,
    /// De onde sai a fala final do último turno, para o handoff entre agentes
    /// ([`crate::agent::handoff`]). **Nunca serializado**: nem ao webview nem
    /// ao SQLite. Só memória, como `last_turn`.
    #[serde(skip)]
    pub last_words: Option<crate::agent::handoff::LastWords>,
    /// O restart trouxe de volta um shell em que rodava uma conversa do Claude
    /// que continua no disco, e o pane oferece retomá-la. **In-memory**: nasce
    /// só no `resume_startup` e some quando o dono aceita, dispensa ou roda um
    /// agente nesse shell. Retomar nunca é automático: o core só digita o
    /// `claude --resume` no clique ([`SessionManager::shell_resume_target`]).
    #[serde(default, skip_deserializing)]
    pub shell_resume_offer: bool,
    /// Quantas vezes esta sessão foi reaberta neste app (R2: o "Abrir" de
    /// uma sessão de host desanexada religa o MESMO id). Só a época nova
    /// autoriza o front a trocar o "encerrada" pelo vivo; evento atrasado da
    /// mesma época nunca ressuscita a aba. Só memória.
    #[serde(default, skip_deserializing)]
    pub epoch: u32,
    /// A pasta em que a conversa `agent_conversation_id` rodava — é ela que dá
    /// o slug onde o `claude --resume` procura o transcript. Anda sempre em par
    /// com o id (gravar um id novo troca a pasta junto) e vai ao SQLite com
    /// ele. Fica no core: o front não precisa dela.
    ///
    /// Dado não confiável (vem do payload do hook ou do cwd do processo): só
    /// vira `cd` depois de [`crate::agent::claude_resume_dir`].
    #[serde(skip)]
    pub agent_conversation_cwd: Option<PathBuf>,
    /// Fixo na criação. Só memória: o que está no banco é sempre da grade.
    #[serde(skip)]
    pub owner: SessionOwner,
    /// Perfil de conta **efetivo** da sessão ([`crate::account_profile`]): o
    /// que o env do processo dela tem agora. Nasce no spawn, pelo
    /// [`Self::profile_mode`]; num pane Automático com o gancho do shell, passa
    /// a acompanhar o `cd`. Editar o perfil não mexe em sessão aberta.
    /// Gravado, para a sessão restaurada manter a marca.
    #[serde(default)]
    pub profile: Option<crate::account_profile::ProfileRef>,
    /// Como a sessão escolhe o perfil: Automático (pela pasta) ou fixo pelo
    /// dono. Vai ao webview e ao SQLite; o split, o restore e o reabrir
    /// herdam o modo ([`inherited_mode`]), não o perfil.
    #[serde(default)]
    pub profile_mode: ProfileMode,
    /// O perfil que a pasta pediria, quando difere do efetivo e a sessão não
    /// troca sozinha (Automático sem o gancho do shell). Só memória: vai ao
    /// webview, nunca ao SQLite.
    #[serde(default, skip_deserializing)]
    pub profile_hint: Option<ProfileHintView>,
    /// O agente desta sessão trabalha na pasta de um perfil que não é o da
    /// conta em que ele roda ([`Self::agent_runs_in`]): os dois perfis. Só
    /// memória, como a dica acima.
    #[serde(default, skip_deserializing)]
    pub agent_profile_hint: Option<AgentProfileHint>,
    /// A última pasta que o fio principal do agente mandou num hook. Só para
    /// não refazer a conta do aviso a cada ferramenta.
    #[serde(skip)]
    pub agent_cwd: Option<PathBuf>,
    /// O perfil em que o agente de fato roda (`Some(None)` = Padrão), guardado
    /// quando ele sobe. Não é [`Self::profile`]: o `claude` digitado num pane
    /// Automático recebe o perfil da pasta do processo. `None` = não se sabe
    /// ainda; o primeiro hook com pasta tira uma foto de `profile`, que não muda mais.
    #[serde(skip)]
    pub agent_runs_in: Option<Option<String>>,
    /// O shell nasceu com o gancho que segue o `cd` ([`follow_env`]). Fica
    /// no core (o webview não precisa) e vai ao SQLite: o shell religado do
    /// daemon depois de reabrir o app continua com o gancho.
    #[serde(skip)]
    pub follows_cd: bool,
    /// O perfil aplicado no spawn: o env de origem do shell, que o gancho
    /// precisa para voltar ao Padrão. No core e no SQLite.
    #[serde(skip)]
    pub profile_born_in: Option<String>,
    /// A conta que esta aba de login entra (`claude`, `codex`, `gh`), para a
    /// faixa da aba. Gravado com `profile`.
    #[serde(default)]
    pub login_for: Option<String>,
}

/// Liga `waiting_since_ms` quando a sessão passa a esperar o dono (pelo
/// status ou pelo palpite de tela) e desliga quando ela sai disso. Continuar
/// esperando não reinicia a conta.
fn sync_waiting_since(s: &mut Session, now_ms: u64) {
    let waiting = matches!(s.status, SessionStatus::AwaitingInput { .. })
        || s.observed
            .as_ref()
            .is_some_and(|o| o.state == Some(ObservedState::AwaitingInput))
        || s.remote_agent.as_ref().is_some_and(|a| a.waiting());
    s.waiting_since_ms = match (waiting, s.waiting_since_ms) {
        (true, Some(since)) => Some(since),
        (true, None) => Some(now_ms),
        (false, _) => None,
    };
}

/// Turno novo (ou nenhum): a pausa do turno anterior não conta mais. A pausa
/// de agora fica: o processo continua parado até o dono retomar.
fn reset_pause(s: &mut Session) {
    s.paused_ms = 0;
}

#[derive(Debug, Deserialize)]
pub struct CreateSessionOpts {
    pub kind: SessionKind,
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub worktree_task: Option<String>,
    /// Sessão de agente na pasta de `cwd`, que já existe (review, conflitos), em
    /// vez de num worktree novo — só a origem da pasta muda. O claude sobe como
    /// o digitado: o TYBA observa e a permissão é do prompt dele.
    #[serde(default)]
    pub attach_existing: bool,
    /// Id do shell escolhido no picker (ver [`available_shells`]). `None` cai no
    /// [`default_shell`]. Só vale para sessão de shell.
    #[serde(default)]
    pub shell: Option<String>,
    /// Split de shell: abre no cwd vivo (kernel) desta sessão em vez de em
    /// `cwd`. Sem processo vivo ou sem leitura, vale `cwd`.
    #[serde(default)]
    pub inherit_cwd_from: Option<SessionId>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
    /// Alias de modelo do slot da launch config (`opus`/`sonnet`/`haiku`). Dado
    /// que volta do webview: quem o transforma em argv é o runner, e só depois
    /// de [`crate::agent::claude_model_alias`]. Só vale para agente Claude.
    #[serde(default)]
    pub agent_model: Option<String>,
    /// "Comando do agente" das Configurações (review, conflitos), como o
    /// usuário escreveu. O core divide em argv sem shell e valida os
    /// argumentos ([`crate::agent::command_words::agent_args`]).
    #[serde(default)]
    pub agent_command: Option<String>,
    /// Worktree já criado pelo core (PR aberto no TYBA) e o repo dele. Nunca
    /// vem do webview (`skip`): um caminho vindo de lá viraria cwd e base do
    /// diff sem nenhuma validação.
    #[serde(skip)]
    pub prepared_worktree: Option<(crate::worktree::Worktree, PathBuf)>,
    /// Perfil escolhido pelo core (aba de login): vale como Manual e vence
    /// tudo. Nunca vem do webview.
    #[serde(skip)]
    pub account_profile: Option<ProfilePick>,
    /// O modo de perfil pedido pelo webview (ou pelo core no restore e no
    /// reabrir). `None`: o da sessão de origem no split, senão Automático.
    /// Vindo do webview, o `create_session` confere o id antes
    /// ([`SessionManager::check_profile_mode`]).
    #[serde(default)]
    pub profile_mode: Option<ProfileMode>,
}

/// Como uma sessão escolhe o perfil de conta. `Manual { id: None }` é o
/// "Padrão": fixo em nenhum perfil.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProfileMode {
    /// Pela pasta ([`crate::account_profile::resolve`]).
    #[default]
    Auto,
    /// Fixo pelo dono (ou pelo core, na aba de login).
    Manual { id: Option<String> },
}

/// A dica de perfil como o webview a vê: `{ "id": "acme" }` ou
/// `{ "default": true }` (a pasta é de Padrão).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ProfileHintView {
    Profile { id: String },
    Default { default: bool },
}

/// O aviso de conta diferente da pasta como o webview o vê:
/// `{ "id": "acme", "runs_in": "pessoal" }`. `id` é o perfil da pasta em que o
/// agente trabalha; `runs_in`, o da conta em que ele roda (`null` = Padrão).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentProfileHint {
    pub id: String,
    pub runs_in: Option<String>,
}

impl From<crate::account_profile::follow::ProfileHint> for ProfileHintView {
    fn from(hint: crate::account_profile::follow::ProfileHint) -> Self {
        match hint {
            crate::account_profile::follow::ProfileHint::Profile(id) => Self::Profile { id },
            crate::account_profile::follow::ProfileHint::Default => Self::Default { default: true },
        }
    }
}

/// O env que liga o gancho que segue o `cd` no spawn de um shell: só em
/// Automático, com a integração do TYBA (o rc é quem instala o gancho) e com
/// o contador de geração disponível.
/// Sem perfil nenhum criado, nada: quem não usa perfil não paga o gancho.
/// Um shell aberto antes do primeiro perfil não segue o `cd` até ser
/// reaberto; nele vale a faixa da dica.
pub(crate) fn follow_env(
    mode: &ProfileMode,
    hook_expected: bool,
    gen_file: Option<&Path>,
    has_profiles: bool,
) -> Option<[(String, String); 2]> {
    match (mode, hook_expected && has_profiles, gen_file) {
        (ProfileMode::Auto, true, Some(file)) => {
            Some(crate::account_profile::follow::spawn_env(file))
        }
        _ => None,
    }
}

/// O perfil fixo que o core escolhe para uma sessão nova (aba de login):
/// `id: None` é "sem perfil".
#[derive(Debug, Clone, Default)]
pub struct ProfilePick {
    pub id: Option<String>,
    pub login_for: Option<String>,
}

/// O modo de uma sessão nova feita a partir de `origin` (split, restore,
/// reabrir a aba, `tyba run --split`): Manual mantém a escolha; Automático
/// segue Automático e resolve pela pasta herdada, sem fixar o perfil que a
/// origem tinha. Sem origem, Automático.
pub fn inherited_mode(origin: Option<&Session>) -> ProfileMode {
    origin.map(|s| s.profile_mode.clone()).unwrap_or_default()
}

/// O modo de perfil de um spawn, nesta ordem: a escolha do core (aba de
/// login, vale como Manual), o modo pedido (webview, restore, reabrir), o
/// da sessão de origem no split (`split_origin`: `Some` quando há origem,
/// com a sessão se ela ainda existe) e, por fim, Automático.
pub(crate) fn decide_profile_mode(
    core: Option<&ProfilePick>,
    requested: Option<ProfileMode>,
    split_origin: Option<Option<&Session>>,
) -> ProfileMode {
    if let Some(pick) = core {
        return ProfileMode::Manual {
            id: pick.id.clone(),
        };
    }
    requested
        .or_else(|| split_origin.map(inherited_mode))
        .unwrap_or_default()
}

impl Session {
    /// Há um agente na frente do pane: a sessão é de agente, a tela mostra um
    /// (palpite do observador, o mesmo da lateral) ou o hook diz que há turno
    /// aberto ou espera do dono. Na dúvida conta como agente: matar um
    /// agente é pior que deixar um shell sem reabrir.
    pub fn has_foreground_agent(&self) -> bool {
        matches!(self.kind, SessionKind::Agent { .. })
            || self.observed.is_some()
            || self.turn_open
            || matches!(self.status, SessionStatus::AwaitingInput { .. })
    }
}

/// O perfil que o registro grava: o que o spawn marcou; sem marca (religar
/// no daemon, host), o que a sessão já tinha — ela não troca de perfil.
fn mark_or_previous(mark: Option<ProfileMark>, previous: Option<&Session>) -> ProfileMark {
    mark.unwrap_or_else(|| ProfileMark {
        profile: previous.and_then(|s| s.profile.clone()),
        login_for: previous.and_then(|s| s.login_for.clone()),
        profile_mode: previous.map(|s| s.profile_mode.clone()).unwrap_or_default(),
        follows_cd: false,
    })
}

/// O gancho e o perfil de nascimento que o registro grava: os do spawn;
/// religado (sem marca), os que a sessão tinha, que voltam do SQLite depois
/// de o app reabrir com o shell vivo no daemon.
fn follow_of(mark: Option<&ProfileMark>, previous: Option<&Session>) -> (bool, Option<String>) {
    match mark {
        Some(m) => (m.follows_cd, m.profile.as_ref().map(|p| p.id.clone())),
        None => previous.map_or((false, None), |s| (s.follows_cd, s.profile_born_in.clone())),
    }
}

/// O perfil que o spawn aplicou, esperando o `register_spawned` gravar na
/// sessão.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProfileMark {
    pub profile: Option<crate::account_profile::ProfileRef>,
    pub login_for: Option<String>,
    pub profile_mode: ProfileMode,
    /// O shell nasceu com o gancho que segue o `cd` ([`follow_env`]).
    pub follows_cd: bool,
}

/// O `on_exit` de uma sessão remota que pode chegar antes do registro dela
/// (gate do 4b: a sessão sai lá entre o `list` e o `attach`, ou logo depois
/// do `spawn`): sem o registro, o `on_exit` não acha a sessão, e ela ficaria
/// `Running` para sempre. Antes do registro ele só marca; o registro roda o
/// que ficou marcado.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ExitAfterRegister {
    state: Arc<parking_lot::Mutex<ExitLatch>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct ExitLatch {
    registered: bool,
    exited: bool,
    /// `None`: já rodou.
    run: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ExitLatch {
    /// O `on_exit`, se é a hora dele: saída vista e sessão registrada.
    fn due(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        (self.registered && self.exited)
            .then(|| self.run.take())
            .flatten()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ExitAfterRegister {
    fn new(on_exit: impl FnOnce() + Send + 'static) -> Self {
        Self {
            state: Arc::new(parking_lot::Mutex::new(ExitLatch {
                registered: false,
                exited: false,
                run: Some(Box::new(on_exit)),
            })),
        }
    }

    /// O que vai ao pool.
    fn on_exit(&self) -> Box<dyn FnOnce() + Send> {
        let state = Arc::clone(&self.state);
        Box::new(move || {
            let run = {
                let mut latch = state.lock();
                latch.exited = true;
                latch.due()
            };
            if let Some(run) = run {
                run();
            }
        })
    }

    /// A sessão está registrada: se a saída já veio, roda agora.
    fn registered<T>(self, session: T) -> T {
        let run = {
            let mut latch = self.state.lock();
            latch.registered = true;
            latch.due()
        };
        if let Some(run) = run {
            run();
        }
        session
    }
}

type Orphaned = Box<dyn Fn(&Session) + Send + Sync>;

pub struct SessionManager {
    sessions: RwLock<HashMap<SessionId, Session>>,
    store: Arc<Store>,
    /// Fase do Cano de cada sessão SSH. Fora de `Session` porque não é
    /// serializada: só `connection` e `connection_failure` chegam à tela.
    canos: parking_lot::Mutex<HashMap<SessionId, cano::CanoLifecycle>>,
    /// Os canais próprios por Host, ligados no boot.
    ///
    /// Ligados depois da construção, e não recebidos em `new`, porque o
    /// `SessionManager` nasce antes do `AppState` — e porque o construtor é o
    /// mesmo que os testes de outros módulos usam.
    host_queries: OnceLock<crate::ssh::query::SharedHostQueries>,
    /// Os painéis de arquivos remotos (um `ssh -s sftp` cada), ligados no boot
    /// como os canais: a sessão SSH que morre leva o painel dela junto, por
    /// qualquer caminho que a feche.
    remote_files: OnceLock<crate::files::remote::SharedRemoteFiles>,
    /// Quem encerra a sessão que fecha sem PTY no pool ([`Self::on_orphaned`]).
    orphaned: OnceLock<Orphaned>,
    /// M6-B: o token de cada pane (`TYBA_PANE_TOKEN`). O plugin do Claude
    /// Code o manda em todo evento; sem um token válido o core ignora.
    pane_tokens: parking_lot::Mutex<HashMap<SessionId, String>>,
    /// O turno aberto e as árvores do último turno de cada sessão (ver
    /// [`crate::agent::turn`]). Aqui porque um turno fecha em mais de um
    /// lugar, e todos eles têm o `SessionManager` na mão.
    pub(crate) turns: crate::agent::turn::Turns,
    /// Sessões do banco que seguem vivas com outro TYBA (D7 (c)): ligadas a
    /// outro app no mesmo daemon, ou `held` num daemon de outra versão. O
    /// banco é o mesmo; a linha é daquele app, e este nunca a apaga.
    elsewhere: parking_lot::Mutex<std::collections::HashSet<SessionId>>,
    /// SSH fase 2, bloco 7: o `Agent` que chegou antes de a sessão existir
    /// aqui. No "Abrir" o attach (e o replay do daemon) vem antes do
    /// registro; [`Self::adopt_remote_agent`] o aplica logo depois. Curto e
    /// com teto: só ids de PTY anexado chegam (o cliente confere), e o que
    /// não for adotado em [`PENDING_REMOTE_AGENT_TTL`] cai.
    pending_remote_agent: parking_lot::Mutex<HashMap<SessionId, PendingRemoteAgent>>,
    /// Ver [`ProfileMark`].
    profile_marks: parking_lot::Mutex<HashMap<SessionId, ProfileMark>>,
    /// Quando o processo de cada sessão subiu nesta execução; `None` = religado
    /// do daemon, subiu antes dela. Só memória: é o que diz quais panes ficaram
    /// sem o acesso total ao disco liberado depois (ver [`crate::permissions`]).
    spawned_at: parking_lot::Mutex<HashMap<SessionId, Option<std::time::Instant>>>,
    /// O contador de geração dos perfis ([`crate::account_profile::follow`]),
    /// quando a pasta privada dele existe. Sem ele, nenhum shell ganha o
    /// gancho.
    gen_file: OnceLock<PathBuf>,
}

/// Quanto o `Agent` de uma sessão ainda não registrada espera pelo registro.
const PENDING_REMOTE_AGENT_TTL: std::time::Duration = std::time::Duration::from_secs(30);
/// Teto de sessões e de eventos por sessão à espera do registro.
const PENDING_REMOTE_AGENT_MAX: usize = 32;

struct PendingRemoteAgent {
    at: std::time::Instant,
    events: Vec<(String, crate::status::remote_agent::RemoteEvent, bool)>,
}

impl SessionManager {
    fn tmux_name(&self, id: SessionId) -> Result<String, PtyError> {
        let install = crate::ssh::tmux::install_id(&self.store)
            .map_err(|e| PtyError::Spawn(format!("install_id: {e}")))?;
        Ok(crate::ssh::tmux::session_name(&install, id))
    }

    /// O comando remoto desta sessão. Integrada ou comum, o marco de login sai
    /// no mesmo lugar — o ciclo do Cano não muda de regra por causa disto.
    fn tmux_wrap(
        &self,
        id: SessionId,
        nonce: &str,
        plan: &crate::ssh::IntegrationPlan,
    ) -> Result<String, PtyError> {
        Ok(crate::ssh::remote_rc::remote_command_with(
            plan.shell.clone(),
            nonce,
            &self.tmux_name(id)?,
            plan.integration.is_integrated(),
            self.prompt_mode_enabled(),
        ))
    }

    /// O plano que vale para ESTA sessão, com a regra 12 por cima da decisão do
    /// Host.
    ///
    /// Sessão que o banco já conhece carrega a decisão que ela teve no começo:
    /// trocar de transporte no meio da vida de um pane remoto seria reabrir uma
    /// sessão viva como integrada, que está fora de escopo. Sessão que o banco
    /// conhece **sem** decisão gravada é a de antes desta versão — comum, e o
    /// pane diz por quê.
    fn plan_for(
        &self,
        id: SessionId,
        fresh: crate::ssh::IntegrationPlan,
    ) -> crate::ssh::IntegrationPlan {
        if self.get(id).is_none() {
            return fresh;
        }
        match self.store.session_integration(id) {
            Ok(Some(gravado)) => gravado,
            _ => crate::ssh::IntegrationPlan {
                integration: crate::ssh::Integration::plain(
                    crate::ssh::IntegrationReason::FromBefore,
                    None,
                ),
                shell: fresh.shell,
            },
        }
    }

    fn baked_tunnel_args(&self, id: SessionId) -> Vec<String> {
        if crate::ssh::tunnel::control_master_available() {
            return Vec::new();
        }
        self.store
            .load_session_tunnels(id)
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t.tunnel.cli_args().ok())
            .flatten()
            .collect()
    }

    fn preferred_editor_command(&self) -> Option<String> {
        let id = self.store.get_setting(EDITOR_PREF_KEY).ok().flatten()?;
        crate::editor::env_command(&id)
    }

    pub fn new(store: Arc<Store>) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            store,
            canos: parking_lot::Mutex::new(HashMap::new()),
            host_queries: OnceLock::new(),
            remote_files: OnceLock::new(),
            orphaned: OnceLock::new(),
            pane_tokens: parking_lot::Mutex::new(HashMap::new()),
            turns: Default::default(),
            elsewhere: Default::default(),
            pending_remote_agent: Default::default(),
            profile_marks: Default::default(),
            spawned_at: Default::default(),
            gen_file: OnceLock::new(),
        }
    }

    /// As sessões que o boot achou abertas em outro TYBA (ver `elsewhere`).
    pub fn set_elsewhere(&self, ids: std::collections::HashSet<SessionId>) {
        *self.elsewhere.lock() = ids;
    }

    /// Se a sessão segue aberta em outro TYBA: a aba dela não reabre, não
    /// retoma e não fecha aqui.
    pub fn is_elsewhere(&self, id: SessionId) -> bool {
        self.elsewhere.lock().contains(&id)
    }

    pub fn elsewhere(&self) -> Vec<SessionId> {
        let mut ids: Vec<SessionId> = self.elsewhere.lock().iter().copied().collect();
        ids.sort();
        ids
    }

    /// Liga os canais próprios por Host, no boot. Sem eles o `dispose` não tem
    /// a quem avisar — e é só isso que muda: nada aqui abre conexão.
    /// `hook` recebe a sessão que o dono fechou quando o pool já não tinha o
    /// PTY dela: a de host que caiu (R2 bloco 5) segue viva lá, e fechar a aba
    /// a encerra lá (decisão 5) — por um link novo, que o app monta.
    pub fn on_orphaned(&self, hook: impl Fn(&Session) + Send + Sync + 'static) {
        let _ = self.orphaned.set(Box::new(hook));
    }

    pub fn attach_host_queries(&self, queries: crate::ssh::query::SharedHostQueries) {
        let _ = self.host_queries.set(queries);
    }

    pub fn attach_remote_files(&self, panels: crate::files::remote::SharedRemoteFiles) {
        let _ = self.remote_files.set(panels);
    }

    /// Desligado por padrão: trocar o dono da linha de comando é uma mudança
    /// grande demais para acontecer sem o usuário pedir.
    /// A linha do TYBA vem LIGADA; só desliga quem pediu.
    ///
    /// `off` é a única resposta que desliga — mesma forma de
    /// [`Self::shell_integration_enabled`], e a MESMA de
    /// `promptModeEnabled` em `src/lib/commandLine.ts`.
    ///
    /// As duas têm de concordar, e por um tempo não concordaram: o webview
    /// passou a mostrar a linha por padrão enquanto isto aqui continuava
    /// `unwrap_or(false)`. O efeito era o pior dos dois mundos — o shell subia
    /// em modo clássico e imprimia o próprio `PS1`, e a linha do TYBA aparecia
    /// por cima dizendo que estava desligada. Dois prompts na tela, um deles
    /// se anunciando inútil.
    ///
    /// Quem decide se o shell nasce em modo prompt é ESTE lado: é ele que põe
    /// `TYBA_PROMPT_MODE` no ambiente antes do spawn. O webview só desenha.
    fn prompt_mode_enabled(&self) -> bool {
        self.store
            .get_setting("pref.promptMode")
            .ok()
            .flatten()
            .map(|v| v != "off")
            .unwrap_or(true)
    }

    fn shell_integration_enabled(&self) -> bool {
        self.store
            .get_setting("pref.shell_integration")
            .ok()
            .flatten()
            .map(|v| v != "off")
            .unwrap_or(true)
    }

    /// O perfil que vale para um spawn local no modo `mode`: o fixo, ou o da
    /// pasta `folder` no Automático. Banco que não lê, ou perfil fixo que não
    /// existe mais = sem perfil.
    pub(crate) fn account_profile_for(
        &self,
        mode: &ProfileMode,
        folder: &Path,
    ) -> Option<crate::account_profile::AccountProfile> {
        let profiles = self.store.load_account_profiles().ok()?;
        match mode {
            ProfileMode::Manual { id } => {
                let id = id.as_deref()?;
                profiles.into_iter().find(|p| p.id == id)
            }
            ProfileMode::Auto => {
                let home = cwd::home()?;
                crate::account_profile::resolve::resolve(&profiles, folder, &home).cloned()
            }
        }
    }

    /// O modo que veio do webview: perfil fixo tem de ter id válido e
    /// existir. Banco que não lê também recusa — falha fechado.
    pub(crate) fn check_profile_mode(
        &self,
        mode: &ProfileMode,
    ) -> Result<(), crate::error::AppError> {
        let ProfileMode::Manual { id: Some(id) } = mode else {
            return Ok(());
        };
        let exists = crate::account_profile::valid_id(id)
            && self
                .store
                .load_account_profiles()
                .is_ok_and(|all| all.iter().any(|p| &p.id == id));
        if exists {
            Ok(())
        } else {
            Err(crate::error::AppError::new("account_profile.not_found").with("id", id.clone()))
        }
    }

    /// Troca só o modo de perfil da sessão, sem reabrir: o perfil efetivo já
    /// é o do modo novo. Grava e avisa o webview.
    pub fn set_profile_mode(&self, app: &AppHandle, id: SessionId, mode: ProfileMode) {
        if let Some(session) = self.apply_profile_mode(id, mode) {
            emit_status(app, &session);
        }
    }

    /// Liga o contador de geração dos perfis (uma vez, no setup).
    pub fn set_gen_file(&self, path: PathBuf) {
        let _ = self.gen_file.set(path);
    }

    pub fn gen_file(&self) -> Option<&Path> {
        self.gen_file.get().map(PathBuf::as_path)
    }

    /// O pane dono de `token` para o gancho que segue o `cd`: shell vivo da
    /// grade cujo líder (`leader_of`) é ancestral de `peer_pid` — o token
    /// sozinho não basta, um processo que o leu de outro pane não pergunta
    /// por ele.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn follow_session(
        &self,
        token: &str,
        peer_pid: u32,
        leader_of: impl Fn(SessionId) -> Option<u32>,
        parent_of: impl Fn(u32) -> Option<u32>,
    ) -> Option<crate::account_profile::follow::FollowSession> {
        let id = self.session_for_pane_token(token)?;
        let session = self.get(id)?;
        if !matches!(session.kind, SessionKind::Shell) {
            return None;
        }
        let leader = leader_of(id)?;
        if !crate::repo::descends_from(peer_pid, leader, parent_of) {
            return None;
        }
        Some(crate::account_profile::follow::FollowSession {
            id,
            auto: session.profile_mode == ProfileMode::Auto,
            born_in: session.profile_born_in,
            hooked: session.follows_cd,
        })
    }

    /// No `EVENT_CWD_CHANGED`, com a cwd do kernel: o perfil efetivo e a
    /// dica da sessão ([`crate::account_profile::follow::on_cwd_changed`]).
    /// Avisa o webview só quando algo muda.
    pub fn set_cwd_profile(&self, app: &AppHandle, id: SessionId, cwd: &Path) {
        let Some(home) = cwd::home() else {
            return;
        };
        let Ok(profiles) = self.store.load_account_profiles() else {
            return;
        };
        if let Some(session) = self.apply_cwd_profile(id, &profiles, cwd, &home) {
            emit_status(app, &session);
        }
    }

    fn apply_cwd_profile(
        &self,
        id: SessionId,
        profiles: &[crate::account_profile::AccountProfile],
        cwd: &Path,
        home: &Path,
    ) -> Option<Session> {
        let session = {
            let mut sessions = self.sessions.write();
            let s = sessions.get_mut(&id)?;
            if !matches!(s.kind, SessionKind::Shell) {
                return None;
            }
            let current = s.profile.as_ref().map(|p| p.id.clone());
            let out = crate::account_profile::follow::on_cwd_changed(
                profiles,
                cwd,
                home,
                s.profile_mode == ProfileMode::Auto,
                s.follows_cd,
                current.as_deref(),
            );
            let profile = if out.effective == current {
                s.profile.clone()
            } else {
                out.effective
                    .as_deref()
                    .and_then(|id| profiles.iter().find(|p| p.id == id))
                    .map(|p| p.to_ref())
            };
            let hint = out.hint.map(ProfileHintView::from);
            if profile == s.profile && hint == s.profile_hint {
                return None;
            }
            let persist = profile != s.profile;
            s.profile = profile;
            s.profile_hint = hint;
            (s.clone(), persist)
        };
        if session.1 {
            self.persist(&session.0);
        }
        Some(session.0)
    }

    /// O agente desta sessão acabou de subir: o perfil em que ele roda
    /// (`None` = Padrão). A pasta em cache do agente anterior não vale mais.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn set_agent_runs_in(&self, id: SessionId, profile: Option<String>) {
        if let Some(s) = self.sessions.write().get_mut(&id) {
            s.agent_runs_in = Some(profile);
            s.agent_cwd = None;
        }
    }

    /// A pasta em que o fio principal do agente trabalha, vinda do hook: liga
    /// ou desliga o aviso de conta diferente da pasta
    /// ([`crate::account_profile::follow::agent_folder_profile`]). Roda a cada
    /// evento, então sai cedo quando a pasta é a mesma da última vez, antes de
    /// ler os perfis. O perfil da pasta toca o disco (e pode rodar `git`):
    /// resolve sem a trava das sessões, que só entra para comparar e gravar.
    pub fn set_agent_cwd(&self, app: &AppHandle, id: SessionId, cwd: &Path) {
        let unchanged = self
            .sessions
            .read()
            .get(&id)
            .is_none_or(|s| s.agent_cwd.as_deref() == Some(cwd));
        if unchanged {
            return;
        }
        let Some(home) = cwd::home() else {
            return;
        };
        let Ok(profiles) = self.store.load_account_profiles() else {
            return;
        };
        let folder = crate::account_profile::follow::agent_folder_profile(&profiles, cwd, &home);
        if let Some(session) = self.apply_agent_cwd(id, cwd, folder) {
            emit_status(app, &session);
        }
    }

    /// `folder` é o perfil da pasta `cwd`, já resolvido fora da trava.
    fn apply_agent_cwd(
        &self,
        id: SessionId,
        cwd: &Path,
        folder: Option<String>,
    ) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        s.agent_cwd = Some(cwd.to_path_buf());
        let runs_in = match &s.agent_runs_in {
            Some(known) => known.clone(),
            // O core não viu o agente subir (Windows, agente religado): foto
            // de `profile` no primeiro hook, que não muda mais.
            None => {
                let now = s.profile.as_ref().map(|p| p.id.clone());
                s.agent_runs_in = Some(now.clone());
                now
            }
        };
        let hint = folder
            // Pasta sem perfil não pede nada: o aviso é sobre a conta de
            // outro perfil, não sobre sair de um.
            .filter(|id| Some(id) != runs_in.as_ref())
            // A faixa do shell já diz que a pasta é desse perfil: um aviso só.
            .filter(|id| s.profile_hint != Some(ProfileHintView::Profile { id: id.clone() }))
            .map(|id| AgentProfileHint { id, runs_in });
        if hint == s.agent_profile_hint {
            return None;
        }
        s.agent_profile_hint = hint;
        Some(s.clone())
    }

    /// A conversa acabou (`SessionEnd`): o aviso some e a próxima pasta conta
    /// de novo. O perfil em que o agente roda fica: no `/clear` o processo é
    /// o mesmo. Idempotente: sem aviso, não emite nada.
    pub fn clear_agent_cwd(&self, app: &AppHandle, id: SessionId) {
        if let Some(session) = self.forget_agent_cwd(id, false) {
            emit_status(app, &session);
        }
    }

    /// O agente saiu do shell, com ou sem `SessionEnd` (`kill -9`): além do
    /// aviso e da pasta, esquece o perfil em que ele rodava.
    pub fn clear_agent_exited(&self, app: &AppHandle, id: SessionId) {
        if let Some(session) = self.forget_agent_cwd(id, true) {
            emit_status(app, &session);
        }
    }

    fn forget_agent_cwd(&self, id: SessionId, exited: bool) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        s.agent_cwd = None;
        if exited {
            s.agent_runs_in = None;
        }
        s.agent_profile_hint.take()?;
        Some(s.clone())
    }

    fn apply_profile_mode(&self, id: SessionId, mode: ProfileMode) -> Option<Session> {
        let session = {
            let mut sessions = self.sessions.write();
            let s = sessions.get_mut(&id)?;
            if s.profile_mode == mode {
                return None;
            }
            s.profile_mode = mode;
            s.clone()
        };
        self.persist(&session);
        // Shell com o gancho: a geração sobe, e o próximo `cd` dele pergunta
        // ao core em vez de decidir sozinho (fixado, a resposta é o `stop`).
        if session.follows_cd {
            if let Some(file) = self.gen_file.get() {
                if let Err(e) = crate::account_profile::follow::bump_gen(file) {
                    eprintln!("tyba: geração dos perfis: {e}");
                }
            }
        }
        Some(session)
    }

    /// Guarda o perfil aplicado no spawn de `id` para o registro da sessão.
    pub(crate) fn mark_profile(&self, id: SessionId, mark: ProfileMark) {
        self.profile_marks.lock().insert(id, mark);
    }

    pub fn create_shell_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        opts: CreateSessionOpts,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        self.create_shell_session_as(app, pty_pool, opts, SessionOwner::Grid, &[], on_exit)
    }

    /// [`Self::create_shell_session`] com o dono da sessão: o nó Terminal do
    /// Orbit abre o mesmo shell com `SessionOwner::Orbit` (fora da grade e do
    /// banco) e `extra_env` (as variáveis do grafo, já filtradas por
    /// [`crate::orbit::env::graph_env`]); a aba Terminal passa vazio.
    #[allow(clippy::too_many_arguments)]
    pub fn create_shell_session_as(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        mut opts: CreateSessionOpts,
        owner: SessionOwner,
        extra_env: &[(String, String)],
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = Uuid::new_v4();

        let prepared = opts.prepared_worktree.take();
        let (worktree, repo_root) = match opts.worktree_task.as_deref() {
            _ if prepared.is_some() => {
                let (wt, root) = prepared.expect("checado acima");
                (Some(wt), Some(root))
            }
            Some(task) => {
                let base = resolve_cwd(opts.cwd.as_deref());
                let root = crate::repo::toplevel(&base).ok_or_else(|| {
                    PtyError::Spawn("a pasta da sessão não é um repositório git".into())
                })?;
                let root = crate::repo::canonicalize_or(&root);
                let wt = crate::worktree::create(&root, task).map_err(PtyError::Spawn)?;
                (Some(wt), Some(root))
            }
            None => (None, None),
        };

        let integration = self.shell_integration_enabled();
        let (program, pre_args, label): (PathBuf, Vec<String>, String) =
            match opts.shell.as_deref().and_then(resolve_shell) {
                Some(sh) => (sh.program, sh.args, sh.label),
                None => {
                    let program = default_shell();
                    let label = shell_label(&program);
                    (PathBuf::from(program), Vec::new(), label)
                }
            };
        let mut cmd = CommandBuilder::new(&program);
        for arg in &pre_args {
            cmd.arg(arg);
        }
        // Antes do env do TYBA abaixo: nome reservado já ficou de fora, e o
        // que o TYBA põe depois sempre vale.
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        // Perfil de conta, pela ordem de [`decide_profile_mode`]; no
        // Automático, o da pasta (a do repo, no worktree). Também antes do
        // env do TYBA: nenhum nome dele é aceito no perfil.
        let pick = opts.account_profile.take();
        let origin = opts.inherit_cwd_from.map(|origin| self.get(origin));
        let profile_mode = decide_profile_mode(
            pick.as_ref(),
            opts.profile_mode.take(),
            origin.as_ref().map(Option::as_ref),
        );
        let folder = crate::account_profile::resolve::folder_for(
            &resolve_cwd(opts.cwd.as_deref()),
            repo_root.as_deref(),
        );
        let profile = self.account_profile_for(&profile_mode, &folder);
        let profile_env = profile.as_ref().map(|p| {
            crate::account_profile::shared::prepare(p, &|k| std::env::var(k).ok());
            crate::account_profile::env::profile_env(p, &|k| std::env::var(k).ok())
        });
        if let Some(env) = &profile_env {
            crate::account_profile::env::apply_to_cmd(&mut cmd, env);
        }

        let bash_rc = if cfg!(unix) && label == "bash" && integration {
            bash_integration_file()
        } else {
            None
        };
        // O hook foi mesmo injetado? Não basta a preferência estar ligada: a
        // integração só existe para `bash` e `zsh`, e mesmo neles depende do
        // arquivo ter sido escrito. Num `fish` ou PowerShell nenhum `633;P`
        // chega jamais, e quem precisa saber disso é a interface — senão ela
        // mostra para sempre uma linha dizendo que o shell está carregando.
        let mut hook_expected = bash_rc.is_some();
        let mut zdotdir_for_rc: Option<String> = None;

        if cfg!(unix) {
            if let Some(rc) = bash_rc {
                cmd.arg("--rcfile");
                cmd.arg(rc);
                cmd.arg("-i");
                cmd.env("TYBA_LOGIN_SHELL", "1");
            } else {
                cmd.arg("-l");
            }
        }
        let cwd = match &worktree {
            Some(wt) => wt.path.clone(),
            None => resolve_cwd(opts.cwd.as_deref()),
        };
        cmd.cwd(strip_verbatim_prefix(&cwd));

        if label == "zsh" && integration {
            if let Some(dir) = zsh_integration_dir() {
                hook_expected = true;
                let user_zdotdir = std::env::var("ZDOTDIR")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .or_else(|| std::env::var("HOME").ok())
                    .unwrap_or_default();
                cmd.env("ZDOTDIR", dir);
                cmd.env("TYBA_USER_ZDOTDIR", &user_zdotdir);
                zdotdir_for_rc = Some(user_zdotdir);
            }
        }

        // O rc do usuário roda depois do env do spawn e pode reexportar um
        // token: o rc do TYBA, que roda por último, reaplica o perfil com
        // estas cópias (e as apaga). Sem integração não há quem as limpe.
        if let (Some(env), true) = (&profile_env, hook_expected) {
            for (k, v) in crate::account_profile::env::rc_env(env) {
                cmd.env(k, v);
            }
        }
        // Automático com integração: o gancho do rc faz o perfil seguir o
        // `cd` ([`crate::account_profile::follow`]).
        let follow = follow_env(
            &profile_mode,
            hook_expected,
            self.gen_file.get().map(PathBuf::as_path),
            self.store
                .load_account_profiles()
                .is_ok_and(|all| !all.is_empty()),
        );
        let follows_cd = follow.is_some();
        for (k, v) in follow.into_iter().flatten() {
            cmd.env(k, v);
        }

        // O modo prompt do TYBA depende inteiramente do hook: sem integração o
        // `PS1` não sai da tela e a linha do app não pode assumir nada.
        if wants_prompt_mode(integration, self.prompt_mode_enabled()) {
            cmd.env("TYBA_PROMPT_MODE", "1");
            for (key, value) in PROMPT_FRAMEWORK_SYNC {
                cmd.env(key, value);
            }
        }

        // Fatia 4 do Orbit: o shell do nó Terminal ganha a função `codex` do
        // rc (só ele: na aba Terminal o `codex` segue intocado). É só a dica
        // para instalar a função — quem decide se esse `codex` ganha as
        // ferramentas é o core, pela árvore de processos.
        if owner == SessionOwner::Orbit {
            cmd.env(ORBIT_TERMINAL_ENV, "1");
            // E só ele varre a sessão no `exit` do shell, não só no kill.
            pty_pool.set_sweep_on_exit(id);
        }

        let title = opts
            .title
            .or_else(|| opts.worktree_task.clone())
            .unwrap_or_else(|| label.clone());
        self.mark_profile(
            id,
            ProfileMark {
                profile: profile.as_ref().map(|p| p.to_ref()),
                login_for: pick.and_then(|p| p.login_for),
                profile_mode,
                follows_cd,
            },
        );
        let result = self.spawn_session(
            app,
            pty_pool,
            id,
            cmd,
            opts.kind,
            title,
            repo_root,
            worktree.clone(),
            None,
            opts.cols,
            opts.rows,
            owner,
            on_exit,
        );
        if result.is_ok() {
            pty_pool.set_hook_expected(id, hook_expected);
            // Para o religar do daemon (D4), que não tem como saber de outro
            // jeito. Depois do `spawn_session`: a linha da sessão já existe.
            if let Err(e) = self.store.set_shell_spawned(id, hook_expected) {
                eprintln!("sessão {id}: hook do spawn não gravado ({e})");
            }
            let rc = if hook_expected {
                crate::pty::ShellBoot::rc_label(
                    &label,
                    zdotdir_for_rc.as_deref(),
                    std::env::var("HOME").ok().as_deref(),
                )
            } else {
                None
            };
            pty_pool.set_shell_boot(
                id,
                crate::pty::ShellBoot {
                    shell: label.clone(),
                    rc,
                    started_at_ms: crate::approvals::now_ms(),
                },
            );
        }
        if result.is_err() {
            if let Some(wt) = &worktree {
                let _ = crate::worktree::remove(&wt.path, true, true);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_command_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        program: &std::path::Path,
        args: &[String],
        env: &[(String, String)],
        title: String,
        cwd: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
        kind: SessionKind,
        owner: SessionOwner,
        tap: Option<crate::pty::OutputTap>,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = Uuid::new_v4();
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        if let Some(cwd) = cwd {
            cmd.cwd(cwd);
        }
        // Container de Host: o `docker` chama o `ssh` por baixo e precisa do
        // mesmo agente que o Cano usa.
        if matches!(
            kind,
            SessionKind::Container {
                host_id: Some(_),
                ..
            }
        ) {
            crate::ssh::command::apply_pty_env(&mut cmd);
        }
        if let Some(tap) = tap {
            pty_pool.set_tap(id, tap);
        }
        let spawned = self.spawn_session(
            app, pty_pool, id, cmd, kind, title, None, None, None, cols, rows, owner, on_exit,
        );
        if spawned.is_err() {
            pty_pool.clear_tap(id);
        }
        spawned
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_ssh_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        host_id: String,
        alias: &str,
        cwd: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
        plan: crate::ssh::IntegrationPlan,
        on_login: impl FnOnce(SessionId) + Send + 'static,
        on_exit: impl FnOnce(SessionId, cano::CanoOutcome) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = Uuid::new_v4();
        let result = self.spawn_ssh(
            app,
            pty_pool,
            id,
            host_id,
            alias,
            cwd,
            cols,
            rows,
            Some(cano::CanoLifecycle::connecting()),
            plan,
            on_login,
            on_exit,
        );
        if result.is_err() {
            self.canos.lock().remove(&id);
        }
        result
    }

    /// R2 bloco 3: uma sessão nova no daemon do TYBA de um host SSH. O PTY
    /// nasce lá pelo `link` (que a aba segura até fechar) com o `spawn`
    /// montado para o servidor ([`crate::remote::spawn::remote_spawn`]): nada
    /// do env, da pasta nem do token deste app vai junto. `id` é o mesmo do
    /// `TYBA_SESSION_ID` do `spawn`. Qualquer falha é a falha da aba (nunca um
    /// shell local).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(clippy::too_many_arguments)]
    pub fn create_remote_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        id: SessionId,
        host_id: String,
        alias: &str,
        link: Arc<crate::remote::link::Link>,
        mut spawn: crate::daemon::client::RemoteSpawn,
        cols: u16,
        rows: u16,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let client = Arc::clone(link.client());
        // Decisão 13: a lista de outro TYBA mostra a sessão pelo nome da aba.
        spawn.label = Some(redact::redact(alias).into_owned());
        // Regra 18: o histórico do que for digitado ali é do Host.
        crate::history::bind_session_host(&id.to_string(), &host_id);
        // Regra 25: o `$PATH` que o shell de lá reportar é do servidor; sem
        // os nomes de lá a completação fica vazia, nunca a do disco local.
        crate::completion::binary::set_remote_names(&id.to_string(), Vec::new());
        let kind = SessionKind::Remote { host_id };
        let exit = ExitAfterRegister::new(move || on_exit(id));
        if let Err(e) = pty_pool.spawn_on_host(
            app.clone(),
            id,
            &client,
            spawn,
            Box::new(link),
            cols,
            rows,
            &kind,
            exit.on_exit(),
        ) {
            // Não nasceu: nada do que foi ligado a este id fica.
            crate::history::forget_session_host(&id.to_string());
            crate::completion::binary::forget_reported(&id.to_string());
            return Err(e);
        }
        self.as_registered(exit.registered(self.register_spawned(
            &app,
            id,
            kind,
            alias.to_string(),
            None,
            None,
            None,
            SessionOwner::Grid,
            ConnectionState::Live,
            None,
        )))
    }

    /// R2 bloco 4: abre aqui a sessão `info` que já vive no daemon do host
    /// (o [`crate::remote::open::pick`] já a conferiu). O título é o nome que
    /// o TYBA que a criou gravou, já limpo e redigido pelo cliente; sem ele,
    /// o alias do host.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(clippy::too_many_arguments)]
    pub fn open_remote_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        info: &crate::daemon::protocol::PtyInfo,
        host_id: String,
        alias: &str,
        link: Arc<crate::remote::link::Link>,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = info.id;
        let client = Arc::clone(link.client());
        crate::history::bind_session_host(&id.to_string(), &host_id);
        crate::completion::binary::set_remote_names(&id.to_string(), Vec::new());
        let agent_host = host_id.clone();
        let kind = SessionKind::Remote { host_id };
        let exit = ExitAfterRegister::new(move || on_exit(id));
        if let Err(e) = pty_pool.attach_on_host(
            app.clone(),
            info,
            &client,
            Box::new(link),
            &kind,
            exit.on_exit(),
        ) {
            crate::history::forget_session_host(&id.to_string());
            crate::completion::binary::forget_reported(&id.to_string());
            // O replay que o attach trouxe não tem a quem chegar.
            self.pending_remote_agent.lock().remove(&id);
            return Err(e);
        }
        let title = info.label.clone().unwrap_or_else(|| alias.to_string());
        let session = self.register_spawned(
            &app,
            id,
            kind,
            title,
            None,
            None,
            None,
            SessionOwner::Grid,
            ConnectionState::Live,
            None,
        );
        // O replay do daemon chegou no attach, antes do registro.
        let (adopted, notices) = self.adopt_remote_agent(id, &agent_host);
        let session = match adopted {
            Some(s) => {
                emit_status(&app, &s);
                s
            }
            None => session,
        };
        let waiting = session.remote_agent.as_ref().is_some_and(|a| a.waiting());
        crate::remote::agent_events::adopted(&app, id, &agent_host, notices, waiting);
        self.as_registered(exit.registered(session))
    }

    /// Sobe um Cano. `lifecycle` é `Some` para quem começa um ciclo (primeira
    /// conexão, boot); o respawn de uma queda passa `None` e herda o que está
    /// em curso. `on_exit` recebe o desfecho que o observador do marco viu.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_ssh(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        id: SessionId,
        host_id: String,
        alias: &str,
        cwd: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
        lifecycle: Option<cano::CanoLifecycle>,
        plan: crate::ssh::IntegrationPlan,
        on_login: impl FnOnce(SessionId) + Send + 'static,
        on_exit: impl FnOnce(SessionId, cano::CanoOutcome) + Send + 'static,
    ) -> Result<Session, PtyError> {
        // Reatar é a sessão que o core já conhece — boot com o tmux vivo, ou
        // religar depois de uma queda. Sessão nova não tem o que redesenhar.
        let reattach = self.get(id).is_some();
        let plan = self.plan_for(id, plan);
        let mut cmd = crate::ssh::command::pty_command();
        cmd.arg("-t");
        for arg in self.baked_tunnel_args(id) {
            cmd.arg(arg);
        }
        cmd.arg("--");
        cmd.arg(alias);
        crate::ssh::command::diag_pty_options(alias);
        // Nonce novo a cada spawn: um marco que sobrou de outro Cano (num log,
        // num scrollback impresso) não conclui o login deste.
        let nonce = Uuid::new_v4().simple().to_string();
        cmd.arg(self.tmux_wrap(id, &nonce, &plan)?);
        if let Some(cwd) = cwd {
            cmd.cwd(cwd);
        }
        let cwd = self.prepare_env(&mut cmd, id);

        let (connection, connection_failure) = {
            let mut canos = self.canos.lock();
            let current = match lifecycle {
                Some(fresh) => {
                    canos.insert(id, fresh);
                    canos.get(&id)
                }
                None => Some(
                    &*canos
                        .entry(id)
                        .or_insert_with(cano::CanoLifecycle::connecting),
                ),
            };
            let current = current.expect("ciclo acabou de ser inserido");
            (current.state(), current.failure().cloned())
        };

        let outcome: Arc<parking_lot::Mutex<Option<cano::CanoOutcome>>> = Arc::default();
        let slot = Arc::clone(&outcome);
        // A aparência integrada de quem reata volta no marco de LOGIN — ver
        // `restore_integrated_prompt_mode`. `None` para sessão nova: ali o shell
        // remoto ainda não reportou nada.
        let prompt_pool = reattach.then(|| Arc::clone(pty_pool));
        let prompt_pref = self.prompt_mode_enabled();
        let login_plan = plan.clone();
        let login_app = app.clone();
        // Regra 18: o histórico do que for digitado ali é do Host, e quem monta
        // o `Tracker` lá dentro do PTY só conhece o id da sessão.
        crate::history::bind_session_host(&id.to_string(), &host_id);
        let kind = SessionKind::Ssh { host_id };
        let transport = if plan.integration.is_integrated() {
            let name = self.tmux_name(id)?;
            crate::pty::Transport::TmuxControl {
                pane: name.clone(),
                session: name,
                // Tudo antes do marco é byte cru do ssh — banner, pedido de
                // senha, o marco de login do Cano. Só depois dele começa o
                // protocolo (regra 1).
                control_marker: Some(crate::ssh::remote_rc::control_marker(&nonce)),
            }
        } else {
            crate::pty::Transport::Raw
        };
        pty_pool.spawn_with_transport(
            app.clone(),
            id,
            cmd,
            None,
            None,
            cols,
            rows,
            &kind,
            Some(crate::pty::LoginPipe {
                watch: cano::CanoWatch::new(&nonce),
                on_login: Box::new(move || {
                    if let Some(pool) = prompt_pool {
                        restore_integrated_prompt_mode(
                            &login_app,
                            &pool,
                            id,
                            &login_plan,
                            prompt_pref,
                        );
                    }
                    on_login(id)
                }),
                on_finish: Box::new(move |seen| *slot.lock() = Some(seen)),
            }),
            transport,
            Box::new(move || {
                let seen = outcome
                    .lock()
                    .take()
                    .unwrap_or(cano::CanoOutcome::NotLoggedIn { tail: Vec::new() });
                on_exit(id, seen);
            }),
        )?;
        mark_hook_expected(pty_pool, id, &plan);

        // Depois de `register_spawned` a linha existe; antes dela o `UPDATE` se
        // perderia em silêncio — e a sessão reataria como "de antes da versão".
        let session = self.register_spawned(
            &app,
            id,
            kind,
            format!("ssh {alias}"),
            None,
            None,
            cwd,
            SessionOwner::Grid,
            connection,
            connection_failure,
        );
        if let Err(e) = self.store.set_session_integration(id, &plan) {
            eprintln!("sessão {id}: decisão de integração não gravada ({e})");
        }

        // Regra 5: quem reata redesenha do que o tmux guardou, sem reexecutar
        // nada. Fica pendurado até a troca de protocolo — antes dela não há
        // para quem mandar `capture-pane`.
        //
        // A marca de hook esperado já foi posta acima e vale para os dois casos:
        // a captura desenha texto na tela e não mexe nela (ver
        // `mark_hook_expected`).
        if reattach && plan.integration.is_integrated() {
            let _ = pty_pool.redraw_from_capture(id);
        }

        Ok(session)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        id: SessionId,
        mut cmd: CommandBuilder,
        kind: SessionKind,
        title: String,
        repo_root: Option<PathBuf>,
        worktree: Option<crate::worktree::Worktree>,
        jail: Option<Box<dyn crate::pty::JailedSpawner>>,
        cols: u16,
        rows: u16,
        owner: SessionOwner,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let cwd = self.prepare_env(&mut cmd, id);

        // A sessão do Orbit não toca o banco nem pela captura do PTY (histórico,
        // blocos, checkpoint com byte cru), e o kill leva todo job do shell
        // interativo junto. Ver `PtyPool::set_ephemeral`.
        if owner == SessionOwner::Orbit {
            pty_pool.set_ephemeral(id);
        }
        // Decisão 13 do R2: no daemon, a sessão leva o nome da aba, para a
        // lista de um TYBA de outro computador.
        // Redigido como o título que vai ao banco (princípio 10): o daemon o
        // mostra a quem lista, inclusive um TYBA de outro computador.
        pty_pool.set_label(id, redact::redact(&title).into_owned());

        // O tipo vai junto porque o palpite de tela depende dele: sessão de
        // agente do TYBA não recebe nenhum, e a sessão só entra no mapa DEPOIS
        // do spawn — quem resolve isso lá dentro não teria onde perguntar.
        let spawned = pty_pool.spawn(
            app.clone(),
            id,
            cmd,
            None,
            jail,
            cols,
            rows,
            &kind,
            Box::new(move || on_exit(id)),
        );
        if let Err(e) = spawned {
            self.profile_marks.lock().remove(&id);
            // Sem sessão não há `dispose`: a memória aberta no `set_ephemeral`
            // fecha aqui.
            crate::blocks::LIVE.close(&id.to_string());
            crate::history::LIVE.close(&id.to_string());
            return Err(e);
        }

        Ok(self.register_spawned(
            &app,
            id,
            kind,
            title,
            repo_root,
            worktree,
            cwd,
            owner,
            ConnectionState::Live,
            None,
        ))
    }

    /// D4: a sessão `info.id`, que o boot trouxe morta do banco, volta ligada
    /// ao PTY que seguiu vivo no daemon — mesmo id, mesmo título, mesma pasta,
    /// sem spawn. O token do pane volta do daemon (D5): o processo segue com
    /// o antigo, e sem ele o plugin do Claude daquele pane falaria sozinho.
    ///
    /// O checkpoint dela (o comando que rodava no ⌘Q) dá a hora do bloco que o
    /// replay refaz. Quem decide o destino dele é a thread emissora, no fim
    /// do que já tinha sido visto (ver `PtyPool::reattach`); se o religar
    /// falhar, ele fica para o dreno de sempre.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn reattach_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        info: &crate::daemon::protocol::PtyInfo,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = info.id;
        let old = self.get(id).ok_or(PtyError::NotFound(id))?;
        let started_at_ms = self
            .store
            .checkpoint_started_at(&id.to_string())
            .ok()
            .flatten();
        // O que o anel de 1 MiB pode não trazer: se o hook foi injetado no
        // spawn e o último modo prompt que o shell reportou. Só do shell local
        // — o SSH repõe o dele no marco de login.
        let shell = if matches!(old.kind, SessionKind::Shell) {
            self.store.shell_memory(id).unwrap_or_default()
        } else {
            Default::default()
        };
        pty_pool.reattach(
            app.clone(),
            info,
            &old.kind,
            started_at_ms,
            shell,
            Box::new(move || on_exit(id)),
        )?;
        // Sessão de antes de o hook do spawn ser guardado: vale o palpite de
        // sempre — o shell subiu com a integração se a preferência estava
        // ligada (bash e zsh, o caso comum).
        if matches!(old.kind, SessionKind::Shell) && shell.hook_expected.is_none() {
            pty_pool.set_hook_expected(id, self.shell_integration_enabled());
        }
        if let Some(token) = &info.meta {
            self.restore_pane_token(id, &token.0);
        }
        Ok(self.mark_reattached(self.register_spawned(
            &app,
            id,
            old.kind,
            old.title,
            old.repo_root,
            old.worktree,
            old.cwd,
            SessionOwner::Grid,
            ConnectionState::Live,
            None,
        )))
    }

    /// D5 fatia 3: o agente de um nó do Orbit que seguiu vivo no daemon volta
    /// no mesmo id. Não está no banco (sessão do Orbit nunca vai): tipo,
    /// título e pasta vêm do run. O PTY volta efêmero
    /// ([`crate::pty::PtyPool::reattach_ephemeral`]): o replay do anel não
    /// grava histórico, bloco nem checkpoint (princípio 10).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(clippy::too_many_arguments)]
    pub fn reattach_orbit_session(
        &self,
        app: AppHandle,
        pty_pool: &SharedPtyPool,
        info: &crate::daemon::protocol::PtyInfo,
        kind: SessionKind,
        title: String,
        cwd: PathBuf,
        on_exit: impl FnOnce(SessionId) + Send + 'static,
    ) -> Result<Session, PtyError> {
        let id = info.id;
        pty_pool.reattach_ephemeral(app.clone(), info, &kind, Box::new(move || on_exit(id)))?;
        if let Some(token) = &info.meta {
            self.restore_pane_token(id, &token.0);
        }
        let repo_root = crate::repo::toplevel(&cwd).map(|r| crate::repo::canonicalize_or(&r));
        Ok(self.mark_reattached(self.register_spawned(
            &app,
            id,
            kind,
            title,
            repo_root,
            None,
            Some(cwd),
            SessionOwner::Orbit,
            ConnectionState::Live,
            None,
        )))
    }

    /// D5 fatia 3: o status em que a sessão religada estava quando o app
    /// fechou (o agente do Orbit parado esperando o dono), sem avisar de
    /// novo — o aviso já saiu antes do ⌘Q. O próximo hook o corrige.
    pub fn restore_status(&self, app: &AppHandle, id: SessionId, status: SessionStatus) {
        if let Some((_, session)) = self.apply_status(id, status) {
            emit_status(app, &session);
        }
    }

    /// O env que o spawn do pane vai pôr, aplicado antes: o `codex
    /// app-server` do spike da proposta 13 copia o env do TUI e sobe antes
    /// dele. O `spawn_session` reaplica sem trocar o token.
    #[cfg(unix)]
    pub(crate) fn apply_spawn_env(&self, cmd: &mut CommandBuilder, id: SessionId) {
        self.prepare_env(cmd, id);
    }

    /// Ambiente comum a todo spawn. Devolve o cwd que a sessão vai exibir.
    fn prepare_env(&self, cmd: &mut CommandBuilder, id: SessionId) -> Option<PathBuf> {
        cmd.env("TERM", "xterm-256color");
        // O xterm.js desenha cor de 24 bits, mas só o `TERM` não diz isso: sem
        // `COLORTERM` o nvim e o hx caem na paleta de 256 e o fundo do tema
        // vira o cinza 235. O app aberto pelo Finder não herda a variável de
        // terminal nenhum, então ela nasce aqui.
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TYBA", "1");
        cmd.env("TYBA_SESSION_ID", id.to_string());
        // Contrato da CLI (`tyba capture $TYBA_PANE`): o pane é a sessão do
        // core — um PTY por pane. O workspace NÃO vai no env: o pane entra no
        // layout depois do spawn e a aba pode mudar de lugar; `tyba ls` diz
        // onde ele está agora.
        cmd.env("TYBA_SESSION", id.to_string());
        cmd.env("TYBA_PANE", id.to_string());
        // O shim de agente no rc precisa saber QUEM chamar. Sem isto ele não
        // tem binário para invocar e se desliga sozinho — que é a falha aberta
        // funcionando, mas também a feature inteira desligada em silêncio.
        if let Ok(exe) = std::env::current_exe() {
            cmd.env("TYBA_BIN", exe);
        }
        // M6-B: token do pane, para o plugin do Claude Code se autenticar no
        // canal. Aleatório (2 × UUID v4), só em memória, um por sessão. O
        // comando que já passou por aqui (o do Codex com o app-server do
        // spike da proposta 13, ver `apply_spawn_env`) mantém o dele.
        let prepared = self
            .pane_tokens
            .lock()
            .get(&id)
            .filter(|t| cmd.get_env("TYBA_PANE_TOKEN") == Some(std::ffi::OsStr::new(t.as_str())))
            .cloned();
        let token = prepared.unwrap_or_else(|| {
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
        });
        cmd.env("TYBA_PANE_TOKEN", &token);
        self.pane_tokens.lock().insert(id, token);
        // M6-A: o wrapper `claude` no PATH do pane (o rc o põe na frente) e o
        // claude de verdade, resolvido aqui — o `_jail` e o wrapper executam
        // este caminho, nunca o wrapper, e por isso não entram em loop. Só com
        // o PATH de login já resolvido: o spawn do pane nunca espera o
        // `$SHELL -lic`. Sem ele, os dois procuram no PATH pulando o wrapper.
        #[cfg(unix)]
        {
            let wrapper = agent_wrapper_dir();
            if let Some(dir) = wrapper {
                cmd.env("TYBA_WRAPPER_DIR", dir);
            }
            if let Some(real) = crate::shell_path::agent_path_if_resolved().and_then(|path| {
                crate::agent::claude_cli::real_claude(
                    None,
                    Some(&path),
                    wrapper,
                    is_executable_file,
                )
            }) {
                cmd.env("TYBA_REAL_CLAUDE", real);
            }
            if let Some(real) = crate::shell_path::agent_path_if_resolved().and_then(|path| {
                crate::agent::codex_shim::real_codex(None, Some(&path), wrapper, is_executable_file)
            }) {
                cmd.env("TYBA_REAL_CODEX", real);
            }
        }

        if let Some(command) = self.preferred_editor_command() {
            cmd.env("EDITOR", &command);
            cmd.env("VISUAL", &command);
        }

        // Lido do próprio comando: pega todo caminho de spawn (shell, agente,
        // tab de container) sem espalhar mais um parâmetro por todos eles.
        // Sem o prefixo verbatim do Windows (`\\?\`) — é o cwd que a UI exibe.
        cmd.get_cwd().map(|c| strip_verbatim_prefix(Path::new(c)))
    }

    #[allow(clippy::too_many_arguments)]
    fn register_spawned(
        &self,
        app: &AppHandle,
        id: SessionId,
        kind: SessionKind,
        title: String,
        repo_root: Option<PathBuf>,
        worktree: Option<crate::worktree::Worktree>,
        cwd: Option<PathBuf>,
        owner: SessionOwner,
        connection: ConnectionState,
        connection_failure: Option<CanoFailure>,
    ) -> Session {
        // Re-subir a MESMA sessão (retomar a conversa de um agente) não a torna
        // nova: o `ON CONFLICT` do store nem toca em `created_at`, e inventar um
        // agora aqui faria a sessão pular para o fim da lista até o próximo boot
        // devolvê-la ao lugar.
        let previous = self.sessions.read().get(&id).cloned();
        // O perfil vem do spawn; sem marca (religar no daemon, host), fica o
        // que a sessão já tinha: ela não troca de perfil.
        let marked = self.profile_marks.lock().remove(&id);
        let (follows_cd, profile_born_in) = follow_of(marked.as_ref(), previous.as_ref());
        let mark = mark_or_previous(marked, previous.as_ref());
        // O processo é outro: turno aberto e árvores do anterior não valem.
        self.turns.forget(id);
        // A aba de host reaberta é o MESMO PTY no daemon: o estado do agente
        // que o replay já trouxe vale (a saída do PTY o limpa).
        let remote_agent = previous
            .as_ref()
            .filter(|s| match (&s.kind, &kind) {
                (SessionKind::Remote { host_id: a }, SessionKind::Remote { host_id: b }) => a == b,
                _ => false,
            })
            .and_then(|s| s.remote_agent.clone());
        // Sessão de agente: ele roda no perfil do spawn. No shell, quem diz é
        // o lançamento hospedado (ou a foto no primeiro hook).
        let agent_runs_in = matches!(kind, SessionKind::Agent { .. })
            .then(|| mark.profile.as_ref().map(|p| p.id.clone()));
        let session = Session {
            id,
            kind,
            title,
            repo_root,
            worktree,
            status: SessionStatus::Running,
            attention: false,
            created_at: previous.as_ref().map_or_else(Utc::now, |s| s.created_at),
            cwd,
            connection,
            connection_failure,
            agent_conversation_id: previous
                .as_ref()
                .and_then(|s| s.agent_conversation_id.clone()),
            observed: None,
            remote_agent,
            remote_install: None,
            agent_model: None,
            status_note: None,
            subagents_working: false,
            agent_usage: None,
            last_turn: None,
            turn_open: false,
            turn_started_at_ms: None,
            turn_prompt: None,
            paused_at_ms: None,
            paused_ms: 0,
            waiting_since_ms: None,
            last_words: None,
            shell_resume_offer: false,
            epoch: reopened_epoch(previous.as_ref()),
            agent_conversation_cwd: previous.and_then(|s| s.agent_conversation_cwd),
            owner,
            profile: mark.profile,
            login_for: mark.login_for,
            profile_mode: mark.profile_mode,
            profile_hint: None,
            agent_profile_hint: None,
            agent_cwd: None,
            agent_runs_in,
            follows_cd,
            profile_born_in,
        };
        self.sessions.write().insert(id, session.clone());
        self.spawned_at
            .lock()
            .insert(id, Some(std::time::Instant::now()));
        self.persist(&session);
        emit_status(app, &session);
        session
    }

    /// O PTY religado do daemon subiu antes desta execução.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn mark_reattached(&self, session: Session) -> Session {
        self.spawned_at.lock().insert(session.id, None);
        session
    }

    /// Shells e agentes locais vivos da grade com o instante em que o processo
    /// subiu (`None`: antes desta execução). Os de SSH, host e container rodam
    /// fora do processo do TYBA e não entram; os de nó do Orbit não têm pane
    /// na grade para reabrir.
    pub fn live_local_spawns(&self) -> Vec<(SessionId, Option<std::time::Instant>)> {
        let spawned = self.spawned_at.lock();
        self.sessions
            .read()
            .values()
            .filter(|s| matches!(s.kind, SessionKind::Shell | SessionKind::Agent { .. }))
            .filter(|s| s.owner == SessionOwner::Grid)
            .filter(|s| {
                !matches!(
                    s.status,
                    SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                )
            })
            .map(|s| (s.id, spawned.get(&s.id).copied().flatten()))
            .collect()
    }

    /// Grava a sessão no banco, salvo a do Orbit ([`SessionOwner`]).
    fn persist(&self, s: &Session) {
        if s.owner == SessionOwner::Orbit {
            return;
        }
        // Sessão que não foi gravada não pode ser dada por órfã no daemon
        // pelo próximo boot (D6): a marca fica fora do banco que falhou.
        if self.store.upsert_session(s).is_err() {
            self.store.note_unsaved(s.id);
        }
    }

    pub fn list(&self) -> Vec<Session> {
        let mut v: Vec<_> = self.sessions.read().values().cloned().collect();
        v.sort_by_key(|s| s.created_at);
        v
    }

    /// A sessão remota recém-registrada como está AGORA: se ela saiu antes
    /// do registro, o `on_exit` já rodou ([`ExitAfterRegister`]) e o
    /// `Running` do registro estaria velho na resposta do comando (gate do
    /// 5a). Retirada nesse meio, a abertura falha.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn as_registered(&self, registered: Session) -> Result<Session, PtyError> {
        self.get(registered.id)
            .ok_or_else(|| PtyError::Spawn("a sessão saiu no host antes de abrir".into()))
    }

    pub fn get(&self, id: SessionId) -> Option<Session> {
        self.sessions.read().get(&id).cloned()
    }

    /// Ids das sessões de shell locais, sem clonar as `Session` inteiras: é o que
    /// o poll de detecção de agente varre a cada tick, então precisa ser barato.
    pub fn shell_ids(&self) -> Vec<SessionId> {
        self.sessions
            .read()
            .iter()
            .filter(|(_, s)| matches!(s.kind, SessionKind::Shell))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Grava o palpite de tela. **Não toca `status` nem `attention`.**
    ///
    /// Recusa sessão de agente lançada pelo TYBA: ali existe hook, e hook é
    /// autoridade. Deixar as duas fontes coexistirem na mesma sessão não
    /// corromperia nada (são campos diferentes), mas daria à UI duas respostas
    /// para a mesma pergunta — e a de tela é a pior das duas.
    ///
    /// Não persiste: ver [`Session::observed`].
    pub fn set_observed(&self, app: &AppHandle, id: SessionId, observed: Option<ObservedAgent>) {
        if let Some(session) = self.apply_observed(id, observed) {
            emit_status(app, &session);
        }
    }

    /// A mutação, sem IPC. Devolve a sessão quando algo mudou — `None` quando
    /// não há o que emitir.
    ///
    /// Separado do [`Self::set_observed`] para poder ser testado sem
    /// `AppHandle`: o mock do Tauri usa `MockRuntime`, e o resto do core é
    /// tipado em `Wry`.
    fn apply_observed(&self, id: SessionId, observed: Option<ObservedAgent>) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if matches!(s.kind, SessionKind::Agent { .. }) {
            return None;
        }
        if s.observed == observed {
            return None;
        }
        s.observed = observed;
        sync_waiting_since(s, crate::approvals::now_ms());
        Some(s.clone())
    }

    /// SSH fase 2, bloco 7: o evento do hook do agente de uma aba de host
    /// (ver `remote::agent_events`). Só vale para a sessão `Remote` deste
    /// `host_id`: id desconhecido, de sessão local ou de outro host é
    /// ignorado. Só memória, nunca o banco.
    ///
    /// `None`: a sessão não é desta origem. Senão, a sessão quando algo
    /// mudou e o aviso.
    pub fn apply_remote_agent(
        &self,
        id: SessionId,
        host_id: &str,
        event: &crate::status::remote_agent::RemoteEvent,
        replay: bool,
    ) -> Option<(
        Option<Session>,
        Option<crate::status::remote_agent::Notice>,
        bool,
    )> {
        let mut sessions = self.sessions.write();
        let mut pending = self.pending_remote_agent.lock();
        // Ainda não registrada, ou registrada e à espera da adoção: guarda,
        // na ordem, para o registro.
        if !sessions.contains_key(&id) || pending.contains_key(&id) {
            let now = std::time::Instant::now();
            pending.retain(|_, p| now.duration_since(p.at) < PENDING_REMOTE_AGENT_TTL);
            if pending.len() < PENDING_REMOTE_AGENT_MAX || pending.contains_key(&id) {
                let p = pending.entry(id).or_insert_with(|| PendingRemoteAgent {
                    at: now,
                    events: Vec::new(),
                });
                if p.events.len() == PENDING_REMOTE_AGENT_MAX {
                    p.events.remove(0);
                }
                p.events.push((host_id.to_string(), event.clone(), replay));
            }
            return None;
        }
        drop(pending);
        let s = sessions.get_mut(&id)?;
        if !matches!(&s.kind, SessionKind::Remote { host_id: h } if h == host_id) {
            return None;
        }
        let was_waiting = s.remote_agent.as_ref().is_some_and(|a| a.waiting());
        let (next, notice) =
            crate::status::remote_agent::step(s.remote_agent.as_ref(), event, replay);
        let left_wait = was_waiting && !next.as_ref().is_some_and(|a| a.waiting());
        if s.remote_agent == next {
            return Some((None, notice, left_wait));
        }
        s.remote_agent = next;
        sync_waiting_since(s, crate::approvals::now_ms());
        Some((Some(s.clone()), notice, left_wait))
    }

    /// Aplica, na ordem, o `Agent` que chegou antes do registro da sessão
    /// `Remote` deste host (ver `pending_remote_agent`). Devolve a sessão,
    /// se mudou, e os avisos, cada um com o `replay` do evento — o replay de
    /// uma espera ainda não avisada avisa (escolha 13).
    pub fn adopt_remote_agent(
        &self,
        id: SessionId,
        host_id: &str,
    ) -> (
        Option<Session>,
        Vec<(crate::status::remote_agent::Notice, bool)>,
    ) {
        let mut sessions = self.sessions.write();
        let Some(p) = self
            .pending_remote_agent
            .lock()
            .remove(&id)
            .filter(|p| p.at.elapsed() < PENDING_REMOTE_AGENT_TTL)
        else {
            return (None, Vec::new());
        };
        let Some(s) = sessions.get_mut(&id) else {
            return (None, Vec::new());
        };
        if !matches!(&s.kind, SessionKind::Remote { host_id: h } if h == host_id) {
            return (None, Vec::new());
        }
        let before = s.remote_agent.clone();
        let mut notices = Vec::new();
        for (_, event, replay) in p.events.iter().filter(|(h, ..)| h == host_id) {
            let (next, notice) =
                crate::status::remote_agent::step(s.remote_agent.as_ref(), event, *replay);
            s.remote_agent = next;
            notices.extend(notice.map(|n| (n, *replay)));
        }
        sync_waiting_since(s, crate::approvals::now_ms());
        let changed = (s.remote_agent != before).then(|| s.clone());
        (changed, notices)
    }

    /// Claude cru (plugin): tira o "pedindo" quando ele volta a trabalhar.
    pub fn leave_native_prompt(&self, app: &AppHandle, id: SessionId) {
        if let Some(next) = self
            .get(id)
            .and_then(|s| crate::status::agent_events::status_leaving_plugin_prompt(&s.status))
        {
            self.set_status(app, id, next);
        }
    }

    pub fn set_status(&self, app: &AppHandle, id: SessionId, status: SessionStatus) {
        if let Some((prev, session)) = self.apply_status(id, status) {
            crate::diag!(
                "status",
                "sessão {id} ({:?}): {} -> {}",
                session.kind,
                prev.diag_label(),
                session.status.diag_label()
            );
            emit_status(app, &session);
            crate::agent::asking::on_status(app, id, &session.status);
            crate::agent::prompt_queue::on_status(app, id, &prev, &session.status);
            crate::notifications::record(app, |n| n.status_changed(Some(&prev), &session));
            // O PTY da aba de host saiu: a espera remota que estava aberta
            // no Inbox deixa de estar (pela fila do tratador remoto, depois
            // dos avisos que ainda estão nela).
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if matches!(session.kind, SessionKind::Remote { .. })
                && matches!(
                    session.status,
                    SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                )
            {
                crate::remote::agent_events::waits_settled(app, id);
            }
        }
    }

    /// A mutação de status, sem IPC — mesmo corte de [`Self::apply_observed`],
    /// pelo mesmo motivo.
    ///
    /// `pub(crate)` (Entrega C): os testes de `agent::auth_watch` precisam
    /// mover uma sessão de `Idle`/`AwaitingInput` de volta pra `Running` sem
    /// passar por `set_status`, que exige um `AppHandle` concreto (Wry) —
    /// `tauri::test::mock_app()` devolve `AppHandle<MockRuntime>`, um tipo
    /// diferente. Continua sem IPC, mesmo comportamento de antes.
    ///
    /// Devolve também o status ANTERIOR, lido no mesmo lock de escrita: lido
    /// num lock à parte, um `set_status` concorrente no meio gera uma
    /// transição que nunca aconteceu.
    pub(crate) fn apply_status(
        &self,
        id: SessionId,
        status: SessionStatus,
    ) -> Option<(SessionStatus, Session)> {
        let status = status.redacted();
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        let attention = status.wants_attention() && matches!(s.kind, SessionKind::Agent { .. });
        if s.status == status && s.attention == attention {
            return None;
        }
        s.attention = attention;
        // Saiu de `Running`: o motivo "subagentes trabalhando" não vale mais.
        if !matches!(status, SessionStatus::Running) {
            s.subagents_working = false;
        }
        // O PTY da aba de host saiu: o agente de lá não está mais.
        if matches!(
            status,
            SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
        ) {
            s.remote_agent = None;
            self.pending_remote_agent.lock().remove(&id);
        }
        let prev = std::mem::replace(&mut s.status, status);
        sync_waiting_since(s, crate::approvals::now_ms());
        self.persist(s);
        Some((prev, s.clone()))
    }

    /// Grava o uso que o `statusLine` reportou e avisa o front. Só memória:
    /// sem `upsert_session`, porque nada daqui vai para o SQLite.
    pub fn set_agent_usage(
        &self,
        app: &AppHandle,
        id: SessionId,
        usage: Option<crate::agent::usage::AgentUsage>,
    ) {
        if let Some(session) = self.apply_agent_usage(id, usage) {
            emit_status(app, &session);
        }
    }

    /// A mutação, sem IPC (mesmo corte de [`Self::apply_observed`]). `None`
    /// quando nada mudou.
    pub(crate) fn apply_agent_usage(
        &self,
        id: SessionId,
        usage: Option<crate::agent::usage::AgentUsage>,
    ) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.agent_usage == usage {
            return None;
        }
        s.agent_usage = usage;
        Some(s.clone())
    }

    /// Grava o resumo do turno que acabou e avisa o front. Só memória.
    pub fn set_last_turn(
        &self,
        app: &AppHandle,
        id: SessionId,
        digest: crate::agent::turn::TurnDigest,
    ) {
        if let Some(session) = self.apply_last_turn(id, digest) {
            emit_status(app, &session);
        }
    }

    /// A mutação, sem IPC (mesmo corte de [`Self::apply_agent_usage`]). O
    /// resumo de um turno mais antigo, que terminou de calcular depois, não
    /// troca o de um mais novo. `turn_open` sai daqui junto com o resumo, e
    /// continua ligado se o turno seguinte já começou.
    pub(crate) fn apply_last_turn(
        &self,
        id: SessionId,
        digest: crate::agent::turn::TurnDigest,
    ) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.last_turn
            .as_ref()
            .is_some_and(|last| last.seq > digest.seq)
        {
            return None;
        }
        s.last_turn = Some(digest);
        let started = self.turns.open_started_at(id);
        if s.turn_started_at_ms != started {
            reset_pause(s);
        }
        s.turn_started_at_ms = started;
        s.turn_prompt = self.turns.open_prompt(id);
        s.turn_open = s.turn_started_at_ms.is_some();
        Some(s.clone())
    }

    /// Um turno abriu: avisa o front.
    pub fn set_turn_open(&self, app: &AppHandle, id: SessionId) {
        if let Some(session) = self.apply_turn_open(id) {
            emit_status(app, &session);
        }
    }

    pub(crate) fn apply_turn_open(&self, id: SessionId) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        // O resumo do turno anterior pode chegar depois do prompt novo: aí
        // `turn_open` já está ligado, mas o começo é outro.
        let started = self.turns.open_started_at(id);
        if s.turn_open && s.turn_started_at_ms == started {
            return None;
        }
        s.turn_open = true;
        s.turn_started_at_ms = started;
        s.turn_prompt = self.turns.open_prompt(id);
        reset_pause(s);
        Some(s.clone())
    }

    /// Pausa ou retoma o agente: só o estado, sem sinal — quem chama manda
    /// o SIGSTOP/SIGCONT antes ([`crate::pty::PtyPool::signal_group`]).
    /// Pausa só sessão de agente aberta pelo TYBA (o agente é o líder do
    /// PTY; num shell, o job parado faria o shell tomar o terminal) e com
    /// turno aberto. Retomar vale sempre que está pausada. `Err` quando não
    /// pode; `Ok(None)` quando já estava assim.
    pub(crate) fn apply_paused(
        &self,
        id: SessionId,
        paused: bool,
        now_ms: u64,
    ) -> Result<Option<Session>, String> {
        let mut sessions = self.sessions.write();
        let s = sessions
            .get_mut(&id)
            .ok_or_else(|| crate::error::AppError::new("session.not_found").json())?;
        match (paused, s.paused_at_ms) {
            (true, Some(_)) | (false, None) => Ok(None),
            (true, None) => {
                if !matches!(s.kind, SessionKind::Agent { .. }) {
                    return Err(crate::error::AppError::new("session.pause_not_agent").json());
                }
                if s.turn_started_at_ms.is_none() {
                    return Err(crate::error::AppError::new("session.pause_no_turn").json());
                }
                s.paused_at_ms = Some(now_ms);
                Ok(Some(s.clone()))
            }
            (false, Some(since)) => {
                s.paused_ms += now_ms.saturating_sub(since);
                s.paused_at_ms = None;
                Ok(Some(s.clone()))
            }
        }
    }

    /// Ver [`Self::apply_paused`].
    pub fn set_paused(
        &self,
        app: &AppHandle,
        id: SessionId,
        paused: bool,
        now_ms: u64,
    ) -> Result<(), String> {
        if let Some(session) = self.apply_paused(id, paused, now_ms)? {
            emit_status(app, &session);
        }
        Ok(())
    }

    /// Mexe na fala final guardada para o handoff. Sem IPC e sem `persist`:
    /// o campo não sai do core.
    pub(crate) fn update_last_words(
        &self,
        id: SessionId,
        f: impl FnOnce(&mut Option<crate::agent::handoff::LastWords>),
    ) {
        if let Some(s) = self.sessions.write().get_mut(&id) {
            f(&mut s.last_words);
        }
    }

    /// Grava o id da conversa nativa do agente. Chamado de dentro do handler de
    /// hooks, que roda a cada evento: sai cedo quando nada mudou, para não
    /// transformar `PreToolUse` num `UPDATE` por ferramenta executada.
    ///
    /// Id implausível é descartado em silêncio — ele viraria argumento de
    /// `claude --resume` / `codex resume`, e o que não passa por
    /// [`crate::agent::conversation::is_plausible`] não chega ao argv.
    ///
    /// `cwd` é a pasta em que a conversa roda, e anda em par com o id: um id
    /// novo troca a pasta junto (mesmo para `None`); o mesmo id só a atualiza
    /// quando vem uma (`None` ali é "não sei", não "esqueça").
    pub fn set_agent_conversation_id(
        &self,
        app: &AppHandle,
        id: SessionId,
        conversation: &str,
        cwd: Option<&Path>,
    ) {
        if !crate::agent::conversation::is_plausible(conversation) {
            return;
        }
        let mut sessions = self.sessions.write();
        let Some(s) = sessions.get_mut(&id) else {
            return;
        };
        if !pair_conversation(s, conversation, cwd) {
            return;
        }
        self.persist(s);
        emit_status(app, s);
    }

    /// Liga o convite de retomar a conversa do Claude num shell restaurado.
    /// Só para shell com id de conversa plausível — o resto não tem o que
    /// retomar por este caminho.
    pub fn offer_shell_resume(&self, app: &AppHandle, id: SessionId) {
        let mut sessions = self.sessions.write();
        let Some(s) = sessions.get_mut(&id) else {
            return;
        };
        let plausible = s
            .agent_conversation_id
            .as_deref()
            .is_some_and(crate::agent::conversation::is_plausible);
        if !matches!(s.kind, SessionKind::Shell) || !plausible || s.shell_resume_offer {
            return;
        }
        s.shell_resume_offer = true;
        emit_status(app, s);
    }

    /// Desliga o convite (dono dispensou, aceitou, ou um agente subiu no
    /// shell). Idempotente: sem convite, não emite nada.
    pub fn clear_shell_resume_offer(&self, app: &AppHandle, id: SessionId) {
        let mut sessions = self.sessions.write();
        let Some(s) = sessions.get_mut(&id) else {
            return;
        };
        if !s.shell_resume_offer {
            return;
        }
        s.shell_resume_offer = false;
        emit_status(app, s);
    }

    /// Desliga o convite de todo shell que oferecia retomar `conversation` —
    /// ela acabou de ser retomada em um deles.
    pub fn clear_shell_resume_offers_for(&self, app: &AppHandle, conversation: &str) {
        let mut sessions = self.sessions.write();
        for s in sessions.values_mut() {
            if s.shell_resume_offer && s.agent_conversation_id.as_deref() == Some(conversation) {
                s.shell_resume_offer = false;
                emit_status(app, s);
            }
        }
    }

    /// A conversa que o clique em "Retomar" deve retomar (com a pasta gravada
    /// junto, ainda não validada), ou o motivo de não dar. Só shell vivo, com o
    /// convite ainda de pé e id plausível — o id veio do disco e vira texto
    /// digitado no shell.
    pub fn shell_resume_target(&self, id: SessionId) -> Result<(String, Option<PathBuf>), String> {
        let sessions = self.sessions.read();
        let s = sessions
            .get(&id)
            .ok_or_else(|| crate::error::AppError::new("session.not_found").json())?;
        shell_resume_target_of(s)
    }

    /// Guarda o modelo que o agente declarou no payload do hook. Chamado a cada
    /// evento: sai cedo quando nada mudou. Não vai ao SQLite.
    pub fn set_agent_model(&self, app: &AppHandle, id: SessionId, model: &str) {
        if let Some(session) = self.apply_agent_model(id, model) {
            emit_status(app, &session);
        }
    }

    fn apply_agent_model(&self, id: SessionId, model: &str) -> Option<Session> {
        let model = plausible_model(model)?;
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.agent_model.as_deref() == Some(model) {
            return None;
        }
        s.agent_model = Some(model.to_string());
        Some(s.clone())
    }

    /// Marca (ou desmarca) que a sessão roda só por subagente. Não vai ao
    /// SQLite.
    pub fn set_subagents_working(&self, app: &AppHandle, id: SessionId, working: bool) {
        if let Some(session) = self.apply_subagents_working(id, working) {
            emit_status(app, &session);
        }
    }

    fn apply_subagents_working(&self, id: SessionId, working: bool) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.subagents_working == working {
            return None;
        }
        s.subagents_working = working;
        Some(s.clone())
    }

    /// O estado de conexão de uma sessão sem Cano (a de host, R2 bloco 5).
    pub fn set_connection(&self, app: &AppHandle, id: SessionId, connection: ConnectionState) {
        if let Some(session) = self.apply_connection(id, connection) {
            emit_status(app, &session);
        }
    }

    /// A mutação de [`Self::set_connection`], sem IPC.
    pub(crate) fn apply_connection(
        &self,
        id: SessionId,
        connection: ConnectionState,
    ) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.connection == connection {
            return None;
        }
        s.connection = connection;
        // O "derrubado lá" vale só enquanto a aba está fora do ar.
        if connection != ConnectionState::Dropped
            && s.connection_failure
                .as_ref()
                .is_some_and(|f| f.reason == crate::ssh::classify::FailureReason::DroppedByOwner)
        {
            s.connection_failure = None;
        }
        Some(s.clone())
    }

    /// O dono do aparelho de lá derrubou a conexão desta sessão (gate do
    /// T7b, C1): a aba diz isso no véu até voltar. Sem IPC: quem emite é o
    /// [`Self::set_connection`] que vem logo depois.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn mark_dropped_by_owner(&self, id: SessionId) {
        if let Some(s) = self.sessions.write().get_mut(&id) {
            s.connection_failure = Some(crate::ssh::classify::CanoFailure {
                reason: crate::ssh::classify::FailureReason::DroppedByOwner,
                detail: String::new(),
            });
        }
    }

    /// S5: a fase da instalação do agente em todas as abas do host
    /// `host_id` (a instalação é do host, não de uma aba).
    pub fn set_remote_install(
        &self,
        app: &AppHandle,
        host_id: &str,
        install: Option<RemoteInstall>,
    ) {
        for session in self.apply_remote_install(host_id, install) {
            emit_status(app, &session);
        }
    }

    /// A mutação de [`Self::set_remote_install`], sem IPC: as sessões que
    /// mudaram.
    pub(crate) fn apply_remote_install(
        &self,
        host_id: &str,
        install: Option<RemoteInstall>,
    ) -> Vec<Session> {
        let mut sessions = self.sessions.write();
        sessions
            .values_mut()
            .filter(|s| matches!(&s.kind, SessionKind::Remote { host_id: h } if h == host_id))
            .filter(|s| s.remote_install != install)
            .map(|s| {
                s.remote_install = install.clone();
                s.clone()
            })
            .collect()
    }

    /// Troca o título da sessão (`tyba rename <pane>`): o rótulo do pane no
    /// `tyba ls` e no app. Vai ao SQLite (redigido lá). `false` se a sessão
    /// não existe.
    pub fn set_title(&self, app: &AppHandle, id: SessionId, title: &str) -> bool {
        let Some(session) = self.apply_title(id, title) else {
            return self.sessions.read().contains_key(&id);
        };
        self.persist(&session);
        emit_status(app, &session);
        true
    }

    fn apply_title(&self, id: SessionId, title: &str) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.title == title {
            return None;
        }
        s.title = title.to_string();
        Some(s.clone())
    }

    /// Põe ou tira a nota de atividade da sessão. Não vai ao SQLite.
    pub fn set_status_note(&self, app: &AppHandle, id: SessionId, note: Option<&str>) {
        if let Some(session) = self.apply_status_note(id, note) {
            emit_status(app, &session);
        }
    }

    fn apply_status_note(&self, id: SessionId, note: Option<&str>) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        if s.status_note.as_deref() == note {
            return None;
        }
        s.status_note = note.map(str::to_string);
        Some(s.clone())
    }

    /// D5: o token que o processo de um PTY religado recebeu no spawn, de
    /// volta do daemon. Só em memória, como o de um spawn novo.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn restore_pane_token(&self, id: SessionId, token: &str) {
        self.pane_tokens.lock().insert(id, token.to_string());
    }

    /// A sessão dona de um token de pane (M6-B), comparando em tempo
    /// constante. `None` para token desconhecido ou de sessão que já saiu.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn session_for_pane_token(&self, token: &str) -> Option<SessionId> {
        let tokens = self.pane_tokens.lock();
        let mut found = None;
        for (id, known) in tokens.iter() {
            if crate::agent::claude_plugin::token_eq(known, token) {
                found = Some(*id);
            }
        }
        found.filter(|id| self.sessions.read().contains_key(id))
    }

    /// Começa (ou recomeça) o ciclo do Cano de uma sessão, e leva a fase dele
    /// para a sessão pelo mesmo caminho de qualquer decisão.
    pub(crate) fn track_cano(
        &self,
        id: SessionId,
        lifecycle: cano::CanoLifecycle,
    ) -> Option<Session> {
        self.canos.lock().insert(id, lifecycle);
        self.apply_cano(id, |_| cano::CanoDecision::Nothing).1
    }

    /// Única escrita de `connection` e `connection_failure`: roda um evento na
    /// máquina do Cano e copia o resultado para a sessão. Sem IPC — mesmo corte
    /// de [`Self::apply_observed`]. `None` na sessão quando nada mudou.
    pub(crate) fn apply_cano(
        &self,
        id: SessionId,
        event: impl FnOnce(&mut cano::CanoLifecycle) -> cano::CanoDecision,
    ) -> (cano::CanoDecision, Option<Session>) {
        let mut canos = self.canos.lock();
        let Some(lifecycle) = canos.get_mut(&id) else {
            return (cano::CanoDecision::Nothing, None);
        };
        let decision = event(lifecycle);
        let connection = lifecycle.state();
        let failure = lifecycle.failure().cloned().map(|f| CanoFailure {
            detail: redact::redact(&f.detail).into_owned(),
            ..f
        });
        if decision == cano::CanoDecision::Dispose {
            canos.remove(&id);
        }
        drop(canos);

        let mut sessions = self.sessions.write();
        let Some(s) = sessions.get_mut(&id) else {
            return (decision, None);
        };
        if s.connection == connection && s.connection_failure == failure {
            return (decision, None);
        }
        s.connection = connection;
        s.connection_failure = failure;
        (decision, Some(s.clone()))
    }

    pub fn cano(
        &self,
        app: &AppHandle,
        id: SessionId,
        event: impl FnOnce(&mut cano::CanoLifecycle) -> cano::CanoDecision,
    ) -> cano::CanoDecision {
        let (decision, changed) = self.apply_cano(id, event);
        if let Some(session) = changed {
            emit_status(app, &session);
        }
        decision
    }

    /// O marco apareceu: conexão no ar, e só agora o login conta como fato —
    /// para o boot (`ssh_logged_in`) e para o card (`last_connected_at`).
    pub(crate) fn apply_cano_login(
        &self,
        id: SessionId,
        now: DateTime<Utc>,
    ) -> (cano::CanoDecision, Option<Session>) {
        let result = self.apply_cano(id, |c| c.logged_in(now));
        let host_id = match self.get(id).map(|s| s.kind) {
            Some(SessionKind::Ssh { host_id }) => host_id,
            _ => return result,
        };
        let _ = self.store.mark_ssh_logged_in(id);
        let _ = self.store.touch_host_connected(&host_id, now);
        result
    }

    pub fn cano_logged_in(&self, app: &AppHandle, id: SessionId, now: DateTime<Utc>) {
        if let (_, Some(session)) = self.apply_cano_login(id, now) {
            emit_status(app, &session);
        }
        // Remoto R1: o daemon do TYBA no host (consentimento no pane). Em
        // segundo plano; com "Nunca neste host", nada.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(SessionKind::Ssh { host_id }) = self.get(id).map(|s| s.kind) {
            crate::remote::flow::on_login(app, &self.store, id, &host_id);
        }
    }

    /// Tentativa pedida pelo dono. Sessão sem ciclo em memória (layout mantido
    /// no boot, sem Cano) ganha um ciclo novo.
    pub fn cano_retry(
        &self,
        app: &AppHandle,
        id: SessionId,
        now: DateTime<Utc>,
    ) -> cano::CanoDecision {
        let has_cycle = self.canos.lock().contains_key(&id);
        if !has_cycle {
            if !matches!(self.get(id).map(|s| s.kind), Some(SessionKind::Ssh { .. })) {
                return cano::CanoDecision::Nothing;
            }
            if let Some(session) = self.track_cano(id, cano::CanoLifecycle::connecting()) {
                emit_status(app, &session);
            }
            return cano::CanoDecision::Respawn;
        }
        self.cano(app, id, |c| c.retry(now))
    }

    /// Regra 19 no boot: esquece as SSH Sessions cujo Cano nunca autenticou
    /// (o tmux só sobe depois do login) e devolve o ciclo das que religam.
    pub fn boot_ssh(
        &self,
        mode: StartupMode,
        now: DateTime<Utc>,
    ) -> HashMap<SessionId, cano::CanoLifecycle> {
        let candidates: Vec<(SessionId, SessionKind)> = self
            .sessions
            .read()
            .values()
            .map(|s| (s.id, s.kind.clone()))
            .collect();
        let mut reattach = HashMap::new();
        for (id, kind) in candidates {
            if !matches!(kind, SessionKind::Ssh { .. }) {
                continue;
            }
            // Erro de leitura não apaga: na dúvida a sessão fica como estava.
            let logged_in = self.store.ssh_logged_in(id).unwrap_or(true);
            match cano::ssh_boot(&kind, logged_in, mode, now) {
                Some(cano::SshBoot::Forget) => self.forget(id),
                Some(cano::SshBoot::Reattach(lifecycle)) => {
                    reattach.insert(id, lifecycle);
                }
                Some(cano::SshBoot::Keep) | None => {}
            }
        }
        reattach
    }

    /// Grava a pasta em que o usuário abriu uma sessão local nas pastas
    /// recentes da tela inicial. Só a pasta com que a sessão nasce: o `cd` do
    /// shell (OSC 7) não passa por aqui. Ver [`recent_folder_candidate`].
    pub fn remember_recent_folder(&self, kind: &SessionKind, requested: Option<&Path>) {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let Some(folder) = recent_folder_candidate(kind, requested, home.as_deref()) else {
            return;
        };
        // Worktree que o próprio TYBA criou (review, conflito) não é pasta
        // escolhida: agente aberto pela tela inicial numa pasta do usuário é.
        if crate::worktree::managed_root()
            .is_ok_and(|root| folder.starts_with(crate::repo::canonicalize_or(&root)))
        {
            return;
        }
        let at_ms = crate::approvals::now_ms() as i64;
        if let Err(e) = self
            .store
            .touch_recent_folder(&folder.to_string_lossy(), at_ms)
        {
            eprintln!("tyba: pasta recente não gravada: {e}");
        }
    }

    pub fn mark_seen(&self, app: &AppHandle, id: SessionId) {
        if let Some(s) = self.apply_seen(id) {
            emit_status(app, &s);
        }
    }

    /// A mutação do `mark_seen`, sem IPC: apaga a atenção da sessão e o
    /// "concluído" do agente remoto. `None` quando nada mudou.
    fn apply_seen(&self, id: SessionId) -> Option<Session> {
        let mut sessions = self.sessions.write();
        let s = sessions.get_mut(&id)?;
        let remote_unseen = s.remote_agent.as_ref().is_some_and(|a| a.unseen);
        if !s.attention && !remote_unseen {
            return None;
        }
        s.attention = false;
        if let Some(agent) = s.remote_agent.as_mut() {
            agent.unseen = false;
        }
        Some(s.clone())
    }

    pub fn dispose(&self, pty_pool: &SharedPtyPool, id: SessionId) {
        let removed = self.sessions.write().remove(&id);
        crate::agent::asking::book().clear(id);
        crate::agent::prompt_queue::book().forget(id);
        self.canos.lock().remove(&id);
        self.pane_tokens.lock().remove(&id);
        self.spawned_at.lock().remove(&id);
        self.turns.forget(id);
        crate::history::forget_session_host(&id.to_string());
        // O canal por Host sobrevive à sessão (ele é do Host), então o que é
        // por sessão sai daqui — senão cada SSH Session que já existiu deixa um
        // teto pendurado pela vida do app.
        if let Some(queries) = self.host_queries.get() {
            queries.forget_session(id);
            // A última sessão do Host fecha o canal: o `ssh -s sftp` dele
            // seguraria o ControlMaster de pé sem sessão nenhuma.
            if let Some(SessionKind::Ssh { host_id }) = removed.as_ref().map(|s| &s.kind) {
                if !self.has_open_ssh_session(host_id) {
                    queries.forget_host(host_id);
                }
            }
        }
        // O painel de arquivos remoto é desta sessão (outro `ssh -s sftp`).
        if let Some(panels) = self.remote_files.get() {
            panels.close(id);
        }
        if pty_pool.kill(id).is_err() {
            if let (Some(session), Some(hook)) = (&removed, self.orphaned.get()) {
                hook(session);
            }
        }
        // Depois do kill: o EOF que ele provoca finaliza o bloco em voo. O
        // `close` também barra o que o finalizador entregar mais tarde.
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        // A linha da sessão aberta em outro TYBA é daquele app (D7 (c)).
        if !self.is_elsewhere(id) {
            let _ = self.store.remove_session(id);
        }
    }

    /// Se ainda há SSH Session aberta (não encerrada) deste Host.
    fn has_open_ssh_session(&self, host_id: &str) -> bool {
        self.sessions.read().values().any(|s| {
            matches!(&s.kind, SessionKind::Ssh { host_id: h } if h == host_id)
                && !matches!(
                    s.status,
                    SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                )
        })
    }

    /// "Desanexar" a sessão de host `id` (R2, decisão do dono 2026-12-05):
    /// a aba sai, a sessão segue viva lá e o histórico daqui fica, como o
    /// de uma sessão encerrada aqui — linha no banco, blocos, scrollback.
    /// Ela vira morta (`Exited`) e sem aba: o boot não a religa; quem a
    /// reabre é o dono, pelo "Abrir".
    ///
    /// Primeiro passo, ANTES do `Detach` na rede (gate do R2): grava a morte
    /// já, para um ⌘Q no meio não deixar a linha `Running` que o boot
    /// religaria, e avisa a tela e o `tyba events`.
    pub fn mark_detached(&self, app: &AppHandle, id: SessionId) {
        if let Some(ended) = self.mark_detached_quiet(id) {
            emit_status(app, &ended);
        }
    }

    fn mark_detached_quiet(&self, id: SessionId) -> Option<Session> {
        let ended = {
            let mut sessions = self.sessions.write();
            let s = sessions.get_mut(&id)?;
            s.status = SessionStatus::Exited { code: -1 };
            s.connection = ConnectionState::Live;
            s.observed = None;
            s.clone()
        };
        self.persist(&ended);
        Some(ended)
    }

    /// Segundo passo do Desanexar, depois do `Detach`: o que a sessão
    /// segurava em memória sai, e o bloco em voo fecha (a saída que a
    /// emissora processou até o corte já entrou nele).
    pub fn detach_here(&self, id: SessionId) {
        crate::agent::asking::book().clear(id);
        crate::agent::prompt_queue::book().forget(id);
        self.canos.lock().remove(&id);
        self.pane_tokens.lock().remove(&id);
        self.turns.forget(id);
        crate::history::forget_session_host(&id.to_string());
        if let Some(queries) = self.host_queries.get() {
            queries.forget_session(id);
        }
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
    }

    /// Traz de volta as sessões persistidas, todas mortas: o PTY não sobrevive ao
    /// processo. Antes as linhas de shell eram **apagadas** aqui — e com elas o
    /// cwd, que é justamente o que permite reabrir a sessão no mesmo lugar. Quem
    /// decide o que fazer com as mortas é o `resume_startup`, conforme a pref.
    pub fn restore(&self) -> Result<(), StoreError> {
        let persisted = self.store.load_sessions()?;
        let mut sessions = self.sessions.write();
        for mut s in persisted {
            let ended = matches!(
                s.status,
                SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
            );
            // A sessão de host (R2 bloco 6): o ⌘Q a desanexou e o processo
            // segue no daemon de lá. Volta desligada, à espera da volta
            // (`boot_remote` no `lib.rs`), nunca como encerrada.
            if !ended && matches!(s.kind, SessionKind::Remote { .. }) {
                s.connection = ConnectionState::Dropped;
            } else if !ended {
                s.status = SessionStatus::Exited { code: -1 };
                let _ = self.store.upsert_session(&s);
            }
            sessions.entry(s.id).or_insert(s);
        }
        Ok(())
    }

    /// As abas de host que o boot religa (R2 bloco 6): as que o banco
    /// trouxe vivas, com o host de cada uma.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn detached_on_host(&self) -> Vec<(SessionId, String)> {
        let mut out: Vec<(SessionId, String, DateTime<Utc>)> = self
            .sessions
            .read()
            .values()
            .filter_map(|s| match &s.kind {
                SessionKind::Remote { host_id }
                    if !matches!(
                        s.status,
                        SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                    ) =>
                {
                    Some((s.id, host_id.clone(), s.created_at))
                }
                _ => None,
            })
            .collect();
        out.sort_by_key(|(_, _, at)| *at);
        out.into_iter().map(|(id, host, _)| (id, host)).collect()
    }

    /// Sessões mortas herdadas do processo anterior, na ordem de criação.
    pub fn dead_sessions(&self) -> Vec<Session> {
        let sessions = self.sessions.read();
        let mut dead: Vec<Session> = sessions
            .values()
            .filter(|s| {
                matches!(
                    s.status,
                    SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                )
            })
            .cloned()
            .collect();
        dead.sort_by_key(|s| s.created_at);
        dead
    }

    pub fn forget(&self, id: SessionId) {
        self.sessions.write().remove(&id);
        self.canos.lock().remove(&id);
        self.pane_tokens.lock().remove(&id);
        self.spawned_at.lock().remove(&id);
        self.turns.forget(id);
        let _ = self.store.remove_session(id);
    }
}

/// A época de quem sobe no id de `previous`: a mesma, salvo se ela tinha
/// encerrado — subir de novo uma sessão encerrada (o "Abrir" de uma de host
/// desanexada, retomar um agente) é uma reabertura, e só ela muda a época.
fn reopened_epoch(previous: Option<&Session>) -> u32 {
    match previous {
        Some(s)
            if matches!(
                s.status,
                SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
            ) =>
        {
            s.epoch + 1
        }
        Some(s) => s.epoch,
        None => 0,
    }
}

/// O que fazer com as sessões que não sobreviveram ao fechamento do app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartupMode {
    /// Recria o shell no mesmo cwd e devolve a tab. É o que um terminal faz.
    #[default]
    Resume,
    /// Mantém o layout, sem processo: a tab abre morta até o usuário interagir.
    KeepLayout,
    /// Janela nova, do zero.
    Fresh,
}

pub const STARTUP_PREF_KEY: &str = "pref.startup";

impl SessionKind {
    pub fn forgettable_on_fresh(&self) -> bool {
        !self.stays_on_host()
    }

    /// O processo segue no host quando a aba sai deste TYBA: a SSH (o tmux
    /// de lá) e a do daemon de um host (R2). O "Encerrar todas as sessões"
    /// não as toca (decisão 7) e o boot não as esquece.
    pub fn stays_on_host(&self) -> bool {
        matches!(self, SessionKind::Ssh { .. } | SessionKind::Remote { .. })
    }
}

impl StartupMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("keep_layout") => StartupMode::KeepLayout,
            Some("fresh") => StartupMode::Fresh,
            _ => StartupMode::Resume,
        }
    }
}

const MODEL_MAX_CHARS: usize = 128;

/// O `model` do payload vira texto na tela: aparado, sem controle e curto. Um
/// slug real (`gpt-5.5-codex`, `claude-opus-4-1`) passa; lixo some.
fn plausible_model(model: &str) -> Option<&str> {
    let model = model.trim();
    (!model.is_empty()
        && model.chars().count() <= MODEL_MAX_CHARS
        && !model.chars().any(char::is_control))
    .then_some(model)
}

/// Grava o par (conversa, pasta) em `s`. Devolve se algo mudou — ver
/// [`SessionManager::set_agent_conversation_id`].
fn pair_conversation(s: &mut Session, conversation: &str, cwd: Option<&Path>) -> bool {
    if s.agent_conversation_id.as_deref() != Some(conversation) {
        s.agent_conversation_id = Some(conversation.to_string());
        s.agent_conversation_cwd = cwd.map(Path::to_path_buf);
        return true;
    }
    match cwd {
        Some(dir) if s.agent_conversation_cwd.as_deref() != Some(dir) => {
            s.agent_conversation_cwd = Some(dir.to_path_buf());
            true
        }
        _ => false,
    }
}

/// A regra de [`SessionManager::shell_resume_target`], separada para teste.
fn shell_resume_target_of(s: &Session) -> Result<(String, Option<PathBuf>), String> {
    let refused = |code: &str| crate::error::AppError::new(code).json();
    if !matches!(s.kind, SessionKind::Shell) {
        return Err(refused("session.resume_shell_only"));
    }
    if !s.shell_resume_offer {
        return Err(refused("session.resume_none"));
    }
    if matches!(
        s.status,
        SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
    ) {
        return Err(refused("session.resume_ended"));
    }
    s.agent_conversation_id
        .clone()
        .filter(|c| crate::agent::conversation::is_plausible(c))
        .map(|c| (c, s.agent_conversation_cwd.clone()))
        .ok_or_else(|| refused("session.resume_none"))
}

pub(crate) fn emit_status(app: &AppHandle, session: &Session) {
    // O `tyba events` vê a mesma cópia que a tela, na mesma ordem.
    crate::cli::events::hub().session_changed(session);
    let _ = app.emit(&format!("session://status/{}", session.id), session.clone());
}

/// O shell esconde o `PS1` (modo prompt) onde a linha de digitar do TYBA o
/// substitui: na grade e no nó Terminal do Orbit, que mostra o mesmo painel
/// (único `SessionOwner::Orbit` que passa por `create_shell_session_as`; o
/// nó Processo é `bash -lc` sem o rc do TYBA e nunca entra em modo prompt).
/// Os dois seguem a preferência do dono.
fn wants_prompt_mode(integration: bool, pref: bool) -> bool {
    integration && pref
}

/// Quem sabe se o shell que subiu fala o protocolo do TYBA é quem montou o
/// comando — no shell local isso já acontecia, e na SSH Session integrada é
/// aqui.
///
/// Armadilha do reatar: `capture-pane` devolve só o TEXTO do pane. Os `133`/
/// `633` que o shell remoto emitiu foram consumidos pelo tmux e não voltam, e
/// a tela do PTY renasce com `prompt_mode` e `hook_expected` em `false`. Sem
/// esta marca, o front não distingue "shell que ainda não reportou" de "shell
/// que jamais vai reportar", e a linha de comando do TYBA só reapareceria
/// depois do próximo prompt — ou seja, depois de um Enter.
fn mark_hook_expected(pty_pool: &SharedPtyPool, id: SessionId, plan: &crate::ssh::IntegrationPlan) {
    pty_pool.set_hook_expected(id, plan.integration.is_integrated());
}

/// O par da marca acima para quem REATA: repõe o modo prompt que o shell remoto
/// já reportou uma vez e cujo `633;P` ficou guardado no tmux.
///
/// Sem isto o reatar redesenhava o texto do pane com a tela em modo clássico:
/// blocos e título só voltariam depois do próximo prompt de verdade — um Enter
/// que o dono não pediu.
///
/// Duas coisas que esta função de propósito NÃO faz:
///
/// - **Nunca escreve `false`.** "Não repor" e "o shell disse que não está em
///   modo prompt" são afirmações diferentes, e só o shell pode fazer a segunda.
/// - **Não vale para sessão nova.** Ali nada foi reportado ainda, e antecipar
///   seria o core afirmando pelo shell remoto o que ele ainda não disse.
///
/// Chamada no login concluído, e não no spawn: até o marco de login o terminal
/// ainda pode estar pedindo senha ou a confirmação da chave do host, e com o
/// modo prompt ligado o teclado pertence à linha do TYBA — o dono digitaria a
/// senha numa caixa que a segura em vez de no prompt do `ssh`.
///
/// O evento sai junto porque o webview pergunta o modo prompt uma vez, quando a
/// sessão entra na lista, e depois só escuta: no arranque essa pergunta chega
/// antes do login. É o MESMO evento que o `633;P` emite, para o front não ter
/// dois caminhos para o mesmo estado.
fn restore_integrated_prompt_mode<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    pty_pool: &SharedPtyPool,
    id: SessionId,
    plan: &crate::ssh::IntegrationPlan,
    prompt_mode_pref: bool,
) {
    if !plan.integration.is_integrated() || !prompt_mode_pref {
        return;
    }
    pty_pool.set_prompt_mode(id, true);
    let _ = app.emit(
        &format!("session://prompt-mode/{id}"),
        crate::pty::SessionPromptModePayload { prompt_mode: true },
    );
}

pub fn expand_home(path: &Path) -> PathBuf {
    let Ok(home) = std::env::var("HOME") else {
        return path.to_path_buf();
    };
    let raw = path.to_string_lossy();
    if raw == "~" {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

/// A pasta que entra nas recentes quando uma sessão `kind` abre em
/// `requested`, ou `None` quando não entra: sessão remota (SSH, container),
/// sem pasta pedida, pasta que não existe (o spawn cairia no home), o próprio
/// home e a raiz.
pub fn recent_folder_candidate(
    kind: &SessionKind,
    requested: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if !matches!(kind, SessionKind::Shell | SessionKind::Agent { .. }) {
        return None;
    }
    let expanded = expand_home(requested?);
    if !expanded.is_dir() {
        return None;
    }
    let folder = strip_verbatim_prefix(&crate::repo::canonicalize_or(&expanded));
    // A raiz não tem pai.
    folder.parent()?;
    if let Some(home) = home {
        if folder == strip_verbatim_prefix(&crate::repo::canonicalize_or(home)) {
            return None;
        }
    }
    Some(folder)
}

/// O `is_dir()` daqui é o que faz uma pasta que sumiu virar `$HOME` em vez de
/// erro de spawn — inclusive no reopen do arranque, onde é o único stat que
/// sobra para a política [`cwd::ReopenPolicy::Unchecked`]. É também onde o
/// diálogo do TCC realmente aparece quando o caminho está sob Desktop/Documents/
/// Downloads: `cwd::reopen_policy` classifica sem tocar no disco, mas quem
/// reabre passa por aqui. Tirar o stat não livra do diálogo — o `chdir` do
/// shell entra na mesma pasta em seguida — e troca "tab no home" por "tab
/// nenhuma".
pub fn resolve_cwd(requested: Option<&Path>) -> PathBuf {
    let home = || {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/"))
    };
    match requested {
        Some(path) => {
            let expanded = expand_home(path);
            if expanded.is_dir() {
                expanded
            } else {
                home()
            }
        }
        None => home(),
    }
}

/// Diretório com os arquivos de shell integration do zsh (ZDOTDIR).
/// Escrito uma vez em temp. Os arquivos sourceiam a config do usuário
/// (via TYBA_USER_ZDOTDIR) e adicionam os hooks OSC 133/633 — padrão
/// consolidado (VS Code/iTerm2): mexe só no ambiente da sessão, nunca
/// nos dotfiles do usuário; se algo falhar, o shell do usuário segue.
fn zsh_integration_dir() -> Option<&'static Path> {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    cached_integration_path(&DIR, write_zsh_integration, "zsh")
}

fn cached_integration_path(
    cell: &'static OnceLock<PathBuf>,
    build: fn() -> std::io::Result<PathBuf>,
    shell: &str,
) -> Option<&'static Path> {
    if let Some(path) = cell.get() {
        return Some(path.as_path());
    }
    match build() {
        Ok(path) => {
            let _ = cell.set(path);
            cell.get().map(PathBuf::as_path)
        }
        Err(err) => {
            eprintln!("tyba: shell integration ({shell}) indisponível: {err}");
            None
        }
    }
}

/// `tyba-…` no app instalado, `tyba-dev-…` no build de dev: os dois rodam ao
/// mesmo tempo e cada um grava a sua versão dos scripts.
fn integration_dir_name(name: &str) -> String {
    format!("{}-{name}-{}", crate::profile::CHANNEL_TAG, current_uid())
}

pub(crate) fn integration_dir(name: &str) -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(integration_dir_name(name));
    create_private_dir(&dir)?;
    verify_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) use tyba_ptyd::private_dir::{create_private_dir, verify_private_dir};

pub(crate) fn write_private(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    write_private_bytes(dir, name, contents.as_bytes())
}

pub(crate) fn write_private_bytes(dir: &Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Um tmp por escrita (pid + contador): dois spawns no mesmo processo
    // escrevendo o mesmo arquivo não apagam nem renomeiam o tmp um do outro.
    // Sobra de um processo morto com o mesmo pid só pula para o próximo nome.
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let (tmp, mut file) = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        match opts.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let written = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, dir.join(name))
}

pub(crate) fn zsh_chain(file: &str) -> String {
    format!(
        "__tyba_self_zdotdir=\"$ZDOTDIR\"\n\
         if [[ -f \"$TYBA_USER_ZDOTDIR/{file}\" ]]; then\n  \
         ZDOTDIR=\"$TYBA_USER_ZDOTDIR\"\n  \
         source \"$TYBA_USER_ZDOTDIR/{file}\"\n  \
         ZDOTDIR=\"$__tyba_self_zdotdir\"\nfi\n"
    )
}

/// Frameworks de prompt que repintam de forma **assíncrona** desfazem o `PS1`
/// vazio que o nosso `precmd` acabou de aplicar: eles recalculam em background e
/// chamam `zle reset-prompt` depois, com o prompt deles de volta.
///
/// Verificado em pty real (2026-07-31) com Spaceship: sem esta variável o bloco
/// completo do prompt reaparece logo após o `633;P`; com ela, a saída termina
/// limpa no `133;B`. As variáveis vão no env do processo, não no rc, porque o
/// framework as lê no carregamento — antes de qualquer hook nosso rodar.
///
/// starship é síncrono e não precisa de nada. p10k ainda não foi verificado.
const PROMPT_FRAMEWORK_SYNC: &[(&str, &str)] = &[("SPACESHIP_PROMPT_ASYNC", "false")];

pub(crate) const TYBA_ZSH_RC: &str = include_str!("tyba-zsh-rc.sh");

fn write_zsh_integration() -> std::io::Result<PathBuf> {
    let dir = integration_dir("zsh")?;
    write_zsh_integration_in(&dir)?;
    Ok(dir)
}

/// Os arquivos do ZDOTDIR do TYBA em `dir` (o teste do rc usa uma pasta sua).
pub(crate) fn write_zsh_integration_in(dir: &Path) -> std::io::Result<()> {
    let dir = dir.to_path_buf();
    write_private(&dir, ".zshenv", &zsh_chain(".zshenv"))?;
    write_private(&dir, ".zprofile", &zsh_chain(".zprofile"))?;
    write_private(&dir, ".zlogin", &zsh_chain(".zlogin"))?;

    let hooks = format!("\n{TYBA_ZSH_RC}\nZDOTDIR=\"$TYBA_USER_ZDOTDIR\"\n");
    write_private(&dir, ".zshrc", &format!("{}{}", zsh_chain(".zshrc"), hooks))?;

    Ok(())
}

/// Arquivo rc de shell integration do bash. Lançado via `bash --rcfile <arquivo>`
/// (sem `-l`, que ignora `--rcfile`). O script reproduz a cadeia de init do
/// usuário e instala os hooks OSC 133/633/7. Verificado em bash 3.2.57 (macOS)
/// e 5.2 (Linux). Ver [[shell-integration]] no cofre.
fn bash_integration_file() -> Option<&'static Path> {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    cached_integration_path(&FILE, write_bash_integration, "bash")
}

pub(crate) const TYBA_BASH_RC: &str = include_str!("tyba-bash-rc.sh");
const TYBA_BASH_RC_NAME: &str = "tyba-bash-rc.sh";

fn write_bash_integration() -> std::io::Result<PathBuf> {
    let dir = integration_dir("bash")?;
    write_private(&dir, TYBA_BASH_RC_NAME, TYBA_BASH_RC)?;
    Ok(dir.join(TYBA_BASH_RC_NAME))
}

// Só Unix: o wrapper é um script sh e só `write_agent_wrapper` (cfg(unix)) o usa.
#[cfg(unix)]
pub(crate) const TYBA_CLAUDE_WRAPPER: &str = include_str!("tyba-claude-wrapper.sh");
/// O wrapper `codex` do pane: vai para `tyba _codex` (ver `agent::codex_shim`).
#[cfg(unix)]
pub(crate) const TYBA_CODEX_WRAPPER: &str = include_str!("tyba-codex-wrapper.sh");
/// O `tyba` do pane: repassa para `tyba _cli` (ver [`crate::cli`]).
#[cfg(unix)]
pub(crate) const TYBA_CLI_WRAPPER: &str = include_str!("tyba-cli-wrapper.sh");

/// Diretório com o wrapper `claude` do TYBA (M6-A do claude-monitor), que o
/// rc põe na frente do PATH do pane. Privado (0700, do usuário, verificado
/// por `integration_dir`): ninguém mais pode trocar o que o pane executa
/// quando alguém roda `claude`.
#[cfg(unix)]
fn agent_wrapper_dir() -> Option<&'static Path> {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    cached_integration_path(&DIR, write_agent_wrapper, "wrapper do claude")
}

/// A pasta de hooks git do TYBA (`core.hooksPath` de toda sessão de agente):
/// o `pre-push` que recusa main/master e os de passagem para os do usuário.
/// Ver [`crate::agent::git_hooks`].
///
/// Mora na pasta de dados do app (a do `tyba.db`, separada entre dev e
/// produção pelo identificador do perfil), não no temporário. Conferida a
/// CADA sessão de agente e regravada se sumiu, foi mexida ou é de outra
/// versão (só leitura depois de gravada). Sem conseguir, devolve o motivo: a
/// sessão sobe sem o hook, e quem chama avisa o dono.
pub(crate) fn ensure_git_hooks() -> Result<PathBuf, String> {
    // No Windows o app aberto pela GUI pode não ter `HOME`.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let dir = git_hooks_dir_in(std::env::var_os("TYBA_DATA_DIR"), home.as_deref())
        .ok_or("sem pasta de dados do TYBA (HOME)")?;
    crate::agent::git_hooks::ensure_hooks(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// `<dados do TYBA>/git-hooks`: `TYBA_DATA_DIR`, ou a pasta de dados do app
/// por perfil.
fn git_hooks_dir_in(
    data_dir_env: Option<std::ffi::OsString>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let root = data_dir_env
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(crate::lsp::data_dir))?;
    Some(root.join("git-hooks"))
}

/// A pasta do wrapper `claude` que o agente aberto pelo TYBA põe na frente do
/// PATH (guarda-corpo do claude aninhado). Fora do unix não há wrapper.
pub(crate) fn nested_guard_wrapper() -> Option<&'static Path> {
    #[cfg(unix)]
    {
        agent_wrapper_dir()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
fn write_agent_wrapper() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let dir = integration_dir("bin")?;
    write_private(&dir, "claude", TYBA_CLAUDE_WRAPPER)?;
    std::fs::set_permissions(dir.join("claude"), std::fs::Permissions::from_mode(0o700))?;
    write_private(&dir, "codex", TYBA_CODEX_WRAPPER)?;
    std::fs::set_permissions(dir.join("codex"), std::fs::Permissions::from_mode(0o700))?;
    write_private(&dir, "tyba", TYBA_CLI_WRAPPER)?;
    std::fs::set_permissions(dir.join("tyba"), std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn current_uid() -> String {
    #[cfg(unix)]
    {
        unsafe { libc::getuid() }.to_string()
    }
    #[cfg(not(unix))]
    {
        "user".to_string()
    }
}

pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        windows_default_shell()
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
    }
}

/// PowerShell é o default esperado no Windows moderno (o Windows Terminal também
/// abre nele). O código antigo lia `COMSPEC` — que aponta SEMPRE para `cmd.exe` —,
/// então o fallback para PowerShell era código morto e a sessão caía sempre no cmd.
/// Ordem: PowerShell 7 (`pwsh`, se instalado) → Windows PowerShell 5.1 (sempre
/// presente) → `cmd.exe` (último recurso, via COMSPEC).
#[cfg(windows)]
fn windows_default_shell() -> String {
    if let Some(pwsh) = find_on_path("pwsh.exe") {
        return pwsh.to_string_lossy().into_owned();
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        let ps5 =
            std::path::Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if ps5.is_file() {
            return ps5.to_string_lossy().into_owned();
        }
    }
    std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
}

fn shell_label(shell: &str) -> String {
    std::path::Path::new(shell)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| shell.to_string())
}

/// Um shell que o usuário pode escolher ao abrir uma sessão. `id` é estável e
/// reversível por [`resolve_shell`]; `program`/`args` acompanham só para o
/// picker exibir/depurar — quem spawna é sempre o core, a partir do `id`.
#[derive(Debug, Clone, Serialize)]
pub struct ShellOption {
    pub id: String,
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
}

/// Programa + args já resolvidos a partir de um `id` de shell.
pub struct ResolvedShell {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub label: String,
}

/// Shells disponíveis nesta máquina, na ordem que o picker mostra.
#[cfg(windows)]
pub fn available_shells() -> Vec<ShellOption> {
    let mut out = Vec::new();
    if let Some(pwsh) = find_on_path("pwsh.exe") {
        out.push(ShellOption {
            id: "pwsh".into(),
            label: "PowerShell 7".into(),
            program: pwsh.to_string_lossy().into_owned(),
            args: Vec::new(),
        });
    }
    if let Some(ps) = windows_powershell() {
        out.push(ShellOption {
            id: "powershell".into(),
            label: "Windows PowerShell".into(),
            program: ps.to_string_lossy().into_owned(),
            args: Vec::new(),
        });
    }
    let cmd = windows_cmd();
    out.push(ShellOption {
        id: "cmd".into(),
        label: "Prompt de Comando".into(),
        program: cmd.to_string_lossy().into_owned(),
        args: Vec::new(),
    });
    for distro in wsl_distros() {
        out.push(ShellOption {
            id: format!("wsl:{distro}"),
            label: format!("WSL: {distro}"),
            program: "wsl.exe".into(),
            args: vec!["-d".into(), distro],
        });
    }
    out
}

#[cfg(not(windows))]
pub fn available_shells() -> Vec<ShellOption> {
    let program = default_shell();
    let label = shell_label(&program);
    vec![ShellOption {
        id: "default".into(),
        label,
        program,
        args: Vec::new(),
    }]
}

/// Reconstrói o programa a spawnar a partir de um `id` do picker. Devolve `None`
/// se o `id` não corresponde a nada disponível — a sessão então cai no
/// [`default_shell`] (fail-safe, nunca spawna algo arbitrário).
#[cfg(windows)]
pub fn resolve_shell(id: &str) -> Option<ResolvedShell> {
    if let Some(distro) = id.strip_prefix("wsl:") {
        if distro.is_empty() {
            return None;
        }
        return Some(ResolvedShell {
            program: PathBuf::from("wsl.exe"),
            args: vec!["-d".into(), distro.to_string()],
            label: format!("WSL: {distro}"),
        });
    }
    match id {
        "pwsh" => find_on_path("pwsh.exe").map(|program| ResolvedShell {
            program,
            args: Vec::new(),
            label: "PowerShell 7".into(),
        }),
        "powershell" => windows_powershell().map(|program| ResolvedShell {
            program,
            args: Vec::new(),
            label: "Windows PowerShell".into(),
        }),
        "cmd" => Some(ResolvedShell {
            program: windows_cmd(),
            args: Vec::new(),
            label: "Prompt de Comando".into(),
        }),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn resolve_shell(id: &str) -> Option<ResolvedShell> {
    if id != "default" {
        return None;
    }
    let program = default_shell();
    let label = shell_label(&program);
    Some(ResolvedShell {
        program: PathBuf::from(program),
        args: Vec::new(),
        label,
    })
}

#[cfg(windows)]
fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

#[cfg(windows)]
fn windows_powershell() -> Option<PathBuf> {
    let p = system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    p.is_file().then_some(p)
}

#[cfg(windows)]
fn windows_cmd() -> PathBuf {
    std::env::var_os("COMSPEC")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| system_root().join(r"System32\cmd.exe"))
}

#[cfg(windows)]
fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

/// Distros WSL instaladas, via `wsl.exe -l -q`. Sem WSL (ou erro), lista vazia.
#[cfg(windows)]
fn wsl_distros() -> Vec<String> {
    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args(["-l", "-q"]);
    crate::repo::no_console_window(&mut cmd);
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    decode_wsl_list(&out.stdout)
}

/// `wsl.exe -l -q` emite UTF-16LE (com BOM, CR e às vezes NUL). Decodifica e
/// limpa em nomes de distro. Parser frágil → tem teste.
#[cfg(windows)]
fn decode_wsl_list(bytes: &[u8]) -> Vec<String> {
    // `as_chunks::<2>()` e não `chunks_exact(2)`: o `chunks_exact_to_as_chunks`
    // do clippy 1.98 recusa o segundo. O `.0` são os pares completos e o `.1` é
    // o byte ímpar que sobra — mesmo descarte que o `chunks_exact` fazia.
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
        .lines()
        .map(|line| line.trim().trim_matches('\u{feff}').trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Remove o prefixo verbatim do Windows (`\\?\`, `\\?\UNC\`) de um caminho para
/// exibição. Caminhos canonicalizados no Windows vêm com esse prefixo: feio na
/// UI e desnecessário fora de chamadas de FS. No-op em qualquer outro caminho.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

pub type SharedSessionManager = Arc<SessionManager>;

#[cfg(test)]
mod prompt_mode_tests {
    use super::wants_prompt_mode;

    /// Grade e nó Terminal do Orbit seguem a mesma regra: a preferência, e só
    /// com a integração (sem o hook o `PS1` não sai da tela).
    #[test]
    fn prompt_mode_follows_the_pref_with_integration() {
        assert!(wants_prompt_mode(true, true));
        assert!(!wants_prompt_mode(false, true));
        assert!(!wants_prompt_mode(true, false));
        assert!(!wants_prompt_mode(false, false));
    }
}

#[cfg(test)]
mod hook_zsh_tests {
    use super::TYBA_ZSH_RC;

    /// Roda o hook num zsh de verdade e devolve o que ele escreveu no terminal.
    ///
    /// `-i -c '__tyba_precmd'` porque o hook só fala no prompt: `-i` carrega o
    /// `.zshrc` do `ZDOTDIR`, e chamar o precmd à mão dispensa fingir um TTY.
    fn run_precmd(zshrc_prefix: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".zshrc"),
            format!("{zshrc_prefix}\n{TYBA_ZSH_RC}\n"),
        )
        .unwrap();
        let out = std::process::Command::new("zsh")
            .args(["-i", "-c", "__tyba_precmd"])
            .env("ZDOTDIR", dir.path())
            // A home também é a do teste: nada do dono entra por `~`.
            .env("HOME", dir.path())
            .output()
            .expect("zsh");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Só roda onde o zsh é garantido, o macOS. A matriz de Rust do PR é
    /// ubuntu + windows, então quem roda estes testes antes do merge é o gate
    /// local no Mac (`.claude/gate.sh`), não o CI.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn the_hook_reports_the_alias_name_and_never_its_body() {
        // O corpo do alias é onde mora o token de deploy — é o caso comum, não o
        // exótico. Ele não serve para completar um nome, e transportá-lo poria
        // secret numa sequência OSC que passa pela captura do PTY e pelo
        // scrollback persistido (princípio #10).
        let out = run_precmd("alias deploy='TOKEN=sk-live-NAO-PODE-VAZAR ./deploy.sh'");

        assert!(
            out.contains("tyba-commands="),
            "o hook não reportou comando nenhum: {out:?}"
        );
        assert!(
            out.contains("alias:deploy"),
            "o nome do alias não chegou: {out:?}"
        );
        assert!(
            !out.contains("sk-live-NAO-PODE-VAZAR"),
            "O CORPO DO ALIAS ATRAVESSOU O PTY: {out:?}"
        );
    }

    /// O `$PATH` que chega é o EFETIVO, não o que o core passou no spawn.
    ///
    /// `nvm`, `asdf` e `direnv` reescrevem o `PATH` dentro do rc — depois do
    /// spawn — e são justamente os shims que importam para completar o primeiro
    /// token. Sem este teste, passar a reportar `$PATH` do env do processo
    /// passaria despercebido: a lista continuaria funcionando, só que sem os
    /// binários que o usuário instalou por versionador.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn the_reported_path_is_the_one_the_rc_left_behind() {
        let out = run_precmd("export PATH=\"/opt/shim-de-teste:$PATH\"");

        let reportado = out
            .split("]633;P;tyba-path=")
            .nth(1)
            .and_then(|rest| rest.split('\u{7}').next())
            .unwrap_or("");
        assert!(
            reportado.contains("/opt/shim-de-teste"),
            "o shim que o rc adicionou nao chegou: {reportado:?}"
        );
    }

    /// Cada lote cabe na sequência que o parser aceita.
    ///
    /// Este teste existe porque os dois lados moram em arquivos diferentes: o
    /// teto está no `OscParser` (Rust) e o corte está no hook (zsh). Sem ele,
    /// baixar `MAX_OSC_LEN` ou subir `__tyba_batch_max` passa verde e a lista de
    /// comandos simplesmente encolhe em silêncio — porque lote descartado não
    /// avisa ninguém.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn no_batch_is_bigger_than_the_parser_accepts() {
        // A fixture precisa ser GRANDE, e isso não é exagero de cenário: com o
        // zsh pelado são ~106 nomes (1,5 KB) e o teto de 8 KB nunca chega perto
        // — o teste passaria mesmo com o corte desligado, medindo a fixture em
        // vez do hook. Conferido: com `__tyba_batch_max` em 99999 e a fixture
        // pequena, ele continuava verde.
        //
        // 800 funções de nome longo dão ~22 KB, quase 3× o teto. Uma máquina
        // real com oh-my-zsh está nessa ordem de grandeza (1302 funções medidas
        // em 26/08/2026), então isto reproduz o caso comum, não o extremo.
        let out = run_precmd(
            "for i in {1..800}; do eval \"funcao_de_teste_com_nome_longo_$i() { : ; }\"; done",
        );
        let batches: Vec<&str> = out
            .split("]633;P;tyba-commands=")
            .skip(1)
            .filter_map(|rest| rest.split('\u{7}').next())
            .collect();

        assert!(!batches.is_empty(), "nenhum lote foi emitido: {out:?}");
        for batch in &batches {
            assert!(
                batch.len() < crate::status::MAX_OSC_LEN,
                "lote de {} bytes não cabe no teto de {}",
                batch.len(),
                crate::status::MAX_OSC_LEN
            );
        }
    }

    /// Um Spaceship mínimo e sintético, com a forma do de verdade: o precmd
    /// calcula as seções da ordem para um cache, e o `PS1` só lê o cache.
    /// Cada seção calculada vira uma linha em `$SECTIONS_LOG` (`>>|` por causa do
    /// noclobber).
    const FAKE_SPACESHIP: &str = r#"
SPACESHIP_PROMPT_ORDER=(dir 'com espaco' '' git)
SPACESHIP_RPROMPT_ORDER=(hora)
typeset -g fake_cache=
spaceship::core::start() {
  local s
  fake_cache=
  for s in "${SPACESHIP_PROMPT_ORDER[@]}" "${SPACESHIP_RPROMPT_ORDER[@]}"; do
    print -r -- "secao:$s" >>| "$SECTIONS_LOG"
    fake_cache="$fake_cache<$s>"
  done
}
prompt_spaceship_precmd() {
  typeset -g fake_status="$? $pipestatus[*]"
  spaceship::core::start
  PROMPT='$fake_cache'; RPROMPT=
}
setopt prompt_subst
autoload -Uz add-zsh-hook
add-zsh-hook precmd prompt_spaceship_precmd
"#;

    /// Mostra as duas ordens, elemento a elemento.
    const SHOW_ORDER: &str =
        "printf 'L[%s]' \"${SPACESHIP_PROMPT_ORDER[@]}\"; printf 'R[%s]' \"${SPACESHIP_RPROMPT_ORDER[@]}\"; echo\n";
    const WHOLE_ORDER: &str = "L[dir]L[com espaco]L[]L[git]R[hora]";
    const WHOLE_CACHE: &str = "<dir><com espaco><><git><hora>";

    /// Um precmd do usuário que falha sempre, entre o do Spaceship e o do TYBA,
    /// e por isso interrompe a fila: o `__tyba_precmd` nunca roda.
    const BROKEN_PRECMD: &str =
        "quebrado() { : \"${nao_existe?parametro ausente}\"; }\nadd-zsh-hook precmd quebrado\n";

    /// Digita `lines` num zsh interativo de verdade: um prompt, com todos os
    /// precmd, antes de cada linha. Devolve stdout, stderr e as seções rodadas.
    fn type_lines(rc_before: &str, mode: &str, lines: &str) -> (String, String, usize) {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("secoes.log");
        std::fs::write(
            dir.path().join(".zshrc"),
            format!("{rc_before}\n{TYBA_ZSH_RC}\n"),
        )
        .unwrap();
        let mut child = std::process::Command::new("zsh")
            .args(["-d", "-i"])
            .env("ZDOTDIR", dir.path())
            .env("HOME", dir.path())
            .env("SECTIONS_LOG", &log)
            .env("TYBA_PROMPT_MODE", mode)
            .env_remove("TYBA_BIN")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("zsh");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(lines.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .count(),
        )
    }

    /// Um zsh interativo num pty, no modo prompt: só com zle de verdade os
    /// widgets de `zle-line-init` rodam.
    struct ZshPty {
        dir: tempfile::TempDir,
        child: Box<dyn portable_pty::Child + Send + Sync>,
        writer: Box<dyn std::io::Write + Send>,
        output: std::sync::mpsc::Receiver<Vec<u8>>,
        _master: Box<dyn portable_pty::MasterPty + Send>,
    }

    impl ZshPty {
        fn spawn(rc_before: &str) -> Self {
            use portable_pty::{native_pty_system, CommandBuilder, PtySize};
            use std::io::Read;

            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join(".zshrc"),
                format!("{rc_before}\n{TYBA_ZSH_RC}\n"),
            )
            .unwrap();
            let pair = native_pty_system()
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = CommandBuilder::new("zsh");
            cmd.args(["-d", "-i"]);
            cmd.cwd(dir.path());
            cmd.env("TERM", "xterm-256color");
            cmd.env("ZDOTDIR", dir.path());
            cmd.env("HOME", dir.path());
            cmd.env("SECTIONS_LOG", dir.path().join("secoes.log"));
            cmd.env("TYBA_PROMPT_MODE", "1");
            cmd.env_remove("TYBA_BIN");
            let child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let (tx, output) = std::sync::mpsc::channel::<Vec<u8>>();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = reader.read(&mut buf) {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
            Self {
                dir,
                child,
                writer: pair.master.take_writer().unwrap(),
                output,
                _master: pair.master,
            }
        }

        fn send(&mut self, keys: &str) {
            self.writer.write_all(keys.as_bytes()).unwrap();
        }

        /// O que saiu até `needle` aparecer, ou até o prazo.
        fn read_until(&self, needle: &str) -> String {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut seen = Vec::new();
            loop {
                let text = String::from_utf8_lossy(&seen).into_owned();
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if text.contains(needle) || left.is_zero() {
                    return text;
                }
                if let Ok(chunk) = self.output.recv_timeout(left) {
                    seen.extend(chunk);
                }
            }
        }
    }

    impl Drop for ZshPty {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Imprime os widgets pendurados no `zle-line-init`.
    const SHOW_LINE_INIT: &str = "zstyle -a zle-line-init widgets w; print -r -- \"INIT=[$w]\"\n";

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn prompt_mode_runs_no_spaceship_section() {
        let lines = format!("true\n(exit 7)\n{SHOW_ORDER}");

        let (out, err, sections) = type_lines(FAKE_SPACESHIP, "1", &lines);
        assert_eq!(sections, 0, "{out:?}");
        assert!(
            out.contains(WHOLE_ORDER),
            "a ordem do usuário sumiu: {out:?}"
        );
        // O status do comando segue intacto.
        assert!(out.contains("]133;D;7\u{7}"), "{out:?}");
        assert!(!err.contains("__tyba"), "{err:?}");

        // Fora do modo, o Spaceship roda inteiro: a fixture mede mesmo.
        let (out, _, sections) = type_lines(FAKE_SPACESHIP, "0", &lines);
        assert!(sections >= 15, "{sections}: {out:?}");
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn leaving_prompt_mode_brings_the_whole_spaceship_back() {
        let lines = format!(
            "true\n__tyba_prompt_toggle; print -r -- \"PS1=$PROMPT CACHE=$fake_cache\"; \
             {SHOW_ORDER}true\n__tyba_prompt_toggle\ntrue\n"
        );
        let (out, err, sections) = type_lines(FAKE_SPACESHIP, "1", &lines);

        // Já na saída, antes do precmd seguinte.
        assert!(
            out.contains("PS1=$fake_cache CACHE=<dir><com espaco><><git><hora>"),
            "{out:?}"
        );
        assert!(out.contains(WHOLE_ORDER), "{out:?}");
        // 5 seções na saída e 5 em cada um dos 2 prompts fora do modo; de volta
        // ao modo, nenhuma.
        assert_eq!(sections, 15, "{out:?}");
        assert!(!err.contains("__tyba"), "{err:?}");
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn without_spaceship_the_hook_leaves_nothing_behind() {
        let (out, err, _) = type_lines(
            "",
            "1",
            "true\n__tyba_prompt_toggle\ntrue\n\
             print -r -- \"VARS=[${(k)parameters[(I)*(SPACESHIP_*ORDER|spaceship)*]}]\"\n\
             print -r -- \"HOOKS=[$precmd_functions]\"\n",
        );
        assert!(out.contains("VARS=[]"), "{out:?}");
        assert!(out.contains("HOOKS=[__tyba_precmd"), "{out:?}");
        assert!(!err.contains("__tyba"), "{err:?}");

        // O reparo só entra na lista do line-init quando há Spaceship.
        let (out, _, _) = type_lines("", "1", SHOW_LINE_INIT);
        assert!(out.contains("INIT=[1:__tyba_keymap]"), "{out:?}");
        let (out, _, _) = type_lines(FAKE_SPACESHIP, "1", SHOW_LINE_INIT);
        assert!(
            out.contains("INIT=[1:__tyba_keymap 2:__tyba_spaceship_repair]"),
            "{out:?}"
        );
    }

    /// Num zsh sem `functions -c` (antes do 5.8) o Spaceship fica como é, sem
    /// aviso: roda as seções no modo, e a saída devolve o prompt dele.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn without_functions_c_the_spaceship_is_left_alone() {
        // O que um zsh 5.7 responde à opção que não conhece.
        let rc = format!(
            "{FAKE_SPACESHIP}\n\
             builtin() {{\n\
               if [[ $1 == functions && $2 == -c ]]; then\n\
                 print -u2 'functions: bad option: -c'; return 1\n\
               fi\n\
               \"$@\"\n\
             }}"
        );
        let (out, err, sections) = type_lines(
            &rc,
            "1",
            "print -r -- \"COPIA=${+functions[__tyba_spaceship_start]} \
             EMBRULHO=${functions[spaceship::core::start][(I)__tyba]} PS1=[${(V)PROMPT}]\"\n\
             __tyba_prompt_toggle; print -r -- \"SAIU=$PROMPT $fake_cache\"\n",
        );
        assert!(
            out.contains("COPIA=0 EMBRULHO=0 PS1=[%{^[]133;B^G%}]"),
            "{out:?}"
        );
        assert!(
            out.contains(&format!("SAIU=$fake_cache {WHOLE_CACHE}")),
            "{out:?}"
        );
        // 5 por prompt, nos 3 prompts; nenhuma a mais na saída do modo.
        assert_eq!(sections, 15, "{out:?}");
        for noise in ["functions", "__tyba", ".zshrc:"] {
            assert!(!err.contains(noise), "{err:?}");
        }
    }

    /// Sem o arquivo do `add-zle-hook-widget` no `fpath`, o `autoload` passa e só
    /// a chamada falha: nada disso pode ir para a tela.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn without_add_zle_hook_widget_nothing_is_printed() {
        let rc = format!("{FAKE_SPACESHIP}\nfpath=()");
        let (out, err, sections) = type_lines(
            &rc,
            "1",
            "(exit 7)\nprint -r -- \"SEGUE ${widgets[__tyba_kill_line]}\"\n",
        );
        assert!(out.contains("]133;D;7\u{7}"), "{out:?}");
        // O que vem depois do bloco no rc também foi instalado.
        assert!(out.contains("SEGUE user:__tyba_kill_line"), "{out:?}");
        assert_eq!(sections, 0, "{out:?}");
        for noise in ["add-zle-hook-widget", "__tyba", ".zshrc:"] {
            assert!(!err.contains(noise), "{err:?}");
        }
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn the_users_line_init_still_runs_once_per_line() {
        let mut zsh = ZshPty::spawn(&format!(
            "{FAKE_SPACESHIP}\n\
             zle-line-init() {{ print -r -- linha >> \"$HOME/init.log\"; }}\n\
             zle -N zle-line-init"
        ));
        // O terceiro prompt é o da própria contagem. O `read_until` procura o
        // resultado, que o eco do comando não contém.
        zsh.send("true\rtrue\rprint \"N=$(grep -c linha $HOME/init.log).\"\r");
        let out = zsh.read_until("N=3.");
        let log = std::fs::read_to_string(zsh.dir.path().join("init.log")).unwrap_or_default();
        assert!(out.contains("N=3."), "{log:?} {out:?}");
    }

    /// Quem usa o Spaceship assíncrono não espera as seções ao sair do modo: o
    /// worker dele as calcula. Quem é síncrono sai com o cache completo.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn leaving_prompt_mode_keeps_the_spaceships_own_async() {
        // O worker de mentira só registra com que modo foi chamado.
        let worker = r#"
spaceship::is_prompt_async() { [[ $SPACESHIP_PROMPT_ASYNC == true ]]; }
spaceship::worker::init() { spaceship::is_prompt_async && fake_trace+=(init); return 0; }
spaceship::worker::flush() { spaceship::is_prompt_async && fake_trace+=(flush); return 0; }
spaceship::core::start() { fake_trace+=("start:$SPACESHIP_PROMPT_ASYNC"); }
typeset -ga fake_trace
"#;
        for (setting, leaving, entering) in [
            ("true", "init start:true", "flush"),
            ("false", "start:false", ""),
        ] {
            let rc = format!("SPACESHIP_PROMPT_ASYNC={setting}\n{FAKE_SPACESHIP}\n{worker}");
            let (out, err, _) = type_lines(
                &rc,
                "1",
                "fake_trace=(); __tyba_prompt_toggle; print -r -- \"SAI=[$fake_trace]\"; \
                 fake_trace=(); __tyba_prompt_toggle; print -r -- \"ENTRA=[$fake_trace]\"\n",
            );
            assert!(out.contains(&format!("SAI=[{leaving}]")), "{out:?}");
            assert!(out.contains(&format!("ENTRA=[{entering}]")), "{out:?}");
            assert!(!err.contains("__tyba"), "{err:?}");
        }
    }

    /// As opções que o rc do usuário pode deixar ligadas.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn hiding_the_sections_survives_the_users_shell_options() {
        for option in [
            "nounset",
            "noclobber",
            "ksh_arrays",
            "sh_word_split",
            "warn_create_global",
            "warn_nested_var",
            "err_return",
        ] {
            let rc = format!("{FAKE_SPACESHIP}\nsetopt {option}");
            let (out, err, sections) = type_lines(
                &rc,
                "1",
                &format!("true\n{SHOW_ORDER}__tyba_prompt_toggle\n{SHOW_ORDER}"),
            );
            assert_eq!(out.matches(WHOLE_ORDER).count(), 2, "{option}: {out:?}");
            // Na saída do modo e nos 2 prompts seguintes; antes, nenhuma.
            assert_eq!(sections, 15, "{option}: {out:?}");
            // O aviso do próprio Spaceship (`__tyba_spaceship_start` é o dele)
            // não conta; o das funções do TYBA, sim.
            for ours in ["__tyba_spaceship_re", "spaceship::core::start:"] {
                assert!(!err.contains(ours), "{option}: {err:?}");
            }
        }
        // Sem Spaceship, o nounset não acha variável nossa por definir.
        let (_, err, _) = type_lines("setopt nounset", "1", "true\n__tyba_prompt_toggle\ntrue\n");
        assert!(!err.contains("__tyba_spaceship"), "{err:?}");
    }

    /// O `$?` e o `$pipestatus` do comando chegam ao Spaceship, e reler o rc não
    /// empilha nada.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn the_spaceship_hook_is_untouched_even_with_the_rc_read_twice() {
        let rc = format!("{FAKE_SPACESHIP}\n{TYBA_ZSH_RC}");
        let (out, err, sections) = type_lines(
            &rc,
            "1",
            "(exit 3) | (exit 4)\nprint -r -- \"ST=[$fake_status] HOOKS=[$precmd_functions]\"\n\
             __tyba_prompt_toggle\n",
        );
        assert!(
            out.contains("ST=[4 3 4] HOOKS=[prompt_spaceship_precmd __tyba_precmd"),
            "{out:?}"
        );
        // 5 na saída do modo e 5 no prompt seguinte.
        assert_eq!(sections, 10, "{out:?}");
        assert!(!err.contains("__tyba"), "{err:?}");
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn a_failing_precmd_never_costs_the_users_prompt() {
        // Num pty: quem repõe as seções do primeiro prompt é o line-init.
        let mut zsh = ZshPty::spawn(&format!("{FAKE_SPACESHIP}\n{BROKEN_PRECMD}"));
        let first = zsh.read_until(WHOLE_CACHE);
        zsh.send("true\r");
        let second = zsh.read_until(WHOLE_CACHE);

        assert!(first.contains(WHOLE_CACHE), "1º prompt: {first:?}");
        assert!(second.contains(WHOLE_CACHE), "2º prompt: {second:?}");
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn a_readonly_order_prints_no_error_and_keeps_the_marks() {
        let rc =
            format!("{FAKE_SPACESHIP}\ntypeset -gr SPACESHIP_PROMPT_ORDER SPACESHIP_RPROMPT_ORDER");
        let (out, err, sections) = type_lines(&rc, "1", &format!("(exit 7)\n{SHOW_ORDER}"));
        assert!(!err.contains("read-only"), "{err:?}");
        assert!(out.contains("]133;D;7\u{7}"), "{out:?}");
        // Um por prompt: antes de cada uma das 2 linhas e no fim da entrada.
        assert_eq!(out.matches("]133;A\u{7}").count(), 3, "{out:?}");
        assert!(out.contains(WHOLE_ORDER), "{out:?}");
        assert_eq!(sections, 0, "{out:?}");
    }

    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn an_order_edited_by_a_precmd_in_prompt_mode_survives() {
        let rc = format!(
            "{FAKE_SPACESHIP}\n\
             edita() {{ SPACESHIP_PROMPT_ORDER+=(novo); add-zsh-hook -d precmd edita; }}\n\
             add-zsh-hook precmd edita"
        );
        let (out, _, _) = type_lines(&rc, "1", &format!("true\n{SHOW_ORDER}"));
        assert!(
            out.contains("L[dir]L[com espaco]L[]L[git]L[novo]R[hora]"),
            "{out:?}"
        );
    }

    /// O Spaceship que falha ao recalcular não prende a saída do modo.
    #[cfg_attr(not(target_os = "macos"), ignore)]
    #[test]
    fn leaving_prompt_mode_survives_a_failing_spaceship() {
        for failure in ["return 1", ": \"${nao_existe?sem isso}\""] {
            let rc = format!(
                "{FAKE_SPACESHIP}\n\
                 spaceship::core::start() {{ print -u2 barulho-do-start; {failure}; }}\n\
                 setopt err_return nounset"
            );
            let (out, err, _) = type_lines(
                &rc,
                "1",
                "{ __tyba_prompt_toggle } always { print -r -- \"SAIU PS1=$PROMPT\"; exit }\n",
            );
            let mark = out.find("]633;P;tyba-prompt=0\u{7}");
            let after = out.find("SAIU PS1=$fake_cache");
            assert!(
                mark.is_some() && after.is_some() && mark < after,
                "{failure}: {out:?}"
            );
            assert!(!err.contains("barulho"), "{failure}: {err:?}");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Gate do 4b: a sessão remota que sai antes do registro (entre o
    /// `list` e o `attach`) não fica `Running`: o `on_exit` roda quando o
    /// registro acaba, uma vez só.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_exit_before_the_register_runs_after_it() {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&runs);
        let exit = ExitAfterRegister::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        exit.on_exit()();
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(exit.registered("sessão"), "sessão");
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_exit_after_the_register_runs_at_once() {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&runs);
        let exit = ExitAfterRegister::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let on_exit = exit.on_exit();
        exit.registered(());
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        on_exit();
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn opencode_runner_kind_round_trips_as_opencode() {
        let json = serde_json::to_string(&AgentRunnerKind::Opencode).unwrap();
        assert_eq!(json, "\"opencode\"");
        assert_eq!(
            serde_json::from_str::<AgentRunnerKind>(&json).unwrap(),
            AgentRunnerKind::Opencode
        );
    }

    #[test]
    fn recent_folder_only_for_local_sessions_in_a_chosen_folder() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("projeto");
        std::fs::create_dir(&project).unwrap();
        let project_canon = strip_verbatim_prefix(&crate::repo::canonicalize_or(&project));
        let h = Some(home.path());
        let agent = SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        };

        assert_eq!(
            recent_folder_candidate(&SessionKind::Shell, Some(&project), h),
            Some(project_canon.clone())
        );
        assert_eq!(
            recent_folder_candidate(&agent, Some(&project), h),
            Some(project_canon)
        );
        let ssh = SessionKind::Ssh {
            host_id: "host-sintetico".into(),
        };
        assert_eq!(recent_folder_candidate(&ssh, Some(&project), h), None);
        let container = SessionKind::Container {
            host_id: None,
            container_id: "c0ffee".into(),
        };
        assert_eq!(recent_folder_candidate(&container, Some(&project), h), None);
        assert_eq!(recent_folder_candidate(&SessionKind::Shell, None, h), None);
        assert_eq!(
            recent_folder_candidate(&SessionKind::Shell, Some(home.path()), h),
            None
        );
        assert_eq!(
            recent_folder_candidate(&SessionKind::Shell, Some(Path::new("/")), h),
            None
        );
        assert_eq!(
            recent_folder_candidate(&SessionKind::Shell, Some(&project.join("sumiu")), h),
            None
        );
    }

    #[test]
    fn remote_session_does_not_record_recent_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let ssh = SessionKind::Ssh {
            host_id: "host-sintetico".into(),
        };
        manager.remember_recent_folder(&ssh, Some(dir.path()));
        assert!(store.list_recent_folders().unwrap().is_empty());

        manager.remember_recent_folder(&SessionKind::Shell, Some(dir.path()));
        assert_eq!(store.list_recent_folders().unwrap().len(), 1);
    }

    #[test]
    fn git_hooks_live_in_the_app_data_dir() {
        let home = Path::new("/Users/x");
        assert_eq!(
            git_hooks_dir_in(None, Some(home)),
            Some(crate::lsp::data_dir(home).join("git-hooks"))
        );
        assert!(!git_hooks_dir_in(None, Some(home))
            .unwrap()
            .starts_with(std::env::temp_dir()));
        assert_eq!(
            git_hooks_dir_in(Some("/dados/tyba".into()), Some(home)),
            Some(PathBuf::from("/dados/tyba/git-hooks"))
        );
        assert_eq!(git_hooks_dir_in(None, None), None);
    }

    #[test]
    fn integration_dir_is_per_profile() {
        let name = integration_dir_name("zsh");
        assert_eq!(
            name,
            format!("{}-zsh-{}", crate::profile::CHANNEL_TAG, current_uid())
        );
        // perfil de release nos testes: o nome de sempre
        assert!(name.starts_with("tyba-zsh-"), "{name}");
    }

    pub(crate) fn make(kind: SessionKind, status: SessionStatus) -> Session {
        Session {
            id: SessionId::new_v4(),
            kind,
            title: "s".into(),
            repo_root: None,
            worktree: None,
            status,
            attention: false,
            created_at: Utc::now(),
            cwd: Some(PathBuf::from("/tmp")),
            connection: ConnectionState::default(),
            connection_failure: None,
            agent_conversation_id: None,
            observed: None,
            remote_agent: None,
            remote_install: None,
            agent_model: None,
            status_note: None,
            subagents_working: false,
            agent_usage: None,
            last_turn: None,
            turn_open: false,
            turn_started_at_ms: None,
            turn_prompt: None,
            paused_at_ms: None,
            paused_ms: 0,
            waiting_since_ms: None,
            last_words: None,
            shell_resume_offer: false,
            epoch: 0,
            agent_conversation_cwd: None,
            profile: None,
            login_for: None,
            profile_mode: Default::default(),
            profile_hint: None,
            agent_profile_hint: None,
            agent_cwd: None,
            agent_runs_in: None,
            follows_cd: false,
            profile_born_in: None,
            owner: Default::default(),
        }
    }

    // --- item 3 do claude-monitor: retomar a conversa no shell restaurado ---

    fn with_profile(id: &str, login_for: Option<&str>) -> Session {
        let mut s = make(SessionKind::Shell, SessionStatus::Running);
        s.profile = Some(crate::account_profile::ProfileRef {
            id: id.into(),
            name: id.into(),
            color: crate::account_profile::ProfileColor::Amber,
        });
        s.login_for = login_for.map(str::to_string);
        s
    }

    fn with_mode(id: &str, mode: ProfileMode) -> Session {
        let mut s = with_profile(id, None);
        s.profile_mode = mode;
        s
    }

    fn manual(id: &str) -> ProfileMode {
        ProfileMode::Manual {
            id: Some(id.into()),
        }
    }

    /// O formato que o webview e o SQLite veem.
    #[test]
    fn profile_mode_serde() {
        let cases = [
            (ProfileMode::Auto, r#"{"mode":"auto"}"#),
            (manual("acme"), r#"{"mode":"manual","id":"acme"}"#),
            (
                ProfileMode::Manual { id: None },
                r#"{"mode":"manual","id":null}"#,
            ),
        ];
        for (mode, json) in cases {
            assert_eq!(serde_json::to_string(&mode).unwrap(), json);
            assert_eq!(serde_json::from_str::<ProfileMode>(json).unwrap(), mode);
        }
        // Sem `id`, Manual é o Padrão.
        assert_eq!(
            serde_json::from_str::<ProfileMode>(r#"{"mode":"manual"}"#).unwrap(),
            ProfileMode::Manual { id: None }
        );
        assert!(serde_json::from_str::<ProfileMode>(r#"{"mode":"outro"}"#).is_err());
        // O pedido do webview: sem o campo, nenhum modo pedido.
        let opts: CreateSessionOpts =
            serde_json::from_str(r#"{"kind":{"type":"shell"},"cols":80,"rows":24}"#).unwrap();
        assert_eq!(opts.profile_mode, None);
        let opts: CreateSessionOpts = serde_json::from_str(
            r#"{"kind":{"type":"shell"},"cols":80,"rows":24,"profile_mode":{"mode":"manual","id":"acme"}}"#,
        )
        .unwrap();
        assert_eq!(opts.profile_mode, Some(manual("acme")));
        // A sessão vai ao webview com o modo.
        let json = serde_json::to_value(with_mode("acme", manual("acme"))).unwrap();
        assert_eq!(json["profile_mode"]["mode"], "manual");
    }

    /// A ordem de decisão no spawn: core (aba de login, como Manual), depois
    /// o modo pedido, depois o da origem no split, e por fim Automático.
    #[test]
    fn profile_mode_decision_order() {
        let login = ProfilePick {
            id: Some("pessoal".into()),
            login_for: Some("claude".into()),
        };
        let origin = with_mode("acme", manual("acme"));
        assert_eq!(
            decide_profile_mode(Some(&login), Some(manual("outro")), Some(Some(&origin))),
            manual("pessoal")
        );
        assert_eq!(
            decide_profile_mode(None, Some(ProfileMode::Auto), Some(Some(&origin))),
            ProfileMode::Auto
        );
        assert_eq!(
            decide_profile_mode(None, None, Some(Some(&origin))),
            manual("acme")
        );
        // Origem que já sumiu, ou nenhuma: Automático.
        assert_eq!(
            decide_profile_mode(None, None, Some(None)),
            ProfileMode::Auto
        );
        assert_eq!(decide_profile_mode(None, None, None), ProfileMode::Auto);
    }

    fn profile_at(id: &str, folder: &Path) -> crate::account_profile::AccountProfile {
        crate::account_profile::AccountProfile {
            id: id.into(),
            name: id.into(),
            color: crate::account_profile::ProfileColor::Blue,
            folders: vec![format!("{}/*", folder.display())],
            git_access: crate::account_profile::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        }
    }

    /// Dois perfis, cada um com a sua pasta (sintética, num temp).
    fn manager_with_profiles() -> (SessionManager, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        for (i, id) in ["acme", "pessoal"].iter().enumerate() {
            let dir = root.join(id);
            std::fs::create_dir_all(dir.join("app")).unwrap();
            store
                .upsert_account_profile(&profile_at(id, &dir), i as i64)
                .unwrap();
        }
        std::fs::create_dir_all(root.join("solto")).unwrap();
        (SessionManager::new(store), tmp)
    }

    /// Split, restore e reabrir herdam o MODO: Manual mantém a escolha em
    /// qualquer pasta; Automático resolve pela pasta herdada, sem fixar o
    /// perfil que a origem tinha.
    #[test]
    fn inherited_mode_keeps_manual_and_resolves_auto_by_folder() {
        let (manager, tmp) = manager_with_profiles();
        let root = tmp.path().canonicalize().unwrap();
        let resolved = |mode: &ProfileMode, folder: &Path| {
            manager.account_profile_for(mode, folder).map(|p| p.id)
        };
        let fixed = with_mode("acme", manual("acme"));
        let auto = with_mode("acme", ProfileMode::Auto);
        let other = root.join("pessoal/app");
        let loose = root.join("solto");

        // Split (origem viva), restore e reabrir passam pela mesma herança.
        for origin in [&fixed, &auto] {
            let split = decide_profile_mode(None, None, Some(Some(origin)));
            let restored = decide_profile_mode(None, Some(inherited_mode(Some(origin))), None);
            assert_eq!(split, origin.profile_mode);
            assert_eq!(restored, origin.profile_mode);
        }
        let fixed_mode = inherited_mode(Some(&fixed));
        assert_eq!(resolved(&fixed_mode, &other).as_deref(), Some("acme"));
        assert_eq!(resolved(&fixed_mode, &loose).as_deref(), Some("acme"));
        let auto_mode = inherited_mode(Some(&auto));
        assert_eq!(resolved(&auto_mode, &other).as_deref(), Some("pessoal"));
        assert_eq!(resolved(&auto_mode, &loose), None);
        // Padrão (Manual sem id): sem perfil, mesmo numa pasta de perfil.
        let none = ProfileMode::Manual { id: None };
        assert_eq!(resolved(&none, &other), None);
        // Perfil fixo apagado depois: sem perfil, nunca o da pasta.
        assert_eq!(resolved(&manual("apagado"), &other), None);
    }

    /// O gancho que segue o `cd` só entra no spawn em Automático com a
    /// integração e o contador de geração.
    #[test]
    fn follow_env_only_in_auto_with_integration() {
        let file = Path::new("/run/tyba/follow/profiles.gen");
        let env = follow_env(&ProfileMode::Auto, true, Some(file), true).unwrap();
        assert!(env.contains(&("TYBA_PROFILE_FOLLOW".into(), "1".into())));
        assert!(env.contains(&(
            "TYBA_PROFILE_GEN_FILE".into(),
            "/run/tyba/follow/profiles.gen".into()
        )));
        assert_eq!(
            follow_env(&ProfileMode::Auto, false, Some(file), true),
            None
        );
        assert_eq!(follow_env(&ProfileMode::Auto, true, None, true), None);
        assert_eq!(follow_env(&manual("acme"), true, Some(file), true), None);
        assert_eq!(
            follow_env(&ProfileMode::Manual { id: None }, true, Some(file), true),
            None
        );
        // Sem perfil nenhum, sem gancho: quem não usa perfil não paga nada.
        assert_eq!(
            follow_env(&ProfileMode::Auto, true, Some(file), false),
            None
        );
    }

    /// A dica como o webview a recebe.
    #[test]
    fn profile_hint_serde() {
        let hint = |h| serde_json::to_value(ProfileHintView::from(h)).unwrap();
        use crate::account_profile::follow::ProfileHint;
        assert_eq!(
            hint(ProfileHint::Profile("acme".into())),
            serde_json::json!({"id": "acme"})
        );
        assert_eq!(
            hint(ProfileHint::Default),
            serde_json::json!({"default": true})
        );
        let s = with_mode("acme", ProfileMode::Auto);
        assert!(serde_json::to_value(&s).unwrap()["profile_hint"].is_null());
    }

    /// O aviso de conta diferente da pasta: liga quando o agente trabalha na
    /// pasta de outro perfil, desliga fora dela, cala quando a faixa do shell
    /// já aponta o mesmo perfil, e some quando o agente sai.
    #[test]
    fn agent_cwd_in_another_profile_folder_raises_the_notice() {
        let (manager, tmp) = manager_with_profiles();
        let root = tmp.path().canonicalize().unwrap();
        let in_acme = with_mode("acme", ProfileMode::Auto);
        let in_default = Session {
            profile: None,
            ..with_mode("acme", ProfileMode::Auto)
        };
        for s in [&in_acme, &in_default] {
            manager.sessions.write().insert(s.id, s.clone());
        }
        let pessoal = root.join("pessoal/app");
        let folder = |id: &str| Some(id.to_string());
        let hint = |id: &str, runs_in: Option<&str>| {
            Some(AgentProfileHint {
                id: id.into(),
                runs_in: runs_in.map(str::to_string),
            })
        };

        let got = manager
            .apply_agent_cwd(in_acme.id, &pessoal, folder("pessoal"))
            .unwrap();
        assert_eq!(got.agent_profile_hint, hint("pessoal", Some("acme")));
        assert_eq!(
            serde_json::to_value(&got).unwrap()["agent_profile_hint"],
            serde_json::json!({"id": "pessoal", "runs_in": "acme"})
        );
        // Mesmo lugar de novo: nada muda, nada a avisar.
        assert!(manager
            .apply_agent_cwd(in_acme.id, &pessoal, folder("pessoal"))
            .is_none());
        // Pasta sem perfil: o aviso sai.
        let got = manager
            .apply_agent_cwd(in_acme.id, &root.join("solto"), None)
            .unwrap();
        assert_eq!(got.agent_profile_hint, None);
        // A pasta do próprio perfil nunca avisa.
        assert!(manager
            .apply_agent_cwd(in_acme.id, &root.join("acme/app"), folder("acme"))
            .is_none());

        // Agente no Padrão, na pasta de um perfil: avisa; ao sair, some.
        let got = manager
            .apply_agent_cwd(in_default.id, &pessoal, folder("pessoal"))
            .unwrap();
        assert_eq!(got.agent_profile_hint, hint("pessoal", None));
        assert_eq!(
            serde_json::to_value(&got).unwrap()["agent_profile_hint"],
            serde_json::json!({"id": "pessoal", "runs_in": null})
        );
        let got = manager.forget_agent_cwd(in_default.id, true).unwrap();
        assert_eq!(got.agent_profile_hint, None);
        assert_eq!(got.agent_cwd, None);
        assert_eq!(got.agent_runs_in, None);
        assert!(manager.forget_agent_cwd(in_default.id, true).is_none());

        // A faixa do shell já diz que a pasta é desse perfil: um aviso só.
        manager
            .sessions
            .write()
            .get_mut(&in_default.id)
            .unwrap()
            .profile_hint = Some(ProfileHintView::Profile {
            id: "pessoal".into(),
        });
        assert!(manager
            .apply_agent_cwd(in_default.id, &pessoal, folder("pessoal"))
            .is_none());
        assert_eq!(
            manager.get(in_default.id).unwrap().agent_cwd.as_deref(),
            Some(pessoal.as_path())
        );
    }

    /// A conta do aviso é a do perfil em que o agente roda, não a de
    /// `Session.profile`: o `claude` digitado num pane Automático recebe o
    /// perfil da pasta do processo, e o shell pode trocar de perfil depois.
    #[test]
    fn agent_notice_compares_with_the_profile_the_agent_runs_in() {
        let (manager, tmp) = manager_with_profiles();
        let root = tmp.path().canonicalize().unwrap();
        let acme = root.join("acme/app");
        let pessoal = root.join("pessoal/app");
        let folder = |id: &str| Some(id.to_string());
        let insert = || {
            let s = with_mode("acme", ProfileMode::Auto);
            manager.sessions.write().insert(s.id, s.clone());
            s.id
        };

        // Shell no acme, agente lançado no pessoal (a pasta do processo).
        let id = insert();
        manager.set_agent_runs_in(id, Some("pessoal".into()));
        // Na pasta do pessoal, a conta bate: silêncio, não alarme falso.
        assert!(manager
            .apply_agent_cwd(id, &pessoal, folder("pessoal"))
            .is_none());
        // Na pasta do acme a conta é outra, e a origem é o pessoal.
        let got = manager.apply_agent_cwd(id, &acme, folder("acme")).unwrap();
        assert_eq!(
            got.agent_profile_hint,
            Some(AgentProfileHint {
                id: "acme".into(),
                runs_in: Some("pessoal".into()),
            })
        );

        // Lançado no Padrão (pasta sem perfil) com o shell ainda no acme.
        let id = insert();
        manager.set_agent_runs_in(id, None);
        let got = manager.apply_agent_cwd(id, &acme, folder("acme")).unwrap();
        assert_eq!(
            got.agent_profile_hint,
            Some(AgentProfileHint {
                id: "acme".into(),
                runs_in: None,
            })
        );

        // Sem lançamento conhecido: foto de `Session.profile` no primeiro
        // hook, que não acompanha o perfil do shell depois.
        let id = insert();
        assert!(manager.apply_agent_cwd(id, &acme, folder("acme")).is_none());
        manager.sessions.write().get_mut(&id).unwrap().profile =
            with_profile("pessoal", None).profile;
        assert!(manager.apply_agent_cwd(id, &acme, folder("acme")).is_none());
        assert_eq!(
            manager.get(id).unwrap().agent_runs_in,
            Some(Some("acme".into()))
        );
        let got = manager
            .apply_agent_cwd(id, &pessoal, folder("pessoal"))
            .unwrap();
        assert_eq!(
            got.agent_profile_hint,
            Some(AgentProfileHint {
                id: "pessoal".into(),
                runs_in: Some("acme".into()),
            })
        );

        // `SessionEnd` tira o aviso e guarda o perfil (o `/clear` não troca
        // de processo); o agente fora da árvore do shell esquece os dois, e
        // o próximo agente tira a foto de novo.
        let got = manager.forget_agent_cwd(id, false).unwrap();
        assert_eq!(got.agent_profile_hint, None);
        assert_eq!(got.agent_runs_in, Some(Some("acme".into())));
        manager
            .apply_agent_cwd(id, &pessoal, folder("pessoal"))
            .unwrap();
        let got = manager.forget_agent_cwd(id, true).unwrap();
        assert_eq!(
            (got.agent_profile_hint, got.agent_cwd, got.agent_runs_in),
            (None, None, None)
        );
        assert!(manager
            .apply_agent_cwd(id, &pessoal, folder("pessoal"))
            .is_none());
    }

    /// No `EVENT_CWD_CHANGED`: Automático com gancho troca o perfil efetivo
    /// (e grava); sem gancho, a pasta vira dica; Manual fica no fixado, e só
    /// a pasta de outro perfil vira dica.
    #[test]
    fn cwd_change_updates_the_effective_profile_or_the_hint() {
        let (manager, tmp) = manager_with_profiles();
        let root = tmp.path().canonicalize().unwrap();
        let profiles = manager.store.load_account_profiles().unwrap();
        let home = Path::new("/home/fixture");
        let following = Session {
            follows_cd: true,
            profile_born_in: Some("acme".into()),
            ..with_mode("acme", ProfileMode::Auto)
        };
        let hinted = with_mode("acme", ProfileMode::Auto);
        let fixed = with_mode("acme", manual("acme"));
        for s in [&following, &hinted, &fixed] {
            manager.sessions.write().insert(s.id, s.clone());
        }
        let pessoal = root.join("pessoal/app");
        let loose = root.join("solto");
        let id_of = |s: &Session| s.profile.as_ref().map(|p| p.id.clone());

        let got = manager
            .apply_cwd_profile(following.id, &profiles, &pessoal, home)
            .unwrap();
        assert_eq!(id_of(&got).as_deref(), Some("pessoal"));
        assert_eq!(got.profile_hint, None);
        assert_eq!(
            manager.store.load_sessions().unwrap()[0]
                .profile
                .as_ref()
                .map(|p| p.id.as_str()),
            Some("pessoal"),
            "o efetivo novo é gravado"
        );
        // Mesmo lugar de novo: nada muda, nada a avisar.
        assert!(manager
            .apply_cwd_profile(following.id, &profiles, &pessoal, home)
            .is_none());
        let got = manager
            .apply_cwd_profile(following.id, &profiles, &loose, home)
            .unwrap();
        assert_eq!(id_of(&got), None);

        let got = manager
            .apply_cwd_profile(hinted.id, &profiles, &pessoal, home)
            .unwrap();
        assert_eq!(id_of(&got).as_deref(), Some("acme"));
        assert_eq!(
            got.profile_hint,
            Some(ProfileHintView::Profile {
                id: "pessoal".into()
            })
        );
        let got = manager
            .apply_cwd_profile(hinted.id, &profiles, &loose, home)
            .unwrap();
        assert_eq!(
            got.profile_hint,
            Some(ProfileHintView::Default { default: true })
        );
        // De volta à pasta do efetivo: a dica some.
        let got = manager
            .apply_cwd_profile(hinted.id, &profiles, &root.join("acme/app"), home)
            .unwrap();
        assert_eq!(got.profile_hint, None);

        // Fixado: o efetivo fica e nada se grava; a pasta de outro perfil só
        // vira dica (a faixa oferece voltar ao Automático).
        let got = manager
            .apply_cwd_profile(fixed.id, &profiles, &pessoal, home)
            .unwrap();
        assert_eq!(id_of(&got).as_deref(), Some("acme"));
        assert_eq!(
            got.profile_hint,
            Some(ProfileHintView::Profile {
                id: "pessoal".into()
            })
        );
        assert!(manager
            .apply_cwd_profile(fixed.id, &profiles, &pessoal, home)
            .is_none());
        let got = manager
            .apply_cwd_profile(fixed.id, &profiles, &loose, home)
            .unwrap();
        assert_eq!(id_of(&got).as_deref(), Some("acme"));
        assert_eq!(got.profile_hint, None);
    }

    /// Mudar o modo de um shell com gancho sobe a geração; sem gancho, não.
    #[test]
    fn a_mode_change_on_a_hooked_shell_bumps_the_generation() {
        let (manager, tmp) = manager_with_profiles();
        let file = tmp.path().join("profiles.gen");
        manager.set_gen_file(file.clone());
        let read = || crate::account_profile::follow::read_gen(&file);
        let hooked = Session {
            follows_cd: true,
            ..with_mode("acme", ProfileMode::Auto)
        };
        let plain = with_mode("acme", ProfileMode::Auto);
        for s in [&hooked, &plain] {
            manager.sessions.write().insert(s.id, s.clone());
        }
        assert_eq!(read(), 0);
        assert!(manager
            .apply_profile_mode(plain.id, manual("acme"))
            .is_some());
        assert_eq!(read(), 0);
        assert!(manager
            .apply_profile_mode(hooked.id, manual("acme"))
            .is_some());
        assert_eq!(read(), 1);
        // O mesmo modo de novo não muda nada.
        assert!(manager
            .apply_profile_mode(hooked.id, manual("acme"))
            .is_none());
        assert_eq!(read(), 1);
    }

    /// O pane do token só responde ao gancho se o pid de quem pergunta
    /// descende do líder dele; e só shell.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn follow_session_needs_the_token_and_a_descendant_peer() {
        let (manager, _tmp) = manager_with_profiles();
        let auto = Session {
            follows_cd: true,
            profile_born_in: Some("acme".into()),
            ..with_mode("acme", ProfileMode::Auto)
        };
        let fixed = with_mode("acme", manual("acme"));
        let mut agent = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            SessionStatus::Running,
        );
        agent.profile_mode = ProfileMode::Auto;
        for (s, token) in [(&auto, "tok-a"), (&fixed, "tok-m"), (&agent, "tok-g")] {
            manager.sessions.write().insert(s.id, s.clone());
            manager.restore_pane_token(s.id, token);
        }
        // Árvore sintética: 10 (líder) → 20 → 30; 40 é de outro lugar.
        let parents = HashMap::from([(20, 10), (30, 20), (40, 1)]);
        let parent_of = |pid: u32| parents.get(&pid).copied();
        let ask = |token: &str, peer| manager.follow_session(token, peer, |_| Some(10), parent_of);

        let got = ask("tok-a", 30).unwrap();
        assert_eq!((got.id, got.auto), (auto.id, true));
        assert_eq!(got.born_in.as_deref(), Some("acme"));
        assert!(ask("tok-a", 10).is_some(), "o próprio líder");
        assert!(ask("tok-a", 40).is_none(), "fora da árvore do pane");
        assert!(ask("tok-a", 99).is_none(), "pid que não existe");
        assert!(!ask("tok-m", 30).unwrap().auto);
        assert!(ask("tok-g", 30).is_none(), "aba de agente");
        assert!(ask("outro", 30).is_none());
        assert!(
            manager
                .follow_session("tok-a", 30, |_| None, parent_of)
                .is_none(),
            "sem líder vivo"
        );
    }

    /// O modo que vem do webview: id inválido ou inexistente é recusado com
    /// `account_profile.not_found`.
    #[test]
    fn check_profile_mode_refuses_bad_or_missing_ids() {
        let (manager, _tmp) = manager_with_profiles();
        assert!(manager.check_profile_mode(&ProfileMode::Auto).is_ok());
        assert!(manager
            .check_profile_mode(&ProfileMode::Manual { id: None })
            .is_ok());
        assert!(manager.check_profile_mode(&manual("acme")).is_ok());
        for bad in ["inexistente", "../acme", "", "ACME ", "a/b"] {
            let err = manager.check_profile_mode(&manual(bad)).unwrap_err();
            assert_eq!(err.code, "account_profile.not_found", "{bad:?}");
        }
    }

    /// C11 do gate: religar no daemon (sem marca de spawn) mantém o perfil e
    /// a marca de login que a sessão tinha; spawn novo vale o que marcou.
    #[test]
    fn reattach_keeps_the_profile_it_had() {
        let previous = with_profile("acme", Some("codex"));
        let kept = mark_or_previous(None, Some(&previous));
        assert_eq!(kept.profile, previous.profile);
        assert_eq!(kept.login_for.as_deref(), Some("codex"));
        let fresh = mark_or_previous(Some(ProfileMark::default()), Some(&previous));
        assert_eq!(fresh.profile, None);
        assert_eq!(mark_or_previous(None, None).profile, None);
        // E o modo também.
        let fixed = with_mode("acme", manual("acme"));
        assert_eq!(
            mark_or_previous(None, Some(&fixed)).profile_mode,
            manual("acme")
        );
        assert_eq!(mark_or_previous(None, None).profile_mode, ProfileMode::Auto);
    }

    /// O app reabre com o shell vivo no daemon: o `restore` lê a linha do
    /// SQLite, o religar (sem marca) mantém o gancho e o perfil de
    /// nascimento, e o canal continua respondendo ao gancho desse shell.
    #[test]
    fn reattach_keeps_the_hook_after_the_app_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let s = Session {
            follows_cd: true,
            profile_born_in: Some("acme".into()),
            ..with_mode("pessoal", ProfileMode::Auto)
        };
        Store::open(&path).unwrap().upsert_session(&s).unwrap();

        // Outro processo do app: banco reaberto, sessões restauradas.
        let manager = SessionManager::new(Arc::new(Store::open(&path).unwrap()));
        manager.restore().unwrap();
        let back = manager.get(s.id).unwrap();
        assert_eq!(
            follow_of(None, Some(&back)),
            (true, Some("acme".to_string()))
        );
        // Spawn novo vale o que marcou.
        let fresh = ProfileMark {
            follows_cd: false,
            ..ProfileMark::default()
        };
        assert_eq!(follow_of(Some(&fresh), Some(&back)), (false, None));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            manager.sessions.write().get_mut(&s.id).unwrap().status = SessionStatus::Running;
            manager.restore_pane_token(s.id, "tok");
            let got = manager
                .follow_session("tok", 10, |_| Some(10), |_| None)
                .unwrap();
            assert!(got.hooked && got.auto);
            assert_eq!(got.born_in.as_deref(), Some("acme"));
        }
    }

    fn offered_shell(conversation: Option<&str>) -> Session {
        let mut s = make(SessionKind::Shell, SessionStatus::Running);
        s.agent_conversation_id = conversation.map(str::to_string);
        s.shell_resume_offer = true;
        s
    }

    #[test]
    fn shell_resume_target_is_the_conversation_of_an_offered_live_shell() {
        let mut s = offered_shell(Some("5f2a1c40-0000-4000-8000-00000000abcd"));
        s.agent_conversation_cwd = Some(PathBuf::from("/home/u/repo"));
        assert_eq!(
            shell_resume_target_of(&s),
            Ok((
                "5f2a1c40-0000-4000-8000-00000000abcd".to_string(),
                Some(PathBuf::from("/home/u/repo"))
            ))
        );
    }

    #[test]
    fn a_new_conversation_takes_its_own_dir_and_never_inherits_the_old_one() {
        let mut s = make(SessionKind::Shell, SessionStatus::Running);
        assert!(pair_conversation(
            &mut s,
            "aaaaaaaa-1",
            Some(Path::new("/home/u/a"))
        ));
        // Mesmo id sem pasta: "não sei", mantém a que tinha.
        assert!(!pair_conversation(&mut s, "aaaaaaaa-1", None));
        assert_eq!(
            s.agent_conversation_cwd.as_deref(),
            Some(Path::new("/home/u/a"))
        );
        // Id novo sem pasta: a da conversa anterior NÃO vem junto.
        assert!(pair_conversation(&mut s, "bbbbbbbb-2", None));
        assert_eq!(s.agent_conversation_cwd, None);
        // Mesmo id, pasta chegando depois: grava.
        assert!(pair_conversation(
            &mut s,
            "bbbbbbbb-2",
            Some(Path::new("/home/u/b"))
        ));
        assert_eq!(
            s.agent_conversation_cwd.as_deref(),
            Some(Path::new("/home/u/b"))
        );
    }

    #[test]
    fn shell_resume_target_refuses_without_offer_dead_shell_or_agent_session() {
        let mut s = offered_shell(Some("5f2a1c40-0000-4000-8000-00000000abcd"));
        s.shell_resume_offer = false;
        assert!(shell_resume_target_of(&s).is_err());

        let mut s = offered_shell(Some("5f2a1c40-0000-4000-8000-00000000abcd"));
        s.status = SessionStatus::Exited { code: 0 };
        assert!(shell_resume_target_of(&s).is_err());

        let mut s = offered_shell(Some("5f2a1c40-0000-4000-8000-00000000abcd"));
        s.kind = SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        };
        assert!(shell_resume_target_of(&s).is_err());
    }

    #[test]
    fn shell_resume_target_never_hands_out_an_implausible_id() {
        // Vira texto digitado no shell: nada com espaço, `;` ou `-` inicial.
        for bad in ["--dangerously-skip-permissions", "abc; rm -rf ~", "", "x"] {
            assert!(
                shell_resume_target_of(&offered_shell(Some(bad))).is_err(),
                "{bad}"
            );
        }
        assert!(shell_resume_target_of(&offered_shell(None)).is_err());
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tyba-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    #[cfg(unix)]
    fn verify_private_dir_rejects_symlink() {
        let real = scratch_dir("real");
        let link = scratch_dir("link");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = verify_private_dir(&link).expect_err("symlink deve falhar fechado");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir_all(&real).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn verify_private_dir_tightens_world_writable_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("loose");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();

        verify_private_dir(&dir).expect("dir nosso deve ser endurecido, não recusado");
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_private_publishes_atomically_without_leftovers() {
        let dir = scratch_dir("atomic");
        create_private_dir(&dir).unwrap();

        write_private(&dir, "f", "primeiro").unwrap();
        write_private(&dir, "f", "segundo").unwrap();

        assert_eq!(std::fs::read_to_string(dir.join("f")).unwrap(), "segundo");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file vazou: {leftovers:?}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("f"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn zsh_integration_dir_is_private_and_does_not_interpolate_its_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = write_zsh_integration().expect("write zsh integration");
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        let zshenv = std::fs::read_to_string(dir.join(".zshenv")).unwrap();
        assert!(zshenv.contains("__tyba_self_zdotdir"));
        assert!(!zshenv.contains(dir.to_str().unwrap()));

        let zshrc = std::fs::read_to_string(dir.join(".zshrc")).unwrap();
        assert!(zshrc.contains("133;B"));
        assert!(zshrc.contains("add-zsh-hook chpwd __tyba_osc7"));
        assert!(!zshrc.contains(dir.to_str().unwrap()));
    }

    #[test]
    fn bash_integration_writes_rcfile_with_hooks() {
        let rc = write_bash_integration().expect("write bash rc");
        assert!(rc.is_file());
        let body = std::fs::read_to_string(&rc).unwrap();
        assert!(body.contains("__tyba_preexec"));
        assert!(body.contains("__tyba_precmd"));
        assert!(body.contains("trap '__tyba_preexec' DEBUG"));
        assert!(body.contains("133;C"));
        assert!(body.contains("TYBA_LOGIN_SHELL"));
    }

    /// O shim intercepta, cai fora, e a escotilha continua aberta.
    ///
    /// Num bash de verdade, porque nenhuma das três propriedades dá para
    /// verificar lendo o arquivo: quem define função, quem `command` ignora e
    /// o que sobra no `PATH` são decisões do shell em tempo de execução.
    ///
    /// O `claude` aqui é um stub num diretório temporário — a suíte não pode
    /// depender de o agente estar instalado na máquina, e um teste que se
    /// pula sozinho quando não está é um teste que não protege nada.
    #[test]
    #[cfg(unix)]
    fn o_shim_intercepta_o_agente_sem_tirar_a_escotilha() {
        let dir = std::env::temp_dir().join(format!("tyba-shim-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let stub = dir.join("claude");
        crate::test_exec::write_exec(&stub, 0o755, "#!/bin/sh\necho STUB-RODOU \"$@\"\n");
        let rc = dir.join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).expect("rc");
        let log = dir.join("shim.log");

        let script = format!(
            r#"
source {rc}
type claude | head -1
claude alfa
command claude beta
"#,
            rc = rc.display()
        );
        let home = tempfile::tempdir().expect("home");
        let out = isolated_interactive_shell("bash", home.path())
            // `type claude` é lido como texto; num bash em pt-BR ele diz
            // "claude é uma função" e o teste quebrava na máquina do dono.
            .env("LC_ALL", "C")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    dir.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("TYBA_BIN", "/nao/importa/neste/passo")
            .env("TYBA_SHIM_LOG", &log)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .expect("stdin")
                    .write_all(script.as_bytes())?;
                child.wait_with_output()
            });
        let Ok(out) = out else {
            std::fs::remove_dir_all(&dir).ok();
            return;
        };
        let texto = String::from_utf8_lossy(&out.stdout).to_string();
        let rastro = std::fs::read_to_string(&log).unwrap_or_default();
        std::fs::remove_dir_all(&dir).ok();

        assert!(
            texto.contains("claude is a function"),
            "o shim não pegou o nome: `type claude` disse {texto:?}"
        );
        // Caiu fora: o binário de verdade rodou, com os argumentos intactos.
        assert!(
            texto.contains("STUB-RODOU alfa"),
            "o shim engoliu a chamada em vez de repassá-la: {texto:?}"
        );
        // A escotilha: `command` pula a função e não deixa rastro.
        assert!(
            texto.contains("STUB-RODOU beta"),
            "`command claude` deixou de alcançar o binário: {texto:?}"
        );
        assert_eq!(
            rastro.lines().count(),
            1,
            "esperava UMA interceptação (a de `claude alfa`); \
             `command claude` não pode passar pelo shim. Rastro: {rastro:?}"
        );
    }

    /// Um `alias claude=...` do dono, lido antes do rc do TYBA, não pode
    /// derrubar o rc: com `claude() {` o shell expandia o alias na definição,
    /// dava erro de sintaxe e abortava o resto (no remoto, o epílogo que
    /// apaga a pasta e devolve o `ZDOTDIR`). O alias que termina em `claude`
    /// ainda passa pelo shim.
    #[test]
    #[cfg(unix)]
    fn o_alias_claude_do_dono_nao_derruba_o_rc() {
        for (shell, rc_body) in [("bash", TYBA_BASH_RC), ("zsh", TYBA_ZSH_RC)] {
            let dir = tempfile::tempdir().expect("dir");
            let stub = dir.path().join("claude");
            crate::test_exec::write_exec(&stub, 0o755, "#!/bin/sh\necho STUB-RODOU \"$@\"\n");
            let rc = dir.path().join("rc.sh");
            std::fs::write(&rc, format!("{rc_body}\necho FIM-DO-RC\n")).expect("rc");
            let log = dir.path().join("shim.log");
            let script = format!(
                "alias claude='claude --dono'\nsource {rc}\nclaude alfa\n",
                rc = rc.display()
            );
            let home = tempfile::tempdir().expect("home");
            let out = isolated_interactive_shell(shell, home.path())
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        dir.path().display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .env("TYBA_BIN", "/nao/importa/neste/passo")
                .env("TYBA_SHIM_LOG", &log)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child
                        .stdin
                        .as_mut()
                        .expect("stdin")
                        .write_all(script.as_bytes())?;
                    child.wait_with_output()
                });
            let Ok(out) = out else { continue };
            let texto = String::from_utf8_lossy(&out.stdout).to_string();
            let erro = String::from_utf8_lossy(&out.stderr).to_string();
            let rastro = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                texto.contains("FIM-DO-RC"),
                "{shell}: o alias derrubou o rc; stderr: {erro:?}"
            );
            assert!(
                texto.contains("STUB-RODOU --dono alfa"),
                "{shell}: o alias do dono não chegou ao binário: {texto:?}"
            );
            assert_eq!(
                rastro.lines().count(),
                1,
                "{shell}: o alias tem de passar pelo shim. Rastro: {rastro:?}"
            );
        }
    }

    /// Sem `TYBA_BIN` o shim não existe — a falha aberta, no caso mais banal.
    #[test]
    #[cfg(unix)]
    fn sem_o_binario_do_tyba_o_shim_nao_se_instala() {
        let dir = std::env::temp_dir().join(format!("tyba-shim-off-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let rc = dir.join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).expect("rc");
        let script = format!(
            "source {rc}\ntype -t claude || echo SEM-FUNCAO\n",
            rc = rc.display()
        );
        let home = tempfile::tempdir().expect("home");
        let out = isolated_interactive_shell("bash", home.path())
            .env_remove("TYBA_BIN")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .expect("stdin")
                    .write_all(script.as_bytes())?;
                child.wait_with_output()
            });
        let Ok(out) = out else {
            std::fs::remove_dir_all(&dir).ok();
            return;
        };
        let texto = String::from_utf8_lossy(&out.stdout).to_string();
        std::fs::remove_dir_all(&dir).ok();
        assert!(
            !texto.contains("function"),
            "sem TYBA_BIN o shim se instalou assim mesmo: {texto:?}"
        );
    }

    // --- Shim v2 (canal shim↔core, tech-spec §6): bare `claude` gateia,
    // `claude <args>` cai cru --------------------------------------------

    /// Um `bash`/`zsh` interativo que não lê rc nenhum de quem roda a suíte.
    /// O rc do dono pode ter a sua própria função `claude` (que passa na
    /// frente do stub) ou mudar o que `type` imprime; o teste dá `source` à
    /// mão no rc que quer provar. Por isso: `HOME` e `ZDOTDIR` em `home`
    /// (vazio), bash com `--norc`, e sem `BASH_ENV`/`ENV` herdados.
    #[cfg(unix)]
    fn isolated_interactive_shell(shell: &str, home: &Path) -> std::process::Command {
        let mut cmd = std::process::Command::new(shell);
        if shell == "bash" {
            cmd.arg("--norc");
        }
        cmd.arg("-i")
            .env("HOME", home)
            .env("ZDOTDIR", home)
            .env_remove("BASH_ENV")
            .env_remove("ENV");
        cmd
    }

    /// Roda um shell interativo de verdade (`bash -i`/`zsh -i`) com o script
    /// dado no stdin. `None` quando o binário do shell não existe nesta
    /// máquina — o chamador decide se isso é "pula o teste" (zsh pode faltar)
    /// ou um erro (bash é obrigatório).
    #[cfg(unix)]
    fn run_interactive_shell(
        shell: &str,
        extra_path: &Path,
        script: &str,
        envs: &[(&str, &str)],
    ) -> Option<String> {
        let home = tempfile::tempdir().ok()?;
        let mut cmd = isolated_interactive_shell(shell, home.path());
        cmd.env_remove("TYBA_WRAPPER_DIR")
            .env_remove("TYBA_REAL_CLAUDE")
            .env_remove("TYBA_REAL_CODEX")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    extra_path.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .expect("stdin")
                    .write_all(script.as_bytes())?;
                child.wait_with_output()
            })
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Um par de stubs (`claude`, `tyba`) num diretório privado de teste. O
    /// stub `tyba` só entende `_jail`: registra a chamada em `$TYBA_BIN_LOG`
    /// e faz o MESMO que o binário de verdade faria no caminho feliz — `exec`
    /// do claude de verdade (o stub irmão, por caminho absoluto, nunca pelo
    /// PATH, onde o wrapper do TYBA pode estar na frente) com os args que
    /// vieram depois de `--` — para que o teste prove a cadeia inteira, não só
    /// o primeiro salto.
    #[cfg(unix)]
    fn write_shim_v2_stubs() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("dir de stubs");

        let claude = dir.path().join("claude");
        crate::test_exec::write_exec(&claude, 0o755, "#!/bin/sh\necho STUB-RODOU \"$@\"\n");

        let tyba = dir.path().join("tyba");
        crate::test_exec::write_exec(
            &tyba,
            0o755,
            "#!/bin/sh\n\
             [ \"$1\" = \"_jail\" ] || exit 1\n\
             echo \"TYBA-BIN-CALLED $*\" >> \"$TYBA_BIN_LOG\"\n\
             shift\n\
             [ \"$1\" = \"--\" ] && shift\n\
             exec \"${0%/*}/claude\" \"$@\"\n",
        );

        let bin_path = dir.path().to_path_buf();
        (dir, bin_path)
    }

    /// Troca o stub `claude` por um que sai com `code` — simula o claude
    /// HOSPEDADO terminando com erro (o `exec` do `tyba _jail` faz o status
    /// dele ser o status que a shell vê).
    #[cfg(unix)]
    fn make_stub_claude_exit_with(bin_path: &Path, code: i32) {
        let claude = bin_path.join("claude");
        crate::test_exec::write_exec(
            &claude,
            0o755,
            format!("#!/bin/sh\necho STUB-RODOU \"$@\"\nexit {code}\n"),
        );
    }

    /// Stubs do shim do codex: `codex` de verdade e um `tyba` que só aceita
    /// `_codex`, registra a chamada e passa para o stub.
    #[cfg(unix)]
    fn write_codex_shim_stubs() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("dir de stubs");
        let codex = dir.path().join("codex");
        crate::test_exec::write_exec(&codex, 0o755, "#!/bin/sh\necho STUB-CODEX \"$@\"\n");
        let tyba = dir.path().join("tyba");
        crate::test_exec::write_exec(
            &tyba,
            0o755,
            "#!/bin/sh\n\
             [ \"$1\" = \"_codex\" ] || exit 1\n\
             echo \"TYBA-BIN-CALLED $*\" >> \"$TYBA_BIN_LOG\"\n\
             shift\n\
             [ \"$1\" = \"--\" ] && shift\n\
             exec \"${0%/*}/codex\" \"$@\"\n",
        );
        let bin = dir.path().to_path_buf();
        (dir, bin)
    }

    /// `codex` digitado passa por `tyba _codex -- <args>` em bash e zsh;
    /// caminho absoluto e `command codex` (sem o wrapper no PATH) pulam.
    #[test]
    #[cfg(unix)]
    fn typed_codex_goes_through_tyba_codex_in_bash_and_zsh() {
        for (shell, rc_body) in [("bash", TYBA_BASH_RC), ("zsh", TYBA_ZSH_RC)] {
            if std::process::Command::new(shell)
                .arg("--version")
                .output()
                .is_err()
            {
                continue;
            }
            let (dir, bin) = write_codex_shim_stubs();
            let rc = dir.path().join("rc.sh");
            std::fs::write(&rc, rc_body).unwrap();
            let tyba = bin.join("tyba");
            let log = dir.path().join("tyba-bin.log");
            let codex = bin.join("codex");
            let script = format!(
                "source {}\ncodex exec 'faz x'\n{} --version\ncommand codex --help\n",
                rc.display(),
                codex.display()
            );
            let out = run_interactive_shell(
                shell,
                &bin,
                &script,
                &[
                    ("TYBA_BIN", tyba.to_str().unwrap()),
                    ("TYBA_BIN_LOG", log.to_str().unwrap()),
                ],
            );
            let Some(texto) = out else { continue };
            let calls = std::fs::read_to_string(&log).unwrap_or_default();
            assert_eq!(
                calls.lines().collect::<Vec<_>>(),
                ["TYBA-BIN-CALLED _codex -- exec faz x"],
                "{shell}: só o codex digitado passa pelo TYBA: {calls:?}"
            );
            assert!(
                texto.contains("STUB-CODEX exec faz x"),
                "{shell}: {texto:?}"
            );
            assert!(texto.contains("STUB-CODEX --version"), "{shell}: {texto:?}");
            assert!(texto.contains("STUB-CODEX --help"), "{shell}: {texto:?}");
        }
    }

    /// O wrapper `codex` no PATH (scripts, `command codex`): com o TYBA, vai a
    /// `tyba _codex`; sem ele, acha o codex de verdade pulando a si mesmo.
    #[test]
    #[cfg(unix)]
    fn codex_wrapper_routes_to_tyba_or_the_real_binary() {
        let (dir, bin) = write_codex_shim_stubs();
        let wrapper_dir = dir.path().join("wrapper");
        std::fs::create_dir_all(&wrapper_dir).unwrap();
        let wrapper = wrapper_dir.join("codex");
        crate::test_exec::write_exec(&wrapper, 0o755, TYBA_CODEX_WRAPPER);
        let log = dir.path().join("tyba-bin.log");
        let path = format!("{}:{}:/usr/bin:/bin", wrapper_dir.display(), bin.display());
        let run = |with_tyba: bool| {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c")
                .arg("codex a b")
                .env("PATH", &path)
                .env("TYBA_BIN_LOG", &log)
                .env_remove("TYBA_REAL_CODEX");
            if with_tyba {
                cmd.env("TYBA_BIN", bin.join("tyba"));
            } else {
                cmd.env_remove("TYBA_BIN");
            }
            String::from_utf8_lossy(&cmd.output().unwrap().stdout).into_owned()
        };
        assert!(run(true).contains("STUB-CODEX a b"));
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("TYBA-BIN-CALLED _codex -- a b"));
        std::fs::remove_file(&log).unwrap();
        assert!(
            run(false).contains("STUB-CODEX a b"),
            "sem o TYBA, o codex de verdade"
        );
        assert!(!log.exists(), "sem o TYBA, nada passa por ele");
    }

    /// Item 26: `claude` puro, sem argumento nenhum, gateia — chama
    /// `"$TYBA_BIN" _jail`, nunca `command claude` direto.
    #[test]
    #[cfg(unix)]
    fn bare_claude_routes_through_tyba_jail_not_the_real_binary() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");

        let script = format!("source {}\nclaude\n", rc.display());
        let out = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };
        let bin_log_body = std::fs::read_to_string(&bin_log).unwrap_or_default();

        assert!(
            bin_log_body.contains("TYBA-BIN-CALLED _jail"),
            "`claude` sem args deveria ter chamado `$TYBA_BIN _jail`: log={bin_log_body:?} stdout={texto:?}"
        );
        assert!(
            texto.contains("STUB-RODOU"),
            "a cadeia tyba _jail -> claude deveria ter chegado ao binário real: {texto:?}"
        );
    }

    /// M6-A (substitui o item 27): `claude <args>` também passa pelo
    /// `$TYBA_BIN _jail`, com os args depois de `--`, um por argumento —
    /// quem decide o caminho é o `_jail`, não a shell.
    #[test]
    #[cfg(unix)]
    fn claude_with_args_goes_through_tyba_jail_with_args_after_double_dash() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");

        let script = format!("source {}\nclaude --resume alfa\n", rc.display());
        let out = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };

        let bin_log_body = std::fs::read_to_string(&bin_log).unwrap_or_default();
        assert!(
            bin_log_body.contains("TYBA-BIN-CALLED _jail -- --resume alfa"),
            "`claude --resume alfa` deveria ter passado por `$TYBA_BIN _jail --`: {bin_log_body:?}"
        );
        assert!(
            texto.contains("STUB-RODOU --resume alfa"),
            "os args chegam intactos ao fim da cadeia: {texto:?}"
        );
    }

    /// Item 28: sem `exec` — o processo do shell nunca é substituído, e o
    /// pane continua vivo depois do agente sair. Prova comportamental: o
    /// script CONTINUA rodando depois de `claude`, no MESMO `$$` — se o
    /// shim tivesse feito `exec "$TYBA_BIN" _jail`, o interpretador teria
    /// sido substituído e a linha seguinte do script jamais rodaria.
    #[test]
    #[cfg(unix)]
    fn the_shim_never_execs_the_shell_survives_to_run_more_commands() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");

        let script = format!(
            "source {}\necho BEFORE:$$\nclaude\necho AFTER:$$\n",
            rc.display()
        );
        let out = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };

        // Os hooks OSC 133/633 prefixam a MESMA linha antes do texto ecoado
        // (terminam em BEL, não em `\n`), então `BEFORE:<pid>` não começa a
        // linha — precisa procurar a substring em qualquer posição.
        fn pid_after<'a>(texto: &'a str, marker: &str) -> Option<&'a str> {
            let start = texto.find(marker)? + marker.len();
            let rest = &texto[start..];
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            (end > 0).then(|| &rest[..end])
        }

        let before = pid_after(&texto, "BEFORE:");
        let after = pid_after(&texto, "AFTER:");
        assert!(
            before.is_some() && before == after,
            "o pane não sobreviveu ao shim — o shell deveria continuar com o MESMO $$ depois de `claude`: {texto:?}"
        );
    }

    /// Item 29: `TYBA_BIN` inalcançável (arquivo sumiu, permissão, etc.) —
    /// mesmo assim `claude` puro roda o binário de verdade. Fail-open não é
    /// só "sem TYBA_BIN setado" (esse caso já desliga o shim inteiro, testado
    /// em `sem_o_binario_do_tyba_o_shim_nao_se_instala`); é também "TYBA_BIN
    /// setado mas quebrado" — um terminal que se recusa a rodar o que foi
    /// digitado está quebrado, e isso vale também quando o próprio
    /// lançador falha.
    #[test]
    #[cfg(unix)]
    fn an_unreachable_tyba_bin_still_falls_open_to_the_real_binary() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();

        let script = format!("source {}\nclaude\n", rc.display());
        let out = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[("TYBA_BIN", "/tyba/nao/existe/neste/caminho")],
        );
        let Some(texto) = out else { return };

        assert!(
            texto.contains("STUB-RODOU"),
            "`$TYBA_BIN` inalcançável deveria cair para o binário real, não travar o terminal: {texto:?}"
        );
    }

    /// Um claude HOSPEDADO que sai com código diferente de zero (erro,
    /// Ctrl-C, crash) NUNCA relança o binário cru. `tyba _jail` dá `exec` na
    /// cadeia hospedada, então o status que volta pra shell é o do claude
    /// hospedado — o shim antigo (`"$TYBA_BIN" _jail || command claude`)
    /// lia esse status como "o lançador falhou" e subia um segundo claude
    /// cru, sem os hooks do TYBA, sem ninguém ter digitado nada. A prova: o stub
    /// roda UMA vez, e o status de saída chega intacto à shell.
    #[test]
    #[cfg(unix)]
    fn a_hosted_claude_exiting_nonzero_never_relaunches_the_raw_binary() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");
        make_stub_claude_exit_with(&bin_path, 3);

        let script = format!("source {}\nclaude\necho RC:$?\n", rc.display());
        let out = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };
        let bin_log_body = std::fs::read_to_string(&bin_log).unwrap_or_default();

        assert_eq!(
            bin_log_body.lines().count(),
            1,
            "`$TYBA_BIN _jail` deveria ter sido chamado exatamente uma vez: {bin_log_body:?}"
        );
        assert_eq!(
            texto.matches("STUB-RODOU").count(),
            1,
            "o claude hospedado saiu com erro e o shim relançou um claude CRU (sem hooks): {texto:?}"
        );
        assert!(
            texto.contains("RC:3"),
            "o status do claude hospedado deveria chegar intacto à shell: {texto:?}"
        );
    }

    /// O mesmo em zsh: status diferente de zero do hospedado não vira um
    /// segundo claude cru. Pula em silêncio sem zsh na máquina.
    #[test]
    #[cfg(unix)]
    fn zsh_hosted_claude_exiting_nonzero_never_relaunches_the_raw_binary() {
        if std::process::Command::new("zsh")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_ZSH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");
        make_stub_claude_exit_with(&bin_path, 3);

        let script = format!("source {}\nclaude\necho RC:$?\n", rc.display());
        let out = run_interactive_shell(
            "zsh",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };

        assert_eq!(texto.matches("STUB-RODOU").count(), 1, "{texto:?}");
        assert!(texto.contains("RC:3"), "{texto:?}");
    }

    /// Item 30 (M6-A): em zsh, `claude` com ou sem args passa pelo `_jail`;
    /// `command claude` sem o wrapper no PATH pula a função. Pula em silêncio
    /// quando zsh não está instalado na máquina.
    #[test]
    #[cfg(unix)]
    fn zsh_mirrors_the_same_bare_vs_args_routing() {
        if std::process::Command::new("zsh")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let (dir, bin_path) = write_shim_v2_stubs();
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_ZSH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");

        let script = format!(
            "source {}\nclaude\ncommand claude direto\nclaude com args\n",
            rc.display()
        );
        let out = run_interactive_shell(
            "zsh",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
        );
        let Some(texto) = out else { return };
        let bin_log_body = std::fs::read_to_string(&bin_log).unwrap_or_default();

        assert_eq!(
            bin_log_body.lines().count(),
            2,
            "`claude` e `claude com args` passam por `$TYBA_BIN _jail`: {bin_log_body:?}"
        );
        assert!(bin_log_body.contains("TYBA-BIN-CALLED _jail -- com args"));
        assert!(texto.contains("STUB-RODOU"));
        assert!(texto.contains("STUB-RODOU direto"));
        assert!(texto.contains("STUB-RODOU com args"));
    }

    /// M6-A: toda forma de chamar `claude` chega ao `_jail` com os args um
    /// por um, nos dois shells — inclusive argumento com espaço e
    /// metacaractere, que não pode ser reinterpretado pela shell.
    #[test]
    #[cfg(unix)]
    fn every_claude_form_reaches_tyba_jail_with_args_verbatim() {
        for (shell, rc_body) in [("bash", TYBA_BASH_RC), ("zsh", TYBA_ZSH_RC)] {
            if std::process::Command::new(shell)
                .arg("--version")
                .output()
                .is_err()
            {
                continue;
            }
            let (dir, bin_path) = write_shim_v2_stubs();
            let rc = dir.path().join("rc.sh");
            std::fs::write(&rc, rc_body).unwrap();
            let tyba_bin = bin_path.join("tyba");
            let bin_log = dir.path().join("tyba-bin.log");
            let script = format!(
                "source {}
claude
claude -c
claude --resume 11111111-2222-3333-4444-555555555555
claude -p 'a; echo PWNED $(id)'
claude --version
claude mcp list
",
                rc.display()
            );
            let Some(texto) = run_interactive_shell(
                shell,
                &bin_path,
                &script,
                &[
                    ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                    ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
                ],
            ) else {
                continue;
            };
            let log = std::fs::read_to_string(&bin_log).unwrap_or_default();
            for expected in [
                "TYBA-BIN-CALLED _jail --\n",
                "TYBA-BIN-CALLED _jail -- -c\n",
                "TYBA-BIN-CALLED _jail -- --resume 11111111-2222-3333-4444-555555555555\n",
                "TYBA-BIN-CALLED _jail -- -p a; echo PWNED $(id)\n",
                "TYBA-BIN-CALLED _jail -- --version\n",
                "TYBA-BIN-CALLED _jail -- mcp list\n",
            ] {
                assert!(
                    log.contains(expected),
                    "{shell}: faltou {expected:?} em {log:?}"
                );
            }
            assert!(
                !texto.contains("PWNED uid"),
                "{shell}: o prompt foi interpretado pela shell: {texto:?}"
            );
            assert!(
                texto.contains("STUB-RODOU -p a; echo PWNED $(id)"),
                "{shell}: {texto:?}"
            );
        }
    }

    /// Fatia 4 do Orbit + agente livre: a função `codex` leva os args um por
    /// um ao `$TYBA_BIN`. No shell de um nó Terminal (`TYBA_ORBIT_TERMINAL=1`)
    /// por `_jail-codex --` (o core dá as ferramentas do Orbit); em todo outro
    /// shell por `_codex --` (o hook pre-push). Nos dois shells.
    #[test]
    #[cfg(unix)]
    fn codex_goes_through_the_core_only_in_an_orbit_terminal() {
        for (shell, rc_body) in [("bash", TYBA_BASH_RC), ("zsh", TYBA_ZSH_RC)] {
            if std::process::Command::new(shell)
                .arg("--version")
                .output()
                .is_err()
            {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let codex = dir.path().join("codex");
            crate::test_exec::write_exec(&codex, 0o755, "#!/bin/sh\necho CODEX-RODOU \"$@\"\n");
            let tyba = dir.path().join("tyba");
            crate::test_exec::write_exec(
                &tyba,
                0o755,
                "#!/bin/sh\n\
                 case \"$1\" in _jail-codex|_codex) ;; *) exit 1 ;; esac\n\
                 echo \"TYBA-BIN-CALLED $*\" >> \"$TYBA_BIN_LOG\"\n\
                 shift\n\
                 [ \"$1\" = \"--\" ] && shift\n\
                 exec \"${0%/*}/codex\" \"$@\"\n",
            );
            let rc = dir.path().join("rc.sh");
            std::fs::write(&rc, rc_body).unwrap();
            let bin_log = dir.path().join("tyba-bin.log");
            let script = format!(
                "source {}\ntype codex | head -1\ncodex\ncodex resume --last\ncodex -m x 'a; echo PWNED $(id)'\n",
                rc.display()
            );

            for terminal in [true, false] {
                let _ = std::fs::remove_file(&bin_log);
                let mut envs = vec![
                    ("TYBA_BIN", tyba.to_str().unwrap()),
                    ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
                    ("LC_ALL", "C"),
                ];
                if terminal {
                    envs.push(("TYBA_ORBIT_TERMINAL", "1"));
                }
                let Some(texto) = run_interactive_shell(shell, dir.path(), &script, &envs) else {
                    continue;
                };
                let log = std::fs::read_to_string(&bin_log).unwrap_or_default();
                assert!(
                    texto.contains("CODEX-RODOU resume --last")
                        && texto.contains("CODEX-RODOU -m x a; echo PWNED $(id)")
                        && !texto.contains("PWNED uid"),
                    "{shell} terminal={terminal}: {texto:?}"
                );
                // bash: "codex is a function"; zsh: "codex is a shell function".
                assert!(
                    texto.contains("codex is a function")
                        || texto.contains("codex is a shell function"),
                    "{shell}: {texto:?}"
                );
                let mode = if terminal { "_jail-codex" } else { "_codex" };
                for expected in [
                    format!("TYBA-BIN-CALLED {mode} --\n"),
                    format!("TYBA-BIN-CALLED {mode} -- resume --last\n"),
                    format!("TYBA-BIN-CALLED {mode} -- -m x a; echo PWNED $(id)\n"),
                ] {
                    assert!(
                        log.contains(&expected),
                        "{shell} terminal={terminal}: faltou {expected:?} em {log:?}"
                    );
                }
            }
        }
    }

    /// M6-A: com o wrapper do TYBA no PATH, `command claude` (o que scripts e
    /// Makefiles fazem) também passa pelo `_jail`.
    #[test]
    #[cfg(unix)]
    fn the_rc_puts_the_wrapper_first_so_command_claude_is_caught() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let wrapper_dir = dir.path().join("wrapper");
        std::fs::create_dir(&wrapper_dir).unwrap();
        let wrapper = wrapper_dir.join("claude");
        crate::test_exec::write_exec(&wrapper, 0o700, TYBA_CLAUDE_WRAPPER);
        let rc = dir.path().join("rc.sh");
        std::fs::write(&rc, TYBA_BASH_RC).unwrap();
        let tyba_bin = bin_path.join("tyba");
        let bin_log = dir.path().join("tyba-bin.log");
        let script = format!(
            "source {}
command claude via-command
sh -c 'claude via-script'
",
            rc.display()
        );
        let Some(texto) = run_interactive_shell(
            "bash",
            &bin_path,
            &script,
            &[
                ("TYBA_BIN", tyba_bin.to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
                ("TYBA_WRAPPER_DIR", wrapper_dir.to_str().unwrap()),
            ],
        ) else {
            return;
        };
        let log = std::fs::read_to_string(&bin_log).unwrap_or_default();
        assert!(log.contains("_jail -- via-command"), "{log:?} / {texto:?}");
        assert!(log.contains("_jail -- via-script"), "{log:?} / {texto:?}");
    }

    /// CLI remota (fatia 5): no shell de login, o `tyba` que o pane acha é
    /// o da pasta do wrapper, mesmo com o rc do dono pondo `~/.local/bin`
    /// (com outro `tyba`) na frente do `PATH` — no bash pelo `.bashrc` (o rc
    /// do TYBA roda depois) e no zsh pelo `.zlogin` (que roda DEPOIS do rc;
    /// o wrapper volta para a frente no primeiro prompt). Shell ausente pula.
    #[test]
    #[cfg(unix)]
    fn the_wrapper_dir_beats_a_local_bin_the_login_rc_puts_first() {
        let exe = |p: &Path, body: &str| crate::test_exec::write_exec(p, 0o700, body);
        for shell in ["bash", "zsh"] {
            if std::process::Command::new(shell)
                .arg("--version")
                .output()
                .is_err()
            {
                continue;
            }
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let local_bin = home.join(".local/bin");
            std::fs::create_dir_all(&local_bin).unwrap();
            exe(&local_bin.join("tyba"), "#!/bin/sh\necho LOCAL\n");
            let wrapper = tmp.path().join("wrapper");
            std::fs::create_dir(&wrapper).unwrap();
            for name in ["claude", "tyba"] {
                exe(&wrapper.join(name), "#!/bin/sh\necho WRAPPER\n");
            }
            // Fixture sintética: o rc de login do "dono" põe o `~/.local/bin`
            // na frente, depois de tudo o que roda antes dele.
            let prepend = "export PATH=\"$HOME/.local/bin:$PATH\"\n";
            std::fs::write(home.join(".bashrc"), prepend).unwrap();
            std::fs::write(home.join(".zshrc"), prepend).unwrap();
            std::fs::write(home.join(".zlogin"), prepend).unwrap();
            let mut cmd = std::process::Command::new(shell);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &home)
                .env("TERM", "dumb")
                .env("TYBA_BIN", "/bin/sh")
                .env("TYBA_WRAPPER_DIR", &wrapper);
            if shell == "zsh" {
                let zdot = tmp.path().join("zdot");
                create_private_dir(&zdot).unwrap();
                write_zsh_integration_in(&zdot).unwrap();
                cmd.args(["-l", "-i"])
                    .env("ZDOTDIR", &zdot)
                    .env("TYBA_USER_ZDOTDIR", &home);
            } else {
                let rc = tmp.path().join("tyba-bash-rc.sh");
                std::fs::write(&rc, TYBA_BASH_RC).unwrap();
                cmd.arg("--rcfile")
                    .arg(&rc)
                    .arg("-i")
                    .env("TYBA_LOGIN_SHELL", "1");
            }
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().unwrap();
            {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(b"echo \"<<$(tyba)>>\"\nexit\n")
                    .unwrap();
            }
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(text.contains("<<WRAPPER>>"), "{shell}: {text:?}");
        }
    }

    /// Com GLOB_SUBST no rc do dono, a pasta do wrapper segue literal ao
    /// voltar para a frente: uma pasta com `*` no nome não leva junto as
    /// outras pastas do PATH que o padrão casaria (revisão do ede81d94).
    #[cfg(unix)]
    #[test]
    fn the_wrapper_dir_is_literal_even_with_glob_subst() {
        if std::process::Command::new("zsh")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let exe = |p: &Path, body: &str| crate::test_exec::write_exec(p, 0o700, body);
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let wrapper = tmp.path().join("w*");
        std::fs::create_dir(&wrapper).unwrap();
        for name in ["claude", "tyba"] {
            exe(&wrapper.join(name), "#!/bin/sh\necho WRAPPER\n");
        }
        let other = tmp.path().join("wother");
        std::fs::create_dir(&other).unwrap();
        exe(&other.join("other-tool"), "#!/bin/sh\necho OTHER\n");
        // Fixture sintética: o rc do "dono" liga GLOB_SUBST.
        std::fs::write(home.join(".zshrc"), "setopt GLOB_SUBST\n").unwrap();
        let zdot = tmp.path().join("zdot");
        create_private_dir(&zdot).unwrap();
        write_zsh_integration_in(&zdot).unwrap();
        let mut child = std::process::Command::new("zsh")
            .args(["-l", "-i"])
            .env_clear()
            .env("PATH", format!("/usr/bin:/bin:{}", other.display()))
            .env("HOME", &home)
            .env("TERM", "dumb")
            .env("TYBA_BIN", "/bin/sh")
            .env("TYBA_WRAPPER_DIR", &wrapper)
            .env("ZDOTDIR", &zdot)
            .env("TYBA_USER_ZDOTDIR", &home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                // O gancho chamado à mão (o primeiro precmd, sem fingir um TTY).
                .write_all(b"echo \"[[$+functions[__tyba_wrapper_first]]]\"\n__tyba_wrapper_first\necho \"<<$(tyba)|$(other-tool)>>\"\nexit\n")
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("[[1]]"), "o gancho existe: {text:?}");
        assert!(text.contains("<<WRAPPER|OTHER>>"), "{text:?}");
    }

    /// Roda o wrapper direto, com `PATH`/env controlados.
    #[cfg(unix)]
    fn run_wrapper(
        wrapper: &Path,
        path: &str,
        envs: &[(&str, &str)],
        args: &[&str],
    ) -> (i32, String) {
        let mut cmd = std::process::Command::new(wrapper);
        cmd.args(args)
            .env_clear()
            .env("PATH", path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("wrapper roda");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// M6-A: o wrapper nunca chama a si mesmo. Sem `tyba`, executa o claude
    /// de verdade — pelo caminho resolvido ou pelo PATH pulando o próprio
    /// diretório — com os args intactos; sem nenhum, sai com 127 em vez de
    /// entrar em loop.
    #[test]
    #[cfg(unix)]
    fn the_wrapper_never_recurses_into_itself() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let wrapper_dir = dir.path().join("wrapper");
        std::fs::create_dir(&wrapper_dir).unwrap();
        let wrapper = wrapper_dir.join("claude");
        crate::test_exec::write_exec(&wrapper, 0o700, TYBA_CLAUDE_WRAPPER);
        let wrapper_s = wrapper.to_str().unwrap();
        let wrapper_dir_s = wrapper_dir.to_str().unwrap();
        let real = bin_path.join("claude");

        // TYBA_REAL_CLAUDE apontando para o PRÓPRIO wrapper, e o wrapper
        // primeiro no PATH: pula os dois e acha o claude de verdade depois.
        let path = format!("{wrapper_dir_s}:{}:/usr/bin:/bin", bin_path.display());
        let (code, out) = run_wrapper(
            &wrapper,
            &path,
            &[("TYBA_REAL_CLAUDE", wrapper_s)],
            &["-p", "a b; $(x)"],
        );
        assert_eq!(code, 0, "{out:?}");
        assert!(out.contains("STUB-RODOU -p a b; $(x)"), "{out:?}");

        // Caminho resolvido válido vence o PATH.
        let (code, out) = run_wrapper(
            &wrapper,
            &format!("{wrapper_dir_s}:/usr/bin:/bin"),
            &[("TYBA_REAL_CLAUDE", real.to_str().unwrap())],
            &["-c"],
        );
        assert_eq!(code, 0);
        assert!(out.contains("STUB-RODOU -c"), "{out:?}");

        // Só o wrapper existe: 127, nunca loop.
        let (code, _) = run_wrapper(
            &wrapper,
            &format!("{wrapper_dir_s}:/usr/bin:/bin"),
            &[],
            &[],
        );
        assert_eq!(code, 127);
    }

    /// M6-A: com o `tyba` disponível, o wrapper só repassa para `_jail --`.
    #[test]
    #[cfg(unix)]
    fn the_wrapper_hands_every_call_to_tyba_jail() {
        let (dir, bin_path) = write_shim_v2_stubs();
        let wrapper_dir = dir.path().join("wrapper");
        std::fs::create_dir(&wrapper_dir).unwrap();
        let wrapper = wrapper_dir.join("claude");
        crate::test_exec::write_exec(&wrapper, 0o700, TYBA_CLAUDE_WRAPPER);
        let bin_log = dir.path().join("tyba-bin.log");
        let path = format!("{}:/usr/bin:/bin", bin_path.display());
        let (code, out) = run_wrapper(
            &wrapper,
            &path,
            &[
                ("TYBA_BIN", bin_path.join("tyba").to_str().unwrap()),
                ("TYBA_BIN_LOG", bin_log.to_str().unwrap()),
            ],
            &["--resume", "x y"],
        );
        assert_eq!(code, 0);
        let log = std::fs::read_to_string(&bin_log).unwrap_or_default();
        assert!(
            log.contains("TYBA-BIN-CALLED _jail -- --resume x y"),
            "{log:?}"
        );
        assert!(out.contains("STUB-RODOU --resume x y"), "{out:?}");
    }

    #[test]
    #[cfg(unix)]
    fn the_wrapper_dir_is_private_and_the_wrapper_executable() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = write_agent_wrapper().expect("wrapper");
        let meta = std::fs::metadata(&dir).unwrap();
        assert_eq!(meta.uid(), unsafe { libc::getuid() });
        assert_eq!(
            meta.mode() & 0o077,
            0,
            "dir do wrapper fechado para os outros"
        );
        let wrapper = std::fs::metadata(dir.join("claude")).unwrap();
        assert_eq!(wrapper.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            std::fs::read_to_string(dir.join("claude")).unwrap(),
            TYBA_CLAUDE_WRAPPER
        );
    }

    /// O hook do bash roda de verdade, num bash interativo.
    ///
    /// A lógica não dá para verificar lendo o arquivo: o que quebrava era o
    /// `history 1` devolver o comando ANTERIOR quando o bash não guarda o atual
    /// (`HISTCONTROL=ignorespace`), e isso só aparece executando.
    #[test]
    #[cfg(unix)]
    fn bash_hook_marca_comando_iniciado_por_espaco() {
        // Escreve o rc DIRETO da constante, num caminho exclusivo.
        //
        // Sem passar por `write_bash_integration`: ele grava num diretório fixo
        // por uid, e dois testes chamando em paralelo disputam o mesmo arquivo —
        // passa isolado e quebra em conjunto.
        let rc = std::env::temp_dir().join(format!("tyba-rc-{}.sh", uuid::Uuid::new_v4()));
        std::fs::write(&rc, TYBA_BASH_RC).expect("escrever rc");
        // `__tyba_esc` vira um eco: o que interessa é O QUE o hook emitiria.
        let script = format!(
            r#"
HISTCONTROL=ignorespace
source {rc}
__tyba_esc() {{ printf 'ESC[%s]\n' "$1"; }}
__tyba_at_prompt=1
echo alpha
 echo secreto
echo beta
"#,
            rc = rc.display()
        );
        let home = tempfile::tempdir().expect("home");
        let out = isolated_interactive_shell("bash", home.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .expect("stdin")
                    .write_all(script.as_bytes())?;
                child.wait_with_output()
            });
        let Ok(out) = out else {
            std::fs::remove_file(&rc).ok();
            // Sem bash utilizável, o teste não tem o que afirmar.
            return;
        };
        std::fs::remove_file(&rc).ok();
        // O hook emite o comando em BASE64 — decodificar é parte de ler o que
        // ele mandou, e o espaço à esquerda só sobrevive assim.
        use base64::Engine as _;
        let text = String::from_utf8_lossy(&out.stdout);
        let emitidos: Vec<String> = text
            .lines()
            .filter_map(|l| l.split("633;E;").nth(1))
            .filter_map(|rest| rest.split(']').next())
            .filter_map(|b64| {
                base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .ok()
            })
            .map(|raw| String::from_utf8_lossy(&raw).into_owned())
            .collect();
        if emitidos.is_empty() {
            // bash sem histórico interativo (algumas jaulas de CI) — nada a afirmar.
            return;
        }
        let secreto = emitidos.iter().find(|c| c.contains("secreto"));
        assert_eq!(
            secreto.map(String::as_str),
            Some(" echo secreto"),
            "o espaco a esquerda e o sinal de `ignorespace` e precisa chegar ao core inteiro; sem ele o hook reportava o comando ANTERIOR: {emitidos:?}"
        );
        assert!(
            emitidos.iter().any(|c| c == "echo alpha"),
            "comando normal segue sem espaco: {emitidos:?}"
        );
    }

    #[test]
    fn expand_home_handles_tilde_variants() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_home(Path::new("~")), PathBuf::from(&home));
        assert_eq!(
            expand_home(Path::new("~/projects/x")),
            PathBuf::from(&home).join("projects/x")
        );
        assert_eq!(
            expand_home(Path::new("/abs/path")),
            PathBuf::from("/abs/path")
        );
        assert_eq!(expand_home(Path::new("~user/x")), PathBuf::from("~user/x"));
    }

    #[test]
    fn resolve_cwd_falls_back_to_home_when_missing_or_invalid() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert_eq!(resolve_cwd(None), home);
        assert_eq!(
            resolve_cwd(Some(Path::new("~/definitely-not-a-real-dir-xyz"))),
            home
        );
        let tmp = std::env::temp_dir();
        assert_eq!(resolve_cwd(Some(&tmp)), tmp);
        assert_eq!(resolve_cwd(Some(Path::new("~"))), home);
    }

    #[test]
    fn legacy_awaiting_input_json_defaults_to_reply() {
        let status: SessionStatus =
            serde_json::from_str(r#"{"state":"awaiting_input","hint":"npm test"}"#).unwrap();
        assert!(matches!(
            status,
            SessionStatus::AwaitingInput {
                hint: Some(_),
                reason: AwaitingReason::Reply
            }
        ));
    }

    #[test]
    fn legacy_idle_json_defaults_to_no_summary() {
        let status: SessionStatus = serde_json::from_str(r#"{"state":"idle"}"#).unwrap();
        assert_eq!(status, SessionStatus::Idle { summary: None });
    }

    #[test]
    fn awaiting_reason_round_trips() {
        let status = SessionStatus::AwaitingInput {
            hint: Some("git push".into()),
            reason: AwaitingReason::Approval,
        };
        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains(r#""reason":"approval""#));
        let back: SessionStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back, status);
    }

    #[test]
    fn prompt_nativo_serializa_como_native_prompt() {
        let status = SessionStatus::AwaitingInput {
            hint: Some("cargo test".into()),
            reason: AwaitingReason::NativePrompt,
        };
        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains(r#""reason":"native_prompt""#), "{json}");
        let back: SessionStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(back, status);
        assert!(status.wants_attention());
    }

    #[test]
    fn redacted_scrubs_hint_and_failure_reason() {
        let hint = SessionStatus::AwaitingInput {
            hint: Some("export KEY=sk-abcdef1234567890ABCDEFghijkl".into()),
            reason: AwaitingReason::Approval,
        }
        .redacted();
        let SessionStatus::AwaitingInput {
            hint: Some(hint), ..
        } = hint
        else {
            panic!("variante preservada");
        };
        assert!(!hint.contains("sk-abcdef"));
        assert!(hint.contains(redact::REDACTION_MARK));

        let failed = SessionStatus::Failed {
            reason: "token AKIAIOSFODNN7EXAMPLE vazou".into(),
        }
        .redacted();
        let SessionStatus::Failed { reason } = failed else {
            panic!("variante preservada");
        };
        assert!(!reason.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn attention_follows_state_semantics() {
        assert!(SessionStatus::Idle { summary: None }.wants_attention());
        assert!(SessionStatus::AwaitingInput {
            hint: None,
            reason: AwaitingReason::Reply
        }
        .wants_attention());
        assert!(SessionStatus::Failed { reason: "x".into() }.wants_attention());
        assert!(!SessionStatus::Running.wants_attention());
        assert!(!SessionStatus::Exited { code: 0 }.wants_attention());
    }

    /// Antes o `restore` apagava a linha do shell morto — e com ela o cwd, que é
    /// justamente o que permite reabrir a sessão onde ela estava. Era isso que
    /// deixava o pane órfão e a tab vazia no reopen (#50). A linha agora sobrevive
    /// morta; quem a descarta é o `resume_startup`, conforme a pref.
    #[test]
    fn restore_keeps_the_dead_shell_and_its_cwd_for_the_reopen() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let shell = make(SessionKind::Shell, SessionStatus::Running);
        store.upsert_session(&shell).unwrap();

        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();

        let restored = manager.list();
        assert_eq!(restored.len(), 1);
        assert!(matches!(
            restored[0].status,
            SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
        ));
        assert_eq!(
            restored[0].cwd, shell.cwd,
            "sem o cwd não há como reabrir a sessão no mesmo lugar"
        );
        assert_eq!(manager.dead_sessions().len(), 1);
    }

    /// Gate do bloco 6: todo spawn da grade passa pelo `prepare_env`, que
    /// põe o token do pane — o `meta` que o boot usa para separar o PTY
    /// desta máquina do aberto por um TYBA de outra.
    #[test]
    fn every_grid_spawn_env_carries_the_pane_token() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let mut cmd = CommandBuilder::new("/bin/sh");
        manager.prepare_env(&mut cmd, SessionId::new_v4());
        let token = cmd.get_env("TYBA_PANE_TOKEN").expect("token do pane");
        assert_eq!(token.len(), 64);
    }

    /// Spike da proposta 13: o `prepare_env` reaplicado ao MESMO comando
    /// mantém o token (o app-server já o recebeu); comando novo ganha outro.
    #[test]
    fn prepare_env_keeps_the_token_of_a_command_it_already_prepared() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let id = SessionId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        manager.prepare_env(&mut cmd, id);
        let first = cmd.get_env("TYBA_PANE_TOKEN").unwrap().to_owned();
        manager.prepare_env(&mut cmd, id);
        assert_eq!(cmd.get_env("TYBA_PANE_TOKEN"), Some(first.as_os_str()));
        assert_eq!(
            manager.pane_tokens.lock().get(&id).map(String::as_str),
            first.to_str()
        );
        let mut fresh = CommandBuilder::new("/bin/sh");
        manager.prepare_env(&mut fresh, id);
        assert_ne!(fresh.get_env("TYBA_PANE_TOKEN"), Some(first.as_os_str()));
    }

    /// R2 bloco 6: a aba de host que o ⌘Q desanexou volta do banco viva e
    /// desligada (o processo segue lá), nunca como encerrada — e o banco não
    /// a regrava morta. A que já tinha saído segue encerrada e fica fora da
    /// volta.
    #[test]
    fn restore_brings_the_host_session_back_detached_not_dead() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let remote = |status| {
            make(
                SessionKind::Remote {
                    host_id: "h1".into(),
                },
                status,
            )
        };
        let alive = remote(SessionStatus::Running);
        let ended = remote(SessionStatus::Exited { code: 0 });
        store.upsert_session(&alive).unwrap();
        store.upsert_session(&ended).unwrap();

        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();

        let back = manager.get(alive.id).unwrap();
        assert_eq!(back.status, SessionStatus::Running);
        assert_eq!(back.connection, ConnectionState::Dropped);
        assert!(manager.dead_sessions().iter().all(|s| s.id != alive.id));
        assert_eq!(
            manager.detached_on_host(),
            vec![(alive.id, "h1".to_string())]
        );
        let row = store
            .load_sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.id == alive.id)
            .unwrap();
        assert_eq!(row.status, SessionStatus::Running, "o banco não a mata");
    }

    /// Gate do #499: a sessão aberta em outro TYBA (mesmo banco) nunca sai
    /// do banco por este app — o dono dela a religaria sem a linha e a
    /// mataria como órfã.
    #[test]
    fn disposing_a_session_open_in_another_tyba_keeps_its_row() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (theirs, ours) = (
            make(SessionKind::Shell, SessionStatus::Running),
            make(SessionKind::Shell, SessionStatus::Running),
        );
        store.upsert_session(&theirs).unwrap();
        store.upsert_session(&ours).unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        manager.set_elsewhere([theirs.id].into());
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());

        manager.dispose(&pool, theirs.id);
        manager.dispose(&pool, ours.id);
        let left: Vec<SessionId> = store
            .load_sessions()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(left, vec![theirs.id]);
        assert!(manager.get(theirs.id).is_none(), "sai da memória deste app");
    }

    /// Permissões do Mac: só shell e agente locais vivos entram, com o
    /// instante do spawn (`None` = religado ou sem marca).
    #[test]
    fn live_local_spawns_lists_only_live_local_processes() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let t = std::time::Instant::now();
        let shell = make(SessionKind::Shell, SessionStatus::Running);
        let reattached = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            SessionStatus::Running,
        );
        let dead = make(SessionKind::Shell, SessionStatus::Exited { code: 0 });
        let mut orbit = make(SessionKind::Shell, SessionStatus::Running);
        orbit.owner = SessionOwner::Orbit;
        let ssh = make(
            SessionKind::Ssh {
                host_id: "h".into(),
            },
            SessionStatus::Running,
        );
        for s in [&shell, &reattached, &dead, &orbit, &ssh] {
            manager.sessions.write().insert(s.id, s.clone());
        }
        manager.spawned_at.lock().insert(shell.id, Some(t));
        manager.spawned_at.lock().insert(reattached.id, None);
        let mut got = manager.live_local_spawns();
        got.sort_by_key(|(id, _)| *id);
        let mut want = vec![(shell.id, Some(t)), (reattached.id, None)];
        want.sort_by_key(|(id, _)| *id);
        assert_eq!(got, want);
    }

    /// "Reabrir os N panes" deixa de fora o pane com agente na frente.
    #[test]
    fn foreground_agent_keeps_the_pane_out_of_reopen() {
        let shell = make(SessionKind::Shell, SessionStatus::Running);
        assert!(!shell.has_foreground_agent());
        let agent = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::Codex,
            },
            SessionStatus::Idle { summary: None },
        );
        assert!(agent.has_foreground_agent());
        let mut typed = make(SessionKind::Shell, SessionStatus::Running);
        typed.observed = Some(ObservedAgent {
            agent: "claude".into(),
            state: None,
            kind: None,
        });
        assert!(typed.has_foreground_agent());
        let mut hooked = make(SessionKind::Shell, SessionStatus::Running);
        hooked.turn_open = true;
        assert!(hooked.has_foreground_agent());
        let waiting = make(
            SessionKind::Shell,
            SessionStatus::AwaitingInput {
                hint: None,
                reason: Default::default(),
            },
        );
        assert!(waiting.has_foreground_agent());
    }

    /// SSH fase 2, bloco 7: o estado do agente remoto só vale na sessão
    /// `Remote` do mesmo host; id desconhecido, outro host ou sessão local é
    /// ignorado. E nunca vai ao banco.
    #[test]
    fn a_remote_agent_event_reaches_only_its_host_session_and_stays_in_memory() {
        use crate::status::remote_agent::{Notice, RemoteEvent};
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let remote = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        let local = make(SessionKind::Shell, SessionStatus::Running);
        for s in [&remote, &local] {
            manager.sessions.write().insert(s.id, s.clone());
            store.upsert_session(s).unwrap();
        }
        let ask = RemoteEvent::clean("PermissionRequest", None, Some("Bash"), false, None).unwrap();

        assert!(manager
            .apply_remote_agent(uuid::Uuid::new_v4(), "h1", &ask, false)
            .is_none());
        assert!(manager
            .apply_remote_agent(remote.id, "h2", &ask, false)
            .is_none());
        assert!(manager
            .apply_remote_agent(local.id, "h1", &ask, false)
            .is_none());
        assert!(manager.get(local.id).unwrap().remote_agent.is_none());

        let (changed, notice, _) = manager
            .apply_remote_agent(remote.id, "h1", &ask, false)
            .unwrap();
        assert!(changed.unwrap().remote_agent.unwrap().waiting());
        assert!(matches!(notice, Some(Notice::Permission { .. })));
        // O status da sessão (o processo) não muda, e o banco não vê nada.
        assert_eq!(
            manager.get(remote.id).unwrap().status,
            SessionStatus::Running
        );
        let saved = store
            .load_sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.id == remote.id)
            .unwrap();
        assert!(saved.remote_agent.is_none());
        assert_eq!(saved.status, SessionStatus::Running);
    }

    /// O gate do bloco 7, "Abrir": o attach (com o replay do daemon) vem
    /// antes do registro. O replay espera o registro e chega à sessão, na
    /// ordem, com o aviso da espera ainda não avisada; a saída do PTY limpa
    /// o estado.
    #[test]
    fn the_replay_before_open_registers_reaches_the_session_and_exit_clears_it() {
        use crate::status::remote_agent::{Notice, RemoteEvent};
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let remote = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        let ask = RemoteEvent::clean("PermissionRequest", None, Some("Bash"), false, None).unwrap();
        let ran = RemoteEvent::clean("PostToolUse", None, Some("Bash"), false, None).unwrap();
        let ask_edit =
            RemoteEvent::clean("PermissionRequest", None, Some("Edit"), false, None).unwrap();

        // O replay chega no attach: a sessão ainda não existe aqui.
        assert!(manager
            .apply_remote_agent(remote.id, "h1", &ask, true)
            .is_none());
        assert!(manager
            .apply_remote_agent(remote.id, "h1", &ran, false)
            .is_none());
        // O registro (`register_spawned`) põe a sessão no mapa; o que chega
        // antes da adoção ainda espera, para não passar à frente.
        manager.sessions.write().insert(remote.id, remote.clone());
        assert!(manager
            .apply_remote_agent(remote.id, "h1", &ask_edit, false)
            .is_none());
        // Outro host não adota.
        assert_eq!(manager.adopt_remote_agent(remote.id, "h2").1, vec![]);
        assert!(manager.get(remote.id).unwrap().remote_agent.is_none());

        let manager = SessionManager::new(Arc::clone(&store));
        let _ = manager.apply_remote_agent(remote.id, "h1", &ask, true);
        let _ = manager.apply_remote_agent(remote.id, "h1", &ran, false);
        manager.sessions.write().insert(remote.id, remote.clone());
        let _ = manager.apply_remote_agent(remote.id, "h1", &ask_edit, false);
        let (changed, notices) = manager.adopt_remote_agent(remote.id, "h1");
        let agent = changed.unwrap().remote_agent.unwrap();
        assert!(agent.waiting());
        assert_eq!(agent.tool_name.as_deref(), Some("Edit"));
        assert_eq!(
            notices,
            vec![
                (
                    Notice::Permission {
                        tool_name: Some("Bash".into())
                    },
                    true
                ),
                (
                    Notice::Permission {
                        tool_name: Some("Edit".into())
                    },
                    false
                ),
            ]
        );
        // Adotada, o evento seguinte vai direto à sessão.
        assert!(manager
            .apply_remote_agent(remote.id, "h1", &ran, false)
            .is_some());

        // O PTY saiu: o estado do agente de lá some.
        manager
            .apply_remote_agent(remote.id, "h1", &ask, false)
            .unwrap();
        assert!(manager.get(remote.id).unwrap().remote_agent.is_some());
        manager.apply_status(remote.id, SessionStatus::Exited { code: 0 });
        assert!(manager.get(remote.id).unwrap().remote_agent.is_none());
    }

    /// Bloco 9: a espera remota marca o `waiting_since_ms` (o relógio da
    /// lateral) e o fim do turno fica "concluído" até o `mark_seen`.
    #[test]
    fn a_remote_wait_starts_the_clock_and_the_end_of_turn_waits_to_be_seen() {
        use crate::status::remote_agent::RemoteEvent;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let remote = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        manager.sessions.write().insert(remote.id, remote.clone());
        let ask = RemoteEvent::clean("PermissionRequest", None, Some("Bash"), false, None).unwrap();
        let stop = RemoteEvent::clean("Stop", None, None, false, None).unwrap();
        let (_, _, left) = manager
            .apply_remote_agent(remote.id, "h1", &ask, false)
            .unwrap();
        assert!(!left);
        assert!(manager.get(remote.id).unwrap().waiting_since_ms.is_some());
        let (changed, _, left) = manager
            .apply_remote_agent(remote.id, "h1", &stop, false)
            .unwrap();
        assert!(left, "o fim do turno saiu da espera");
        let s = changed.unwrap();
        assert_eq!(s.waiting_since_ms, None);
        assert!(s.remote_agent.as_ref().unwrap().unseen);
        let seen = manager.apply_seen(remote.id).unwrap();
        assert!(!seen.remote_agent.unwrap().unseen);
        assert!(manager.apply_seen(remote.id).is_none());
    }

    /// S5: a fase da instalação vai a todas as abas do host, e só a elas;
    /// repetir a mesma fase não muda nada (nenhum aviso).
    #[test]
    fn remote_install_goes_to_every_tab_of_the_host_only() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let tab = |host: &str| {
            make(
                SessionKind::Remote {
                    host_id: host.into(),
                },
                SessionStatus::Running,
            )
        };
        let (a, b, other) = (tab("h1"), tab("h1"), tab("h2"));
        let local = make(SessionKind::Shell, SessionStatus::Running);
        for s in [&a, &b, &other, &local] {
            manager.sessions.write().insert(s.id, s.clone());
        }
        let installing = Some(RemoteInstall::Installing);
        let changed = manager.apply_remote_install("h1", installing.clone());
        let mut ids: Vec<_> = changed.iter().map(|s| s.id).collect();
        ids.sort();
        let mut want = vec![a.id, b.id];
        want.sort();
        assert_eq!(ids, want);
        assert_eq!(manager.get(other.id).unwrap().remote_install, None);
        assert_eq!(manager.get(local.id).unwrap().remote_install, None);
        assert!(manager.apply_remote_install("h1", installing).is_empty());
        let failed = Some(RemoteInstall::Failed {
            detail: "sha256 não confere".into(),
        });
        assert_eq!(manager.apply_remote_install("h1", failed.clone()).len(), 2);
        assert_eq!(manager.get(a.id).unwrap().remote_install, failed);
        assert_eq!(manager.apply_remote_install("h1", None).len(), 2);
        assert_eq!(manager.get(b.id).unwrap().remote_install, None);
    }

    /// O pendente que passou do TTL não é adotado: é de um "Abrir" que não
    /// chegou ao registro.
    #[test]
    fn an_expired_pending_agent_is_not_adopted() {
        use crate::status::remote_agent::RemoteEvent;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let remote = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        let ask = RemoteEvent::clean("PermissionRequest", None, Some("Bash"), false, None).unwrap();
        assert!(manager
            .apply_remote_agent(remote.id, "h1", &ask, true)
            .is_none());
        let old = std::time::Instant::now()
            .checked_sub(PENDING_REMOTE_AGENT_TTL + std::time::Duration::from_secs(1))
            .unwrap();
        manager
            .pending_remote_agent
            .lock()
            .get_mut(&remote.id)
            .unwrap()
            .at = old;
        manager.sessions.write().insert(remote.id, remote.clone());
        let (changed, notices) = manager.adopt_remote_agent(remote.id, "h1");
        assert!(changed.is_none());
        assert!(notices.is_empty());
        assert!(manager.get(remote.id).unwrap().remote_agent.is_none());
        assert!(manager.pending_remote_agent.lock().is_empty());
    }

    /// R2 bloco 5: a aba de host que caiu já não tem PTY no pool; fechá-la
    /// passa a sessão a quem a encerra lá (decisão 5). Com o PTY no pool, o
    /// kill de sempre basta e o gancho não roda.
    #[test]
    fn closing_a_session_without_pty_hands_it_to_the_orphan_hook() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let dropped = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        store.upsert_session(&dropped).unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let handed = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = Arc::clone(&handed);
        manager.on_orphaned(move |s| {
            let host = match &s.kind {
                SessionKind::Remote { host_id } => Some(host_id.clone()),
                _ => None,
            };
            seen.lock().push((s.id, host));
        });
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());

        manager.dispose(&pool, dropped.id);
        assert_eq!(*handed.lock(), vec![(dropped.id, Some("h1".to_string()))]);
    }

    /// R2, decisão do dono (2026-12-05): "Desanexar" guarda o histórico
    /// daqui — a linha e os blocos ficam, a sessão vira morta — e o boot
    /// seguinte não a religa (nem a SSH do Cano, nem o "esquecer" do Fresh).
    #[test]
    fn detaching_keeps_the_history_and_the_boot_does_not_reattach_it() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let session = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        let id = session.id;
        manager.sessions.write().insert(id, session.clone());
        store.upsert_session(&session).unwrap();
        store
            .insert_block(&crate::blocks::Block {
                id: 0,
                session_id: id.to_string(),
                command: "make deploy".into(),
                exit_code: Some(0),
                cwd: None,
                started_at_ms: 1,
                finished_at_ms: 2,
                lines: Vec::new(),
                truncated: 0,
                alt_screen: false,
            })
            .unwrap();

        // Gravada morta antes do `Detach` na rede: um ⌘Q no meio já a acha
        // assim no banco.
        manager.mark_detached_quiet(id).expect("a sessão existe");
        assert!(matches!(
            store.load_sessions().unwrap()[0].status,
            SessionStatus::Exited { .. }
        ));
        manager.detach_here(id);
        let row = store.load_sessions().unwrap();
        assert_eq!(row.len(), 1, "a linha fica");
        assert!(matches!(row[0].status, SessionStatus::Exited { .. }));
        assert_eq!(store.list_blocks(&id.to_string(), 10).unwrap().len(), 1);
        assert!(matches!(
            manager.get(id).unwrap().status,
            SessionStatus::Exited { .. }
        ));

        // Uma irmã que o ⌘Q desanexou (gravada viva): o bloco 6 a religa.
        let quit = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        store.upsert_session(&quit).unwrap();

        // Boot seguinte, pelo `restore` de verdade: a desanexada volta morta,
        // sem véu de queda, e fica fora do que o `boot_remote` sonda.
        let booted = SessionManager::new(Arc::clone(&store));
        booted.restore().unwrap();
        let back = booted.get(id).unwrap();
        assert!(matches!(back.status, SessionStatus::Exited { .. }));
        assert_eq!(back.connection, ConnectionState::Live, "não espera volta");
        assert_eq!(
            booted.detached_on_host(),
            vec![(quit.id, "h1".to_string())],
            "só a do ⌘Q entra no boot_remote"
        );
        assert_eq!(
            booted.get(quit.id).unwrap().connection,
            ConnectionState::Dropped
        );
        assert!(booted.boot_ssh(StartupMode::Resume, Utc::now()).is_empty());
        assert!(booted.dead_sessions().iter().any(|s| s.id == id));
        assert!(!back.kind.forgettable_on_fresh());
    }

    /// Gate do R2: só subir de novo uma sessão encerrada muda a época — é
    /// o sinal que deixa o front trocar o "encerrada" pelo vivo.
    #[test]
    fn reopening_a_finished_session_bumps_the_epoch() {
        let mut s = make(
            SessionKind::Remote {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        assert_eq!(reopened_epoch(None), 0);
        assert_eq!(reopened_epoch(Some(&s)), 0, "religar viva não é reabrir");
        s.status = SessionStatus::Exited { code: -1 };
        assert_eq!(reopened_epoch(Some(&s)), 1);
        s.epoch = 1;
        assert_eq!(reopened_epoch(Some(&s)), 2);
    }

    /// D5: o token que volta do daemon autentica o plugin do pane religado,
    /// e nunca vai ao banco — o restore seguinte não o conhece.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_pane_token_back_from_the_daemon_authenticates_and_is_never_persisted() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(SessionKind::Shell, SessionStatus::Running))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        assert_eq!(manager.session_for_pane_token(&token), None);

        manager.restore_pane_token(id, &token);
        assert_eq!(manager.session_for_pane_token(&token), Some(id));

        let fresh = SessionManager::new(store);
        fresh.restore().unwrap();
        assert_eq!(fresh.session_for_pane_token(&token), None);
    }

    fn restored_agent() -> (Arc<Store>, SessionManager, SessionId) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let agent = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::Codex,
            },
            SessionStatus::Running,
        );
        store.upsert_session(&agent).unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        (store, manager, id)
    }

    #[test]
    fn modelo_do_hook_fica_na_sessao_e_so_emite_quando_muda() {
        let (store, manager, id) = restored_agent();
        assert!(manager.apply_agent_model(id, " gpt-5.5-codex ").is_some());
        assert_eq!(
            manager.get(id).unwrap().agent_model.as_deref(),
            Some("gpt-5.5-codex")
        );
        assert!(manager.apply_agent_model(id, "gpt-5.5-codex").is_none());
        assert!(manager.apply_agent_model(id, "o4-mini").is_some());
        // Nunca persistido: o restore seguinte nasce sem modelo.
        let fresh = SessionManager::new(store);
        fresh.restore().unwrap();
        assert_eq!(fresh.get(id).unwrap().agent_model, None);
    }

    #[test]
    fn modelo_implausivel_e_descartado() {
        let (_store, manager, id) = restored_agent();
        for junk in ["", "   ", "linha\nquebrada", &"m".repeat(129)] {
            assert!(manager.apply_agent_model(id, junk).is_none(), "{junk:?}");
        }
        assert_eq!(manager.get(id).unwrap().agent_model, None);
    }

    #[test]
    fn subagentes_trabalhando_so_vale_enquanto_running() {
        let (_store, manager, id) = restored_agent();
        manager.apply_status(id, SessionStatus::Running);
        assert!(manager.apply_subagents_working(id, true).is_some());
        assert!(manager.apply_subagents_working(id, true).is_none());
        // Running de novo (subagente chamando ferramenta) não apaga o motivo.
        manager.apply_status(id, SessionStatus::Running);
        assert!(manager.get(id).unwrap().subagents_working);
        // Sair de Running apaga: Idle no fim do último subagente, ou um prompt.
        manager.apply_status(id, SessionStatus::Idle { summary: None });
        assert!(!manager.get(id).unwrap().subagents_working);
        manager.apply_status(id, SessionStatus::Running);
        manager.apply_subagents_working(id, true);
        manager.apply_status(
            id,
            SessionStatus::AwaitingInput {
                hint: None,
                reason: AwaitingReason::NativePrompt,
            },
        );
        assert!(!manager.get(id).unwrap().subagents_working);
    }

    #[test]
    fn nota_de_status_liga_e_desliga_sem_mexer_no_status() {
        let (_store, manager, id) = restored_agent();
        let antes = manager.get(id).unwrap().status;
        assert!(manager
            .apply_status_note(id, Some("compactando contexto"))
            .is_some());
        assert!(manager
            .apply_status_note(id, Some("compactando contexto"))
            .is_none());
        let s = manager.get(id).unwrap();
        assert_eq!(s.status_note.as_deref(), Some("compactando contexto"));
        assert_eq!(s.status, antes);
        assert!(manager.apply_status_note(id, None).is_some());
        assert!(manager.apply_status_note(id, None).is_none());
    }

    /// O uso do `statusLine` vive só em memória: grava, avisa, e nunca chega
    /// ao SQLite.
    #[test]
    fn uso_do_agente_fica_em_memoria() {
        let (store, manager, id) = restored_agent();
        let usage = crate::agent::usage::AgentUsage {
            model: Some("Opus 5.5".into()),
            cost_usd: Some(0.42),
            ..Default::default()
        };
        assert!(manager.apply_agent_usage(id, Some(usage.clone())).is_some());
        assert!(manager.apply_agent_usage(id, Some(usage.clone())).is_none());
        assert_eq!(manager.get(id).unwrap().agent_usage, Some(usage));

        let renascido = SessionManager::new(Arc::clone(&store));
        renascido.restore().unwrap();
        assert_eq!(renascido.get(id).unwrap().agent_usage, None);
    }

    fn turn_digest(seq: u64, prompt: &str) -> crate::agent::turn::TurnDigest {
        use crate::agent::turn::{digest, Snapshot, TurnEnding, TurnOutcome, TurnStart};
        let start = TurnStart {
            seq,
            started_at_ms: 1_000,
            prompt: Some(prompt.into()),
            usage: None,
            repo: Snapshot::NoRepo,
            scratch: PathBuf::new(),
        };
        let ending = TurnEnding {
            outcome: TurnOutcome::Completed,
            failure: None,
            ended_at_ms: 3_000,
        };
        let bound = std::time::Duration::from_secs(120);
        digest(&start, &Snapshot::NoRepo, &ending, None, bound)
    }

    /// O resumo do turno segue a mesma regra: memória, nunca SQLite.
    #[test]
    fn resumo_do_turno_fica_em_memoria() {
        let (store, manager, id) = restored_agent();
        let digest = turn_digest(1, "rode os testes");
        assert!(manager.apply_last_turn(id, digest.clone()).is_some());
        assert_eq!(manager.get(id).unwrap().last_turn, Some(digest));

        let renascido = SessionManager::new(Arc::clone(&store));
        renascido.restore().unwrap();
        let s = renascido.get(id).unwrap();
        assert_eq!((s.last_turn, s.turn_open), (None, false));
    }

    /// Resumo atrasado de um turno antigo não troca o do turno mais novo; o
    /// mesmo turno pode se atualizar (custo que chega depois do `Stop`).
    #[test]
    fn resumo_de_turno_antigo_nao_troca_o_mais_novo() {
        let (_store, manager, id) = restored_agent();
        let (velho, novo) = (turn_digest(1, "primeiro"), turn_digest(2, "segundo"));
        assert!(manager.apply_last_turn(id, novo.clone()).is_some());
        assert!(manager.apply_last_turn(id, velho).is_none());
        assert_eq!(manager.get(id).unwrap().last_turn, Some(novo));
        let acertado = turn_digest(2, "segundo, com custo");
        assert!(manager.apply_last_turn(id, acertado.clone()).is_some());
        assert_eq!(manager.get(id).unwrap().last_turn, Some(acertado));
    }

    /// `turn_open` liga no prompt e só desliga com o resumo do turno — e
    /// fica ligado se o resumo que chegou é do turno anterior ao que já
    /// está rodando.
    #[test]
    fn turno_aberto_acompanha_o_registro_de_turnos() {
        let (_store, mut manager, id) = restored_agent();
        let dir = tempfile::tempdir().unwrap();
        manager.turns = crate::agent::turn::Turns::at(dir.path().join("privado"));
        let dir = dir.path().join("pasta");
        std::fs::create_dir(&dir).unwrap();
        let begin = |at| {
            let bound = std::time::Duration::from_secs(120);
            manager.turns.begin(id, dir.clone(), bound, at, None, None)
        };
        assert!(begin(10).is_none());
        assert!(manager.apply_turn_open(id).is_some());
        assert!(manager.apply_turn_open(id).is_none());
        assert!(manager.get(id).unwrap().turn_open);

        // Prompt novo com o turno ainda aberto: o anterior fecha, o novo roda.
        let anterior = begin(20).expect("turno anterior");
        assert_eq!(anterior.seq, 1);
        manager.apply_last_turn(id, turn_digest(1, "primeiro"));
        assert!(manager.get(id).unwrap().turn_open);

        assert_eq!(manager.turns.end(id).expect("turno novo").seq, 2);
        manager.apply_last_turn(id, turn_digest(2, "segundo"));
        assert!(!manager.get(id).unwrap().turn_open);
    }

    /// O começo do turno vai ao front enquanto ele roda e some quando o
    /// resumo dele chega. Prompt novo com o anterior aberto troca o começo,
    /// mesmo com o resumo do anterior chegando depois.
    #[test]
    fn comeco_do_turno_acompanha_o_turno_aberto() {
        let (_store, mut manager, id) = restored_agent();
        let dir = tempfile::tempdir().unwrap();
        manager.turns = crate::agent::turn::Turns::at(dir.path().join("privado"));
        let dir = dir.path().join("pasta");
        std::fs::create_dir(&dir).unwrap();
        let begin = |at| {
            let bound = std::time::Duration::from_secs(120);
            manager.turns.begin(id, dir.clone(), bound, at, None, None)
        };
        assert_eq!(manager.get(id).unwrap().turn_started_at_ms, None);

        assert!(begin(1_000).is_none());
        manager.apply_turn_open(id).unwrap();
        assert_eq!(manager.get(id).unwrap().turn_started_at_ms, Some(1_000));

        // Prompt novo antes do resumo do anterior: o começo é o do novo.
        assert!(begin(5_000).is_some());
        let s = manager.apply_turn_open(id).expect("começo trocou");
        assert_eq!(s.turn_started_at_ms, Some(5_000));
        manager.apply_last_turn(id, turn_digest(1, "primeiro"));
        assert_eq!(manager.get(id).unwrap().turn_started_at_ms, Some(5_000));

        manager.turns.end(id).expect("turno aberto");
        manager.apply_last_turn(id, turn_digest(2, "segundo"));
        let s = manager.get(id).unwrap();
        assert_eq!((s.turn_open, s.turn_started_at_ms), (false, None));
    }

    /// Pausa só com turno aberto; retomar soma o tempo parado, que zera
    /// quando o turno troca. O prompt do turno vai junto com o começo.
    #[test]
    fn pausa_do_agente_conta_o_tempo_parado_do_turno() {
        let (_store, mut manager, id) = restored_agent();
        let dir = tempfile::tempdir().unwrap();
        manager.turns = crate::agent::turn::Turns::at(dir.path().join("privado"));
        let dir = dir.path().join("pasta");
        std::fs::create_dir(&dir).unwrap();
        let begin = |at, prompt: &str| {
            let bound = std::time::Duration::from_secs(120);
            manager
                .turns
                .begin(id, dir.clone(), bound, at, Some(prompt.into()), None)
        };
        assert!(manager.apply_paused(id, true, 0).is_err(), "sem turno");

        begin(1_000, "arruma o header");
        let s = manager.apply_turn_open(id).unwrap();
        assert_eq!(s.turn_prompt.as_deref(), Some("arruma o header"));

        let s = manager.apply_paused(id, true, 2_000).unwrap().unwrap();
        assert_eq!((s.paused_at_ms, s.paused_ms), (Some(2_000), 0));
        assert!(manager.apply_paused(id, true, 2_500).unwrap().is_none());
        let s = manager.apply_paused(id, false, 5_000).unwrap().unwrap();
        assert_eq!((s.paused_at_ms, s.paused_ms), (None, 3_000));
        assert!(manager.apply_paused(id, false, 6_000).unwrap().is_none());

        // Turno novo: a pausa do anterior não conta.
        begin(9_000, "outro");
        let s = manager.apply_turn_open(id).unwrap();
        assert_eq!((s.paused_ms, s.turn_prompt.as_deref()), (0, Some("outro")));
    }

    #[test]
    fn shell_nao_pausa() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(SessionKind::Shell, SessionStatus::Running))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        manager
            .sessions
            .write()
            .get_mut(&id)
            .unwrap()
            .turn_started_at_ms = Some(1);
        assert!(manager.apply_paused(id, true, 2).is_err());
    }

    /// `waiting_since_ms` liga quando passa a esperar o dono, não reinicia
    /// enquanto continua esperando e desliga quando sai.
    #[test]
    fn espera_do_dono_marca_desde_quando() {
        let (_store, manager, id) = restored_agent();
        assert_eq!(manager.get(id).unwrap().waiting_since_ms, None);
        let ask = |hint: &str| SessionStatus::AwaitingInput {
            hint: Some(hint.into()),
            reason: AwaitingReason::default(),
        };
        let (_, s) = manager.apply_status(id, ask("bun test")).unwrap();
        let since = s.waiting_since_ms.expect("esperando");
        let (_, s) = manager.apply_status(id, ask("cargo test")).unwrap();
        assert_eq!(s.waiting_since_ms, Some(since));
        let (_, s) = manager.apply_status(id, SessionStatus::Running).unwrap();
        assert_eq!(s.waiting_since_ms, None);
    }

    #[test]
    fn palpite_de_tela_esperando_tambem_marca() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(SessionKind::Shell, SessionStatus::Running))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        let observed = |state| {
            Some(ObservedAgent {
                agent: "codex".into(),
                state: Some(state),
                kind: None,
            })
        };
        let s = manager
            .apply_observed(id, observed(ObservedState::AwaitingInput))
            .unwrap();
        assert!(s.waiting_since_ms.is_some());
        let s = manager
            .apply_observed(id, observed(ObservedState::Running))
            .unwrap();
        assert_eq!(s.waiting_since_ms, None);
    }

    /// A prova que dá sentido ao campo separado: o palpite não alcança o fato.
    #[test]
    fn o_palpite_de_tela_nao_toca_status_nem_attention() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let shell = make(SessionKind::Shell, SessionStatus::Running);
        store.upsert_session(&shell).unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        let antes = manager.get(id).unwrap();

        manager.apply_observed(
            id,
            Some(ObservedAgent {
                agent: "codex".into(),
                state: Some(ObservedState::AwaitingInput),
                kind: None,
            }),
        );

        let depois = manager.get(id).unwrap();
        assert_eq!(
            depois.status, antes.status,
            "estado deduzido escreveu no campo do fato"
        );
        assert_eq!(depois.attention, antes.attention);
        assert_eq!(
            depois.observed.unwrap().state,
            Some(ObservedState::AwaitingInput)
        );
    }

    /// Sessão de nó do Orbit muda de estado (Running → Idle → esperando)
    /// com o app aberto e nunca chega ao banco: fechar o app com ela viva não
    /// a traz de volta no boot como agente morto da grade. A da grade vai.
    #[test]
    fn sessao_do_orbit_nunca_vai_ao_banco() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(Arc::clone(&store));
        let mut node = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            SessionStatus::Running,
        );
        node.owner = SessionOwner::Orbit;
        let grid = make(SessionKind::Shell, SessionStatus::Running);
        let (node_id, grid_id) = (node.id, grid.id);
        manager.sessions.write().insert(node_id, node);
        manager.sessions.write().insert(grid_id, grid);

        manager.apply_status(node_id, SessionStatus::Idle { summary: None });
        manager.apply_status(grid_id, SessionStatus::Idle { summary: None });

        let ids: Vec<SessionId> = store
            .load_sessions()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, vec![grid_id]);
        let reborn = SessionManager::new(Arc::clone(&store));
        reborn.restore().unwrap();
        assert!(reborn.get(node_id).is_none());
    }

    /// E o inverso: mexer no fato não apaga o palpite por efeito colateral.
    #[test]
    fn mudar_o_status_nao_limpa_o_palpite() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(SessionKind::Shell, SessionStatus::Running))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        manager.apply_observed(
            id,
            Some(ObservedAgent {
                agent: "gemini".into(),
                state: None,
                kind: None,
            }),
        );

        manager.apply_status(id, SessionStatus::Idle { summary: None });

        let s = manager.get(id).unwrap();
        assert_eq!(
            s.observed.as_ref().map(|o| o.agent.as_str()),
            Some("gemini")
        );
        assert_eq!(s.observed.unwrap().state, None, "presença sem estado");
    }

    /// Onde há hook, o palpite nem entra. Não é que ele corromperia algo — são
    /// campos diferentes —, é que daria à UI duas respostas para a mesma
    /// pergunta, e a de tela é a pior das duas.
    #[test]
    fn sessao_de_agente_gerenciada_recusa_o_palpite() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(
                SessionKind::Agent {
                    runner: AgentRunnerKind::ClaudeCode,
                },
                SessionStatus::Running,
            ))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;

        manager.apply_observed(
            id,
            Some(ObservedAgent {
                agent: "claude".into(),
                state: Some(ObservedState::Running),
                kind: None,
            }),
        );

        assert!(
            manager.get(id).unwrap().observed.is_none(),
            "hook é autoridade: a tela não opina onde ele existe"
        );
    }

    /// Palpite não sobrevive ao disco: ele descreve a tela de agora, e um agente
    /// pode ter morrido enquanto o app estava fechado.
    #[test]
    fn o_palpite_nao_e_persistido() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(SessionKind::Shell, SessionStatus::Running))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        manager.apply_observed(
            id,
            Some(ObservedAgent {
                agent: "codex".into(),
                state: Some(ObservedState::Running),
                kind: None,
            }),
        );

        // Um manager novo sobre o MESMO store é o que acontece ao reabrir o app.
        let renascido = SessionManager::new(Arc::clone(&store));
        renascido.restore().unwrap();

        assert!(
            renascido.get(id).unwrap().observed.is_none(),
            "o palpite voltou do banco e afirmaria um agente que pode ter morrido"
        );
    }

    #[test]
    fn forget_drops_the_session_from_memory_and_disk() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let shell = make(SessionKind::Shell, SessionStatus::Exited { code: 0 });
        store.upsert_session(&shell).unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();

        manager.forget(shell.id);

        assert!(manager.list().is_empty());
        assert!(store.load_sessions().unwrap().is_empty());
    }

    #[cfg(windows)]
    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    #[test]
    #[cfg(windows)]
    fn decode_wsl_list_reads_utf16le_and_drops_noise() {
        // BOM + duas distros, terminador CRLF como o wsl.exe emite.
        let raw = utf16le("\u{feff}Ubuntu\r\nDebian\r\n");
        assert_eq!(decode_wsl_list(&raw), vec!["Ubuntu", "Debian"]);
        assert!(decode_wsl_list(&utf16le("")).is_empty());
        assert!(decode_wsl_list(&utf16le("   \r\n")).is_empty());
    }

    #[test]
    fn strip_verbatim_prefix_cleans_windows_paths_and_leaves_others() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\a")),
            PathBuf::from(r"C:\Users\a")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\server\share")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new("/home/user/proj")),
            PathBuf::from("/home/user/proj")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Users\a")),
            PathBuf::from(r"C:\Users\a")
        );
    }

    #[test]
    fn startup_mode_defaults_to_resume_and_parses_the_rest() {
        assert_eq!(StartupMode::parse(None), StartupMode::Resume);
        assert_eq!(StartupMode::parse(Some("resume")), StartupMode::Resume);
        assert_eq!(StartupMode::parse(Some("lixo")), StartupMode::Resume);
        assert_eq!(
            StartupMode::parse(Some("keep_layout")),
            StartupMode::KeepLayout
        );
        assert_eq!(StartupMode::parse(Some("fresh")), StartupMode::Fresh);
    }

    #[test]
    fn fresh_nunca_esquece_ssh_porque_o_gc_mataria_a_sessao_viva() {
        let ssh = SessionKind::Ssh {
            host_id: "h1".into(),
        };
        assert!(
            !ssh.forgettable_on_fresh(),
            "forget apaga o id do SQLite → a sessão viva no Host vira órfã do \
             próprio prefixo → o GC a mata no boot: o dono perde o build da sexta \
             por abrir o app na segunda"
        );
    }

    #[test]
    fn fresh_esquece_o_resto_normalmente() {
        assert!(SessionKind::Shell.forgettable_on_fresh());
        assert!(SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode
        }
        .forgettable_on_fresh());
        assert!(SessionKind::Container {
            host_id: Some("h1".into()),
            container_id: "c1".into()
        }
        .forgettable_on_fresh(),);
    }

    #[test]
    fn conexao_e_eixo_separado_do_status() {
        let mut s = make(
            SessionKind::Ssh {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        s.connection = ConnectionState::Dropped;
        assert_eq!(
            s.status,
            SessionStatus::Running,
            "o build segue rodando no Host com o Cano no chão — é a combinação \
             que a feature existe para representar"
        );
        assert_eq!(s.connection, ConnectionState::Dropped);
    }

    fn ssh_manager(logged_in: bool) -> (Arc<Store>, SessionManager, SessionId) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let host = crate::ssh::HostInput {
            integration_enabled: true,
            alias: "vps".into(),
            hostname: "vps.example.test".into(),
            port: None,
            username: None,
            identity_file: None,
            proxy_jump: None,
            group_id: None,
            color: None,
            notes: None,
            tunnels: Vec::new(),
            auth_method: crate::ssh::AuthMethod::Auto,
            agent_key: None,
        }
        .into_host("h1".into(), 0, Utc::now());
        store.upsert_host(&host).unwrap();
        let s = make(
            SessionKind::Ssh {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        store.upsert_session(&s).unwrap();
        if logged_in {
            store.mark_ssh_logged_in(s.id).unwrap();
        }
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        (store, manager, s.id)
    }

    use crate::ssh::remote_rc::RemoteShell;
    use crate::ssh::Persistence;

    /// Regra 12: a sessão que o banco já conhece SEM decisão gravada veio de
    /// antes desta versão e segue comum até ser fechada — mesmo com o Host de
    /// integração ligada.
    #[test]
    fn sessao_restaurada_sem_decisao_gravada_continua_comum() {
        let (_, manager, id) = ssh_manager(true);
        let fresco =
            crate::ssh::IntegrationPlan::decide(true, RemoteShell::Bash, Persistence::Persistent);

        let vale = manager.plan_for(id, fresco);

        assert!(!vale.integration.is_integrated());
        assert_eq!(
            vale.integration.reason,
            crate::ssh::IntegrationReason::FromBefore,
            "reabrir sessão viva como integrada está fora de escopo; o pane explica"
        );
    }

    /// Sessão nova grava a decisão, e é essa gravação que dá sentido à ausência
    /// no caso de cima.
    #[test]
    fn sessao_nova_grava_a_decisao_e_a_reusa_no_religar() {
        let (store, manager, _) = ssh_manager(true);
        let nova = Uuid::new_v4();
        let fresco =
            crate::ssh::IntegrationPlan::decide(true, RemoteShell::Zsh, Persistence::Persistent);

        let vale = manager.plan_for(nova, fresco.clone());

        assert_eq!(vale, fresco, "sessão que o core não conhece decide agora");
        // E a decisão só pode ser gravada DEPOIS que a linha existe — é o que o
        // `spawn_ssh` faz, e o que o store recusa fazer antes.
        assert!(store.set_session_integration(nova, &fresco).is_err());
    }

    /// O comando remoto sai do plano: integrado vira `tmux -C`, e a decisão de
    /// não integrar devolve o comando de sempre.
    #[test]
    fn o_comando_remoto_segue_o_plano_da_sessao() {
        let (_, manager, id) = ssh_manager(true);
        let nonce = "0123456789abcdef0123456789abcdef";

        let integrado = manager
            .tmux_wrap(
                id,
                nonce,
                &crate::ssh::IntegrationPlan::decide(
                    true,
                    RemoteShell::Bash,
                    Persistence::Persistent,
                ),
            )
            .unwrap();
        assert!(
            integrado.contains("exec tmux -C new-session"),
            "{integrado}"
        );
        assert!(integrado.contains("tyba-ctl="), "{integrado}");

        let comum = manager
            .tmux_wrap(
                id,
                nonce,
                &crate::ssh::IntegrationPlan::decide(
                    false,
                    RemoteShell::Bash,
                    Persistence::Persistent,
                ),
            )
            .unwrap();
        assert!(!comum.contains("tmux -C"), "{comum}");
        assert!(!comum.contains("tyba-ctl="), "{comum}");
        assert!(
            comum.contains("tyba-ssh-login="),
            "o marco de login sai nos dois: o ciclo do Cano não muda de regra"
        );
    }

    /// Uma sessão no pool, com um processo inofensivo, só para poder perguntar
    /// o que o core marcou nela.
    #[cfg(unix)]
    fn pooled<R: tauri::Runtime>(app: tauri::AppHandle<R>, pool: &SharedPtyPool, id: SessionId) {
        let mut cmd = CommandBuilder::new("sleep");
        cmd.arg("30");
        pool.spawn(
            app,
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Ssh {
                host_id: "h1".into(),
            },
            Box::new(|| {}),
        )
        .unwrap();
    }

    /// Regra 15: ao reatar, a aparência integrada tem de voltar junto com o
    /// texto — e não só no próximo Enter.
    ///
    /// `capture-pane` redesenha o pane, mas os `133`/`633` que o shell remoto
    /// emitiu foram consumidos pelo tmux e não voltam. Sem esta marca o front
    /// não tem como saber que o shell fala o protocolo do TYBA, e a linha de
    /// comando só reapareceria depois do próximo prompt.
    #[test]
    #[cfg(unix)]
    fn sessao_integrada_reporta_hook_esperado_e_a_comum_nao() {
        let app = tauri::test::mock_app();
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());
        let id = SessionId::new_v4();
        pooled(app.handle().clone(), &pool, id);

        mark_hook_expected(
            &pool,
            id,
            &crate::ssh::IntegrationPlan::decide(true, RemoteShell::Bash, Persistence::Persistent),
        );
        assert_eq!(
            pool.hook_expected(id),
            Some(true),
            "sessão integrada (nova ou reatada) fala o protocolo do TYBA desde o \
             primeiro byte que o front vê"
        );

        mark_hook_expected(
            &pool,
            id,
            &crate::ssh::IntegrationPlan::decide(
                false,
                RemoteShell::Unsupported("fish".into()),
                Persistence::Persistent,
            ),
        );
        assert_eq!(
            pool.hook_expected(id),
            Some(false),
            "sessão comum nunca vai reportar modo prompt: afirmar o contrário \
             deixaria a linha do TYBA pendurada para sempre"
        );

        pool.kill_all();
    }

    /// Regra 15 no reatar, o outro lado da marca de hook: o `capture-pane`
    /// devolve texto, e o `633;P` que o shell remoto emitiu ficou no tmux. Sem
    /// repor o modo prompt, a aparência integrada — blocos, título — só voltaria
    /// no próximo prompt de verdade, ou seja, depois de um Enter.
    #[test]
    #[cfg(unix)]
    fn sessao_integrada_reatada_reporta_modo_prompt_e_a_comum_nao() {
        let app = tauri::test::mock_app();
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());
        let id = SessionId::new_v4();
        pooled(app.handle().clone(), &pool, id);

        let integrada =
            crate::ssh::IntegrationPlan::decide(true, RemoteShell::Bash, Persistence::Persistent);
        let comum = crate::ssh::IntegrationPlan::decide(
            false,
            RemoteShell::Unsupported("fish".into()),
            Persistence::Persistent,
        );

        restore_integrated_prompt_mode(app.handle(), &pool, id, &comum, true);
        assert_eq!(
            pool.prompt_mode(id),
            Some(false),
            "sessão comum não herda modo prompt: o shell dela nunca vai reportar um"
        );

        restore_integrated_prompt_mode(app.handle(), &pool, id, &integrada, false);
        assert_eq!(
            pool.prompt_mode(id),
            Some(false),
            "com a preferência desligada o shell remoto nasceu sem TYBA_PROMPT_MODE: \
             repor aqui inventaria um modo que o outro lado não tem"
        );

        restore_integrated_prompt_mode(app.handle(), &pool, id, &integrada, true);
        assert_eq!(
            pool.prompt_mode(id),
            Some(true),
            "reatar devolve a aparência integrada sem depender do próximo prompt"
        );

        pool.kill_all();
    }

    /// Repor no core e não avisar o front seria repor no escuro: o webview
    /// pergunta o modo prompt UMA vez, quando a sessão entra na lista, e o resto
    /// do tempo ele escuta o evento. No reatar do arranque a pergunta acontece
    /// antes do login concluir — sem este evento, a linha do TYBA só apareceria
    /// no próximo prompt de verdade, que é justamente o que se está evitando.
    #[test]
    #[cfg(unix)]
    fn o_reatar_avisa_o_front_que_o_modo_prompt_voltou() {
        use tauri::Listener;

        let app = tauri::test::mock_app();
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());
        let id = SessionId::new_v4();
        pooled(app.handle().clone(), &pool, id);

        let avisado = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let recebendo = Arc::clone(&avisado);
        app.handle()
            .listen(format!("session://prompt-mode/{id}"), move |e| {
                recebendo.lock().push(e.payload().to_string());
            });

        restore_integrated_prompt_mode(
            app.handle(),
            &pool,
            id,
            &crate::ssh::IntegrationPlan::decide(
                false,
                RemoteShell::Unsupported("fish".into()),
                Persistence::Persistent,
            ),
            true,
        );
        assert!(
            avisado.lock().is_empty(),
            "sessão comum não anuncia modo nenhum"
        );

        restore_integrated_prompt_mode(
            app.handle(),
            &pool,
            id,
            &crate::ssh::IntegrationPlan::decide(true, RemoteShell::Bash, Persistence::Persistent),
            true,
        );
        assert_eq!(
            avisado.lock().len(),
            1,
            "o front é avisado uma vez, com o mesmo evento do `633;P`"
        );
        assert!(
            avisado.lock()[0].contains("\"prompt_mode\":true"),
            "got: {:?}",
            avisado.lock()
        );

        pool.kill_all();
    }

    /// A sessão morre num lugar só, e toda limpeza por sessão sai de lá.
    ///
    /// O canal próprio guarda um `Gate` por sessão SSH: sem esta ligação ele
    /// acumularia um por sessão que já existiu, pela vida do app — a mesma
    /// limpeza que `history::forget_session_host` já fazia aqui do lado.
    #[test]
    fn a_sessao_que_morre_leva_o_gate_do_canal_junto() {
        let (_, manager, id) = ssh_manager(true);
        let queries = Arc::new(crate::ssh::query::HostQueries::new());
        let canal = Arc::new(crate::ssh::query::HostQuery::new(
            "vps",
            // Sem canal: a consulta é recusada, mas o gate da sessão nasce —
            // e é ele que vazava.
            Box::new(|_| Err(crate::error::AppError::new("ssh.query_failed"))),
            Arc::new(crate::ssh::query::SystemClock),
        ));
        queries.track_for_test("h1", Arc::clone(&canal));
        manager.attach_host_queries(Arc::clone(&queries));
        assert!(canal.git_chips_gated(id, "/srv").is_none());
        assert_eq!(canal.tracked_sessions(), 1);

        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());
        manager.dispose(&pool, id);

        assert_eq!(
            canal.tracked_sessions(),
            0,
            "o canal continuou acompanhando uma sessão que não existe mais"
        );
    }

    /// Uma conexão `ssh -s sftp` de mentira: só avisa quando cai (o `Drop`
    /// do `SshRemote` real mata o filho `ssh`). Nenhuma rede.
    pub(crate) struct DroppedFs(pub(crate) Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DroppedFs {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    mod dropped_fs {
        use crate::files::remote::fs::{
            ExecOutput, RemoteDirEntry, RemoteError, RemoteFs, RemoteResult, RemoteStat,
        };

        impl RemoteFs for super::DroppedFs {
            fn host(&self) -> &str {
                "vps"
            }
            fn realpath(&self, _: &str) -> RemoteResult<String> {
                Ok("/srv".into())
            }
            fn readdir(&self, _: &str) -> RemoteResult<Vec<RemoteDirEntry>> {
                Err(RemoteError::Disconnected)
            }
            fn lstat(&self, _: &str) -> RemoteResult<RemoteStat> {
                Err(RemoteError::Disconnected)
            }
            fn stat(&self, _: &str) -> RemoteResult<RemoteStat> {
                Err(RemoteError::Disconnected)
            }
            fn read_chunk(&self, _: &str, _: u64, _: usize) -> RemoteResult<Vec<u8>> {
                Err(RemoteError::Disconnected)
            }
            fn write_new(&self, _: &str, _: &[u8], _: u32) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn posix_rename(&self, _: &str, _: &str) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn rename(&self, _: &str, _: &str) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn remove(&self, _: &str) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn rmdir(&self, _: &str) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn mkdir(&self, _: &str, _: u32) -> RemoteResult<()> {
                Err(RemoteError::Disconnected)
            }
            fn exec(&self, _: &[&str]) -> RemoteResult<ExecOutput> {
                Ok(ExecOutput {
                    code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                })
            }
        }
    }

    /// Os dois `ssh -s sftp` que o app segura por Host, de mentira: o canal
    /// por Host (já conectado) e o painel de arquivos de `panel_of`. Devolve
    /// quando cada um caiu.
    pub(crate) struct SshChannels {
        pub(crate) queries: crate::ssh::query::SharedHostQueries,
        pub(crate) panels: crate::files::remote::SharedRemoteFiles,
        pub(crate) channel_dropped: Arc<std::sync::atomic::AtomicBool>,
        pub(crate) panel_dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl SshChannels {
        pub(crate) fn wire(manager: &SessionManager, host_id: &str, panel_of: SessionId) -> Self {
            use std::sync::atomic::{AtomicBool, Ordering};
            let queries = Arc::new(crate::ssh::query::HostQueries::new());
            let channel_dropped = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&channel_dropped);
            let canal = Arc::new(crate::ssh::query::HostQuery::new(
                "vps",
                Box::new(move |_| {
                    Ok(Arc::new(DroppedFs(Arc::clone(&flag)))
                        as Arc<dyn crate::files::remote::fs::RemoteFs>)
                }),
                Arc::new(crate::ssh::query::SystemClock),
            ));
            // Conecta de fato (o probe abre a conexão e a guarda).
            let _ = canal.host_probe();
            assert!(!channel_dropped.load(Ordering::SeqCst));
            queries.track_for_test(host_id, canal);

            let panels = Arc::new(crate::files::remote::RemoteFilesManager::new());
            let panel_dropped = Arc::new(AtomicBool::new(false));
            let fs = Arc::new(DroppedFs(Arc::clone(&panel_dropped)));
            panels
                .ensure(panel_of, || {
                    Ok(Arc::new(crate::files::remote::RemotePanel::new(
                        fs,
                        "vps".into(),
                        "/srv".into(),
                        crate::files::remote::RemoteContext::OutsideRepo,
                    )))
                })
                .unwrap();

            manager.attach_host_queries(Arc::clone(&queries));
            manager.attach_remote_files(Arc::clone(&panels));
            Self {
                queries,
                panels,
                channel_dropped,
                panel_dropped,
            }
        }

        pub(crate) fn channel_closed(&self, host_id: &str) -> bool {
            !self.queries.has_host(host_id)
                && self
                    .channel_dropped
                    .load(std::sync::atomic::Ordering::SeqCst)
        }

        pub(crate) fn panel_closed(&self, id: SessionId) -> bool {
            !self.panels.has_panel(id)
                && self.panel_dropped.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn live_ssh(manager: &SessionManager, host_id: &str) -> SessionId {
        let s = make(
            SessionKind::Ssh {
                host_id: host_id.into(),
            },
            SessionStatus::Running,
        );
        let id = s.id;
        manager.sessions.write().insert(id, s);
        id
    }

    /// O bug do dono: fechada a única sessão SSH, o canal por Host e o painel
    /// de arquivos seguiam com um `ssh -s sftp` cada, e o ControlMaster
    /// (`ControlPersist`) nunca caía. Fechar a aba, o pane ou o workspace
    /// passa por aqui (`dispose_shells`/`dispose_all`/`dispose_session_now`).
    #[test]
    fn fechar_a_ultima_sessao_do_host_fecha_o_canal_e_o_painel() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let id = live_ssh(&manager, "h1");
        let ch = SshChannels::wire(&manager, "h1", id);

        manager.dispose(&Arc::new(crate::pty::PtyPool::new()), id);

        assert!(ch.channel_closed("h1"), "o canal do Host sobreviveu");
        assert!(ch.panel_closed(id), "o painel de arquivos sobreviveu");
    }

    /// O canal é do Host: enquanto outra sessão dele estiver aberta, fica. O
    /// painel é da sessão: sai com ela. Reabrir conecta um canal novo.
    #[test]
    fn o_canal_fica_enquanto_houver_outra_sessao_do_host() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let a = live_ssh(&manager, "h1");
        let b = live_ssh(&manager, "h1");
        let ch = SshChannels::wire(&manager, "h1", a);
        let pool: SharedPtyPool = Arc::new(crate::pty::PtyPool::new());

        manager.dispose(&pool, a);
        assert!(ch.panel_closed(a));
        assert!(ch.queries.has_host("h1"), "fechou o canal com `b` aberta");

        manager.dispose(&pool, b);
        assert!(ch.channel_closed("h1"));

        // Reabrir: a próxima pergunta monta um canal novo (sem conectar aqui).
        let _ = ch.queries.get("h1", "vps");
        assert!(ch.queries.has_host("h1"));
    }

    /// Sessão de outro Host, ou encerrada deste, não segura o canal.
    #[test]
    fn sessao_encerrada_ou_de_outro_host_nao_segura_o_canal() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let manager = SessionManager::new(store);
        let id = live_ssh(&manager, "h1");
        let _other_host = live_ssh(&manager, "h2");
        let mut ended = make(
            SessionKind::Ssh {
                host_id: "h1".into(),
            },
            SessionStatus::Exited { code: 0 },
        );
        ended.connection = ConnectionState::Live;
        manager.sessions.write().insert(ended.id, ended);
        let ch = SshChannels::wire(&manager, "h1", id);

        manager.dispose(&Arc::new(crate::pty::PtyPool::new()), id);

        assert!(ch.channel_closed("h1"));
    }

    #[test]
    fn marco_de_login_poe_no_ar_e_grava_login_e_ultimo_acesso() {
        let (store, manager, id) = ssh_manager(false);
        manager.track_cano(id, cano::CanoLifecycle::connecting());
        assert!(store.load_hosts().unwrap()[0].last_connected_at.is_none());

        let when = Utc::now();
        let (decision, changed) = manager.apply_cano_login(id, when);
        assert_eq!(decision, cano::CanoDecision::Nothing);
        let session = changed.expect("mudou a conexão: tem de emitir");
        assert_eq!(session.connection, ConnectionState::Live);
        assert!(store.ssh_logged_in(id).unwrap());
        assert_eq!(
            store.load_hosts().unwrap()[0]
                .last_connected_at
                .map(|t| t.timestamp()),
            Some(when.timestamp())
        );
    }

    #[test]
    fn falha_de_conexao_vai_para_a_sessao_com_o_motivo() {
        let (_store, manager, id) = ssh_manager(false);
        manager.track_cano(id, cano::CanoLifecycle::connecting());
        let outcome = cano::CanoOutcome::NotLoggedIn {
            tail: b"Root@vps.example.test: Permission denied (publickey).\r\n".to_vec(),
        };
        let (decision, changed) = manager.apply_cano(id, |c| c.exited(&outcome, Utc::now()));
        assert_eq!(decision, cano::CanoDecision::Failed);
        let session = changed.unwrap();
        assert_eq!(session.connection, ConnectionState::Failed);
        assert_eq!(
            session.connection_failure.map(|f| f.reason),
            Some(crate::ssh::classify::FailureReason::AuthRefused)
        );
        let json = serde_json::to_value(manager.get(id).unwrap()).unwrap();
        assert_eq!(json["connection"], "failed");
        assert_eq!(json["connection_failure"]["reason"], "auth_refused");

        let (decision, changed) = manager.apply_cano(id, |c| c.retry(Utc::now()));
        assert_eq!(decision, cano::CanoDecision::Respawn);
        let session = changed.unwrap();
        assert_eq!(session.connection, ConnectionState::Connecting);
        assert!(session.connection_failure.is_none());
    }

    #[test]
    fn sessao_sem_ciclo_nao_decide_nada() {
        let (_store, manager, id) = ssh_manager(true);
        let (decision, changed) = manager.apply_cano(id, |c| c.retry(Utc::now()));
        assert_eq!(decision, cano::CanoDecision::Nothing);
        assert!(changed.is_none());
    }

    #[test]
    fn boot_esquece_sessao_ssh_que_nunca_autenticou() {
        let (store, manager, never) = ssh_manager(false);
        let logged = make(
            SessionKind::Ssh {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        store.upsert_session(&logged).unwrap();
        store.mark_ssh_logged_in(logged.id).unwrap();
        let shell = make(SessionKind::Shell, SessionStatus::Running);
        store.upsert_session(&shell).unwrap();
        manager.restore().unwrap();

        let reattach = manager.boot_ssh(StartupMode::Resume, Utc::now());

        assert!(manager.get(never).is_none());
        assert!(store.load_sessions().unwrap().iter().all(|s| s.id != never));
        assert!(manager.get(logged.id).is_some());
        assert!(manager.get(shell.id).is_some());
        assert_eq!(
            reattach.keys().copied().collect::<Vec<_>>(),
            vec![logged.id],
            "só a SSH com login religa; shell não é desta decisão"
        );
        assert_eq!(reattach[&logged.id].state(), ConnectionState::Connecting);
    }

    #[test]
    fn boot_que_mantem_o_layout_esquece_sem_login_e_nao_religa_nada() {
        let (store, manager, never) = ssh_manager(false);
        let logged = make(
            SessionKind::Ssh {
                host_id: "h1".into(),
            },
            SessionStatus::Running,
        );
        store.upsert_session(&logged).unwrap();
        store.mark_ssh_logged_in(logged.id).unwrap();
        manager.restore().unwrap();

        let reattach = manager.boot_ssh(StartupMode::KeepLayout, Utc::now());

        assert!(reattach.is_empty());
        assert!(manager.get(never).is_none());
        assert!(manager.get(logged.id).is_some());
    }

    #[test]
    fn restore_keeps_agents_downgrading_stale_live_status() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let running = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            SessionStatus::Running,
        );
        let done = make(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            SessionStatus::Exited { code: 0 },
        );
        for s in [&running, &done] {
            store.upsert_session(s).unwrap();
        }

        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();

        let listed = manager.list();
        assert_eq!(listed.len(), 2);
        for s in listed {
            if s.id == done.id {
                assert!(matches!(s.status, SessionStatus::Exited { code: 0 }));
            } else {
                assert!(matches!(s.status, SessionStatus::Exited { code: -1 }));
            }
        }
    }

    /// A transição do histórico sai do status anterior lido no MESMO lock em
    /// que o novo é gravado; repetir o mesmo status não devolve nada.
    #[test]
    fn apply_status_returns_previous_status_from_the_same_write() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_session(&make(
                SessionKind::Agent {
                    runner: AgentRunnerKind::ClaudeCode,
                },
                SessionStatus::Running,
            ))
            .unwrap();
        let manager = SessionManager::new(Arc::clone(&store));
        manager.restore().unwrap();
        let id = manager.list()[0].id;
        // O `restore` rebaixa o `Running` gravado; o teste parte de um vivo.
        manager.apply_status(id, SessionStatus::Running).unwrap();

        let idle = SessionStatus::Idle {
            summary: Some("pronto".into()),
        };
        let (prev, session) = manager.apply_status(id, idle.clone()).unwrap();
        assert_eq!(prev, SessionStatus::Running);
        assert_eq!(session.status, idle);
        assert!(manager.apply_status(id, idle.clone()).is_none());
        let (prev, _) = manager.apply_status(id, SessionStatus::Running).unwrap();
        assert_eq!(prev, idle);
    }
}
