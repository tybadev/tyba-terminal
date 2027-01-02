use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{params, Connection};

use crate::launch_config::{ConfigPaneRow, ConfigRow, ConfigTabRow, LaunchConfigRows, SlotRow};
use crate::layout::{LayoutRows, PaneRow, TabRow, WorkspaceRow};
use crate::session::redact::redact;
use crate::session::{Session, SessionId, SessionKind, SessionStatus};
use crate::ssh::tunnel::{SessionTunnel, Tunnel, TunnelState};
use crate::ssh::{Host, HostGroup};
use crate::worktree::Worktree;
use uuid::Uuid;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    repo_root TEXT,
    worktree TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    cwd TEXT,
    agent_conversation_id TEXT,
    agent_conversation_cwd TEXT,
    ssh_logged_in INTEGER NOT NULL DEFAULT 0,
    ssh_integration TEXT,
    profile TEXT,
    login_for TEXT,
    profile_mode TEXT,
    follows_cd INTEGER NOT NULL DEFAULT 0,
    profile_born_in TEXT
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS setup_consents (
    repo_root TEXT NOT NULL,
    script_hash TEXT NOT NULL,
    allowed INTEGER NOT NULL,
    decided_at TEXT NOT NULL,
    PRIMARY KEY (repo_root, script_hash)
);
CREATE TABLE IF NOT EXISTS config_consents (
    repo_root TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    allowed INTEGER NOT NULL,
    decided_at TEXT NOT NULL,
    PRIMARY KEY (repo_root, config_hash)
);
CREATE TABLE IF NOT EXISTS approval_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    repo_root TEXT,
    command TEXT NOT NULL,
    cwd TEXT,
    risk TEXT NOT NULL,
    decision TEXT NOT NULL,
    requested_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER NOT NULL,
    origin TEXT NOT NULL DEFAULT 'tyba',
    call_key TEXT,
    status TEXT NOT NULL DEFAULT 'resolved'
);
CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    name_locked INTEGER,
    repo_root TEXT,
    color TEXT,
    group_name TEXT,
    kind TEXT,
    position INTEGER NOT NULL,
    active_tab TEXT,
    side_view TEXT,
    side_ratio REAL,
    side_expanded INTEGER,
    launch_config_id TEXT,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tabs (
    id TEXT PRIMARY KEY,
    workspace_id TEXT,
    title TEXT,
    view TEXT,
    position INTEGER NOT NULL,
    active_pane TEXT,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS panes (
    id TEXT PRIMARY KEY,
    tab_id TEXT NOT NULL,
    parent_id TEXT,
    split TEXT,
    ratio REAL,
    position INTEGER,
    session_id TEXT
);
CREATE TABLE IF NOT EXISTS launch_config (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    repo_root TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'local',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS launch_config_slot (
    id TEXT PRIMARY KEY,
    config_id TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    cwd_rel TEXT,
    isolate INTEGER NOT NULL DEFAULT 0,
    initial_prompt TEXT,
    model TEXT,
    run_on_open INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS launch_config_tab (
    id TEXT PRIMARY KEY,
    config_id TEXT NOT NULL,
    title TEXT,
    view TEXT,
    position INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS launch_config_pane (
    id TEXT PRIMARY KEY,
    config_id TEXT NOT NULL,
    tab_id TEXT NOT NULL,
    parent_id TEXT,
    split TEXT,
    ratio REAL,
    position INTEGER,
    slot_id TEXT
);
CREATE INDEX IF NOT EXISTS launch_config_slot_by_config ON launch_config_slot (config_id);
CREATE INDEX IF NOT EXISTS launch_config_pane_by_config ON launch_config_pane (config_id);
CREATE TABLE IF NOT EXISTS host_group (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    color TEXT,
    notes TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS host (
    id TEXT PRIMARY KEY,
    alias TEXT NOT NULL UNIQUE,
    hostname TEXT NOT NULL,
    port INTEGER,
    username TEXT,
    identity_file TEXT,
    proxy_jump TEXT,
    group_id TEXT REFERENCES host_group(id) ON DELETE SET NULL,
    color TEXT,
    notes TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    tunnels TEXT,
    created_at TEXT NOT NULL,
    last_connected_at TEXT,
    auth_method TEXT NOT NULL DEFAULT 'auto',
    agent_key TEXT,
    integration_enabled INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS session_tunnel (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    listen_port INTEGER NOT NULL,
    listen_host TEXT,
    target_host TEXT,
    target_port INTEGER,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS session_tunnel_by_session ON session_tunnel (session_id);
CREATE TABLE IF NOT EXISTS session_shell (
    session_id TEXT PRIMARY KEY,
    hook_expected INTEGER,
    prompt_mode INTEGER
);
CREATE TABLE IF NOT EXISTS lsp_managed_consents (
    server_id TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    decided_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS command_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT,
    cwd TEXT,
    command TEXT NOT NULL,
    exit_code INTEGER,
    started_at_ms INTEGER NOT NULL,
    duration_ms INTEGER,
    import_key TEXT,
    host_id TEXT
);
CREATE INDEX IF NOT EXISTS command_history_by_time ON command_history (started_at_ms DESC);
CREATE INDEX IF NOT EXISTS command_history_by_cwd ON command_history (cwd, started_at_ms DESC);
CREATE TABLE IF NOT EXISTS block (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    command TEXT NOT NULL,
    exit_code INTEGER,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER NOT NULL,
    truncated INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    lines TEXT NOT NULL,
    alt_screen INTEGER NOT NULL DEFAULT 0,
    cwd TEXT
);
CREATE INDEX IF NOT EXISTS block_by_session ON block (session_id, id DESC);
CREATE TABLE IF NOT EXISTS block_checkpoint (
    session_id TEXT PRIMARY KEY,
    command TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    cols INTEGER NOT NULL,
    rows INTEGER NOT NULL,
    bytes BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS command_spec (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    command TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    description TEXT,
    UNIQUE(command, path, kind)
);
CREATE INDEX IF NOT EXISTS command_spec_by_command ON command_spec (command, path);
CREATE TABLE IF NOT EXISTS snippet (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    command TEXT NOT NULL,
    description TEXT,
    tags TEXT,
    created_at_ms INTEGER NOT NULL,
    uses INTEGER NOT NULL DEFAULT 0,
    last_used_at_ms INTEGER
);
-- Não perguntar mais para este comando, do convite de snippet: a
-- assinatura do curl (método, host e caminho, já redigida), nunca o comando.
-- Nasce aqui, em toda abertura, sem degrau de migração.
CREATE TABLE IF NOT EXISTS snippet_invite_refusal (
    signature TEXT PRIMARY KEY,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notification (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at_ms INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    session_title TEXT NOT NULL,
    agent TEXT,
    kind TEXT NOT NULL,
    category TEXT NOT NULL,
    approval_id INTEGER,
    pending INTEGER NOT NULL DEFAULT 0,
    decision TEXT,
    risk TEXT,
    command TEXT,
    detail TEXT,
    usage_window TEXT,
    usage_pct REAL,
    usage_resets_at INTEGER,
    read INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS notification_by_time ON notification (at_ms);
-- Contagens do turno de uma linha terminou ou falhou. Tabela à parte, e não
-- coluna em `notification`: nasce aqui, em toda abertura, sem degrau de
-- migração. Só números: caminho e prompt do turno nunca vêm para o disco.
CREATE TABLE IF NOT EXISTS notification_turn (
    notification_id INTEGER PRIMARY KEY,
    seq INTEGER NOT NULL,
    files INTEGER,
    insertions INTEGER NOT NULL,
    deletions INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    cost_usd REAL
);
-- O host, o evento e a ferramenta de uma linha `remote_agent` (SSH fase 2,
-- bloco 7). Tabela à parte, como `notification_turn`: nasce em toda
-- abertura, sem degrau. Nunca comando, `tool_input` nem caminho.
CREATE TABLE IF NOT EXISTS notification_remote (
    notification_id INTEGER PRIMARY KEY,
    host_id TEXT NOT NULL,
    event TEXT NOT NULL,
    tool_name TEXT
);
CREATE TABLE IF NOT EXISTS orbit_graph (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    dir TEXT NOT NULL,
    body_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    imported_hash TEXT,
    consented INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS orbit_integration (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    body_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    imported_hash TEXT,
    consented INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS orbit_role (
    name TEXT PRIMARY KEY,
    body_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    imported_hash TEXT
);
CREATE TABLE IF NOT EXISTS orbit_note_file (
    graph_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    dir TEXT NOT NULL,
    file TEXT NOT NULL,
    hash TEXT NOT NULL,
    cache_hash TEXT NOT NULL,
    conflict_disk TEXT,
    conflict_mine TEXT,
    PRIMARY KEY (graph_id, node_id)
);
CREATE TABLE IF NOT EXISTS orbit_template (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    body_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS orbit_run (
    id TEXT PRIMARY KEY,
    graph_id TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    status TEXT NOT NULL,
    body_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS orbit_run_by_graph ON orbit_run (graph_id, started_at_ms);
CREATE TABLE IF NOT EXISTS recent_folder (
    path TEXT PRIMARY KEY,
    last_opened_at_ms INTEGER NOT NULL,
    kind TEXT NOT NULL DEFAULT '{\"type\":\"shell\"}'
);
CREATE TABLE IF NOT EXISTS account_profile (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    color TEXT NOT NULL,
    folders TEXT NOT NULL,
    git_access TEXT NOT NULL,
    git_name TEXT,
    git_email TEXT,
    vars TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
";

/// Quantas pastas recentes o banco guarda. Mais do que a tela mostra
/// ([`RECENT_FOLDERS_SHOWN`]) para que pasta apagada do disco, filtrada na
/// leitura, não deixe a lista curta.
const RECENT_FOLDERS_KEPT: i64 = 20;

/// Quantas pastas recentes a tela inicial recebe.
const RECENT_FOLDERS_SHOWN: usize = 8;

/// Pasta local aberta pelo usuário, para a tela inicial. Ver
/// [`Store::touch_recent_folder`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RecentFolder {
    pub path: String,
    pub last_opened_at_ms: i64,
    /// Com o que a pasta foi aberta por último: é como o recente reabre.
    pub kind: SessionKind,
}

/// Teto do histórico. Sem ele a tabela cresce com o uso e nunca encolhe: é a
/// única do banco alimentada por cada Enter que o usuário dá. Dimensionado para
/// caber o histórico importado de anos de shell, não só o digitado no TYBA.
const COMMAND_HISTORY_CAP: i64 = 100_000;

/// Retenção de bloco por sessão, nas duas dimensões. Contagem sozinha não
/// protege de um bloco gigante; tamanho sozinho deixa a tabela crescer em
/// número. Poda os mais antigos primeiro.
const BLOCK_CAP_COUNT: i64 = 1_000;
const BLOCK_CAP_BYTES: i64 = 64 * 1024 * 1024;

/// Formato do payload de linhas. Versão desconhecida é IGNORADA na leitura —
/// um bloco gravado por uma versão futura não pode derrubar a sessão.
const BLOCK_VERSION: i64 = 1;

/// Quantos comandos distintos entram no ranking. O corte é por recência, então o
/// que fica de fora é o que ninguém procuraria de qualquer forma — e o fuzzy
/// roda sobre um conjunto limitado, não sobre a tabela inteira.
const HISTORY_CANDIDATES: i64 = 2_000;

/// Janela + escopo de repositório de `approval_history`, para o painel de
/// estatísticas. `?1` é o começo da janela em epoch ms, `?2` o repo (NULL =
/// todos).
///
/// A tabela não tem `repo_root` — quem sabe o repo é a sessão dona da linha.
/// Consequência que não dá para esconder: `remove_session` apaga a sessão e os
/// blocos dela, mas NÃO o `approval_history`. As aprovações de uma sessão
/// descartada continuam no banco sem dono, contam em "todos os repos" e somem
/// de qualquer escopo — o contrário seria atribuí-las a um repo que ninguém
/// tem como conferir.
///
/// `status = 'resolved'` porque a linha pendente (prompt nativo do Claude ainda
/// aberto) não é pedido decidido de nenhum jeito: contá-la no total inflaria o
/// denominador de todo percentual com algo que ainda pode virar qualquer coisa.
const APPROVAL_SCOPE: &str =
    "requested_at_ms >= ?1 AND (?2 IS NULL OR repo_root = ?2) AND status = 'resolved'";

/// Sessão de agente, a partir do `kind` serializado (`{\"type\":\"agent\",…}`).
///
/// Espera a sessão no alias `s`. O `json_valid` não é zelo: `json_extract` sobre
/// texto que não é JSON aborta a consulta INTEIRA com erro, e aí uma única linha
/// estragada em `sessions` deixaria o painel sem nada em vez de sem uma linha.
/// `CASE` é o único jeito garantido de curto-circuitar em SQLite — num `AND` o
/// otimizador pode reordenar os termos.
const AGENT_SESSION: &str =
    "CASE WHEN json_valid(s.kind) THEN json_extract(s.kind, '$.type') END = 'agent'";
/// Quantas linhas a lista **sem busca** agrega. Ela abre a paleta e roda sem
/// debounce, então não pode custar a tabela inteira: com 100 000 linhas isso é
/// 48 ms contra 10 ms sobre a janela. A busca com query ignora este limite.
const HISTORY_RECENT_ROWS: i64 = 20_000;

/// Corta o histórico no teto, mantendo as entradas **mais recentes por data**.
///
/// O corte não pode ser por `id`: entrada importada entra com `id` novo e data
/// velha, então cortar por ordem de inserção expulsaria justamente as linhas
/// vivas, que têm `id` menor. O `id` só desempata data igual, para o resultado
/// ser determinístico.
///
/// A guarda de `MIN`/`MAX` existe porque isto roda a cada comando: as duas são
/// O(1) no rowid, enquanto o `DELETE` percorre o índice de tempo até o teto.
/// O intervalo de `id` nunca é menor que a contagem de linhas, então quando ele
/// cabe no teto a tabela também cabe.
fn evict_command_history(conn: &Connection, cap: i64) -> Result<(), StoreError> {
    let span: i64 = conn.query_row(
        "SELECT IFNULL(MAX(id) - MIN(id) + 1, 0) FROM command_history",
        [],
        |row| row.get(0),
    )?;
    if span <= cap {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM command_history
         WHERE id IN (
             SELECT id FROM command_history
             ORDER BY started_at_ms DESC, id DESC
             LIMIT -1 OFFSET ?1
         )",
        params![cap],
    )?;
    Ok(())
}

/// Candidatos agregados por comando, de dentro de uma conexão já travada.
///
/// `recent_rows` limita **só a lista sem busca** — o "últimos comandos" que abre
/// a paleta. Agregar a tabela inteira para isso custa 48 ms com 100 000 linhas,
/// contra 10 ms sobre a janela; e o que sai da janela é justamente o que
/// ninguém veria numa lista de recentes. Com busca o limite não se aplica: ali o
/// ponto é alcançar o comando antigo, e o filtro em SQL já corta o volume.
#[allow(clippy::too_many_arguments)]
fn history_candidates_in(
    conn: &Connection,
    query: Option<&str>,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    session_id: Option<&str>,
    host_id: Option<&str>,
    filter: &crate::history::HistoryFilter,
    recent_rows: i64,
) -> Result<Vec<crate::history::HistoryCandidate>, StoreError> {
    let repo_prefix = repo_root.map(|root| format!("{}/", root.trim_end_matches('/')));
    let mut stmt = conn.prepare(
        "SELECT command,
                MAX(started_at_ms),
                COUNT(*),
                SUM(CASE WHEN exit_code = 0 THEN 1 ELSE 0 END),
                SUM(CASE WHEN exit_code IS NOT NULL THEN 1 ELSE 0 END),
                MAX(CASE WHEN cwd IS NOT NULL AND cwd = ?1 THEN 1 ELSE 0 END),
                MAX(CASE WHEN ?2 IS NOT NULL AND cwd IS NOT NULL
                          AND (cwd = ?3 OR cwd LIKE ?2 ESCAPE '\\')
                         THEN 1 ELSE 0 END),
                MAX(cwd),
                MAX(CASE WHEN ?14 IS NOT NULL AND host_id = ?14 THEN 1 ELSE 0 END)
         FROM (SELECT command, cwd, exit_code, started_at_ms, host_id
                 FROM command_history
                -- Regra 19: numa sessão do Host entra o dele e o local; numa
                -- sessão local, comando que só existe no remoto NÃO é
                -- sugerido — rodá-lo aqui seria rodar outra coisa.
                WHERE (host_id IS NULL OR host_id = ?14)
                  AND (?5 IS NULL OR command LIKE ?5 ESCAPE '\\')
                  AND (?7 IS NULL OR cwd = ?7)
                  AND (?8 IS NULL OR cwd = ?9 OR cwd LIKE ?8 ESCAPE '\\')
                  AND (?10 IS NULL OR session_id = ?10)
                  -- Desconhecido nunca é fracasso: bash e fish não gravam
                  -- código, e contá-los como falha encheria a lista de comando
                  -- que ninguém sabe se falhou.
                  AND (?11 IS NULL
                       OR (exit_code IS NOT NULL
                           AND ((?11 = 1 AND exit_code != 0)
                                OR (?11 = 0 AND exit_code = 0))))
                  AND (?12 IS NULL OR duration_ms >= ?12)
                  AND (?13 IS NULL OR started_at_ms >= ?13)
                ORDER BY started_at_ms DESC
                LIMIT ?6)
         GROUP BY command
         ORDER BY MAX(started_at_ms) DESC
         LIMIT ?4",
    )?;
    let like = repo_prefix
        .as_deref()
        .map(|prefix| format!("{}%", escape_like(prefix)));
    let matching = query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(subsequence_like);
    // `-1` é "sem limite" no SQLite.
    let scan = if matching.is_some() { -1 } else { recent_rows };

    // Os parâmetros do escopo são SEPARADOS dos que marcam `in_cwd`/`in_repo`:
    // aqueles servem ao ranqueamento e valem em qualquer escopo. Escopo pedido
    // sem o dado correspondente (cwd desconhecido, fora de repo) vira no-op —
    // devolver vazio ali seria punir o usuário por um estado que não é dele.
    use crate::history::HistoryScope;
    let scope_cwd = (filter.scope == HistoryScope::Cwd).then_some(cwd).flatten();
    let scope_repo_like = (filter.scope == HistoryScope::Repo)
        .then_some(like.as_deref())
        .flatten();
    let scope_repo_root = (filter.scope == HistoryScope::Repo)
        .then_some(repo_root)
        .flatten();
    let scope_session = (filter.scope == HistoryScope::Session)
        .then_some(session_id)
        .flatten();

    let rows = stmt
        .query_map(
            params![
                cwd,
                like,
                repo_root,
                HISTORY_CANDIDATES,
                matching,
                scan,
                scope_cwd,
                scope_repo_like,
                scope_repo_root,
                scope_session,
                filter.outcome_tag(),
                filter.min_duration_ms,
                filter.since_ms,
                host_id,
            ],
            |row| {
                Ok(crate::history::HistoryCandidate {
                    command: row.get(0)?,
                    last_used_at_ms: row.get(1)?,
                    uses: row.get::<_, i64>(2)?.max(0) as u32,
                    successes: row.get::<_, i64>(3)?.max(0) as u32,
                    known_exit_codes: row.get::<_, i64>(4)?.max(0) as u32,
                    in_cwd: row.get::<_, i64>(5)? != 0,
                    in_repo: row.get::<_, i64>(6)? != 0,
                    cwd: row.get(7)?,
                    in_host: row.get::<_, i64>(8)? != 0,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Padrão de LIKE que aceita o mesmo que o fuzzy: os caracteres da busca em
/// ordem, com qualquer coisa entre eles.
///
/// Um `%termo%` cru recusaria o que o `SkimMatcherV2` aceita — `cgt` casa com
/// `cargo test` no fuzzy e não casaria no LIKE. Como este filtro roda **antes**
/// do fuzzy, ele precisa deixar passar um superconjunto, ou a busca perde
/// resultado que hoje encontra.
fn subsequence_like(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() * 2 + 1);
    pattern.push('%');
    for ch in query.chars() {
        match ch {
            '\\' => pattern.push_str("\\\\"),
            '%' => pattern.push_str("\\%"),
            '_' => pattern.push_str("\\_"),
            other => pattern.push(other),
        }
        pattern.push('%');
    }
    pattern
}

/// `_` e `%` são curinga no LIKE, e caminho de repo pode conter os dois — sem
/// escapar, `/tmp/a_b` casaria com `/tmp/axb`.
fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("uuid: {0}")]
    Uuid(#[from] uuid::Error),
    #[error("time: {0}")]
    Time(#[from] chrono::ParseError),
    #[error("sessão inexistente: {0}")]
    NoSuchSession(SessionId),
}

/// Versão de schema que este binário espera, em `PRAGMA user_version`.
///
/// 1 — linha de base. Estas colunas eram `ALTER TABLE ... ADD COLUMN` disparado
///     a cada abertura do banco e engolido com `let _ =`: em toda máquina que já
///     tinha usado o app, as catorze falhavam, todo boot, para nada.
/// 2 — `sessions.scrollback` sai. Ninguém lia a coluna, e output de terminal
///     parado no disco contraria o princípio #10 do CLAUDE.md.
/// 3 — `command_history.import_key` entra, com o índice único que dá a
///     idempotência do import de histórico.
/// 4 — `sessions.agent_conversation_id` entra: o id nativo da conversa do
///     agente, que é o que permite oferecer retomá-la depois de reabrir o app.
/// 5 — `approval_history.repo_root` entra, com backfill: a aprovação passa a
///     saber de qual repositório ela é, em vez de perguntar a uma sessão que
///     pode já ter sido removida.
/// 6 — `command_spec` é SEMEADA. A tabela nasce no [`SCHEMA`] (que roda em toda
///     abertura), mas encher só pode acontecer uma vez — e num degrau, não a
///     cada boot, senão o app paga a conferência de milhares de linhas para
///     nada. Degrau próprio também porque banco que já existe está carimbado
///     na 5: sem ele, só quem instalasse do zero teria a base.
/// 7 — `command_spec` é resemeada com o que o artefato ganhou depois.
/// 8 — `host.auth_method` e `host.agent_key` entram, e `sessions.ssh_logged_in`
///     com backfill `1` para toda sessão SSH que já existe: elas estavam vivas
///     antes da coluna, e sem o backfill o boot as esqueceria. Conferido em
///     2026-09-16: nenhuma branch remota usava versão acima de 7.
/// 9 — `host.integration_enabled`, `sessions.ssh_integration` e
///     `command_history.host_id` (com o índice por Host) entram juntos.
/// 10 — `approval_history.origin`, `.call_key` e `.status` entram, com o
///     índice `(session_id, status)`: o histórico passa a registrar também o
///     amarelo que o prompt nativo do Claude decidiu, marcado como deduzido
///     (`claude_native_inferred`) e nascendo `pending` até o `PostToolUse` ou
///     o fechamento. Linha antiga fica `tyba`/`resolved` pelos defaults — é o
///     que ela era. Conferido em 2026-09-23: nenhuma outra branch usava 10.
/// 11 — `command_spec` é resemeada de novo: a base ganhou `ls`, `cat`,
///     `grep`, `find`, a árvore do `docker compose` e o nome longo de cada
///     flag (`--all` além de `-a`). Mesmo motivo do 7. Conferido em
///     2026-10-12: nenhuma branch local usava 11.
/// 12 — `sessions.agent_conversation_cwd` entra: a pasta em que a conversa do
///     agente rodava, em par com `agent_conversation_id`. É o que deixa o
///     shell restaurado retomar a conversa mesmo depois de um `cd`. Conferido
///     em 2026-10-14: nenhuma branch local nem remota usava 12.
/// 13 — `command_spec` é resemeada mais uma vez: a base ganhou os comandos de
///     sistema (`tar`, `rsync`, `chmod`, `kill`, `sed`…) e de linguagem (`node`,
///     `python`, `go`, `uv`…). Mesmo motivo do 7. Conferido em 2026-10-14:
///     nenhuma branch local nem remota usava 13.
/// 14 — `launch_config_slot.model` e `.run_on_open` entram: o modelo do
///     agente Claude do slot e o "rodar ao abrir" do slot de shell. Os dois
///     nascem vazios/desligados — a configuração que já existia continua
///     abrindo do jeito de antes. Conferido em 2026-10-15: nenhuma branch
///     local nem remota usava 14.
/// 15 — `maestro_graph`, `maestro_integration` e `maestro_run` passam a
///     `orbit_*` (o recurso se chamava Maestro), com os dados. Conferido em
///     2026-10-16: nenhuma branch local nem remota usava 15.
/// 16 — `sessions.profile` e `sessions.login_for` entram (Perfis, v2.1): o
///     perfil de conta em que a sessão nasceu e a conta da aba de login.
///     Nascem vazias: sessão de antes não tem perfil. Conferido em
///     2026-12-11: nenhuma branch remota usava 16.
/// 17 — `sessions.profile_mode` entra (perfil na sessão, v2.1.2): o JSON do
///     [`crate::session::ProfileMode`]. NULL vale Automático, salvo a aba de
///     login, que sempre foi fixa ([`legacy_profile_mode`]). Junto,
///     `sessions.follows_cd` (o shell nasceu com o gancho que segue o `cd`) e
///     `sessions.profile_born_in` (o perfil do spawn): o shell religado do
///     daemon depois de reabrir o app continua seguindo o `cd`. Conferido em
///     2026-12-15: nenhuma branch remota usava 17.
/// 18 — `recent_folder.kind` entra: com o que a pasta foi aberta por último
///     (o JSON do [`SessionKind`], como em `sessions.kind`). Linha antiga vale
///     shell, que é como o recente abria. Conferido em 2027-01-01: nenhuma
///     branch local nem remota usava 18.
///
/// Degrau próprio para cada um, e nunca linha nova na [`BASELINE_COLUMNS`]: a
/// base só roda em banco na versão 0, então quem já subiu de versão nunca mais
/// passaria por ela e ficaria sem a coluna.
///
/// **Ao acrescentar um degrau, confira se outra branch em andamento não escolheu
/// o mesmo número.** Foi o que aconteceu entre estes dois: nasceram os dois como
/// 3, e o segundo a entrar nunca rodaria — `migrate` corta em
/// `from >= SCHEMA_VERSION` antes de olhar degrau nenhum. O teste discriminante
/// de cada um passa isolado, porque simula o banco na versão anterior, que é
/// justamente o caso em que ambos rodam.
const SCHEMA_VERSION: i64 = 18;

/// Colunas da versão 1, na ordem em que nasceram. Guardadas por `table_info` em
/// vez de tentadas às cegas porque os três estados possíveis convergem aqui: o
/// banco novo já as tem pelo `SCHEMA`, o banco de quem usava o app as ganhou
/// pelos ALTERs antigos, e só um banco de origem incerta chega sem alguma.
const BASELINE_COLUMNS: &[(&str, &str, &str)] = &[
    ("tabs", "workspace_id", "TEXT"),
    ("tabs", "view", "TEXT"),
    ("workspaces", "color", "TEXT"),
    ("workspaces", "group_name", "TEXT"),
    ("workspaces", "kind", "TEXT"),
    ("workspaces", "side_view", "TEXT"),
    ("workspaces", "side_ratio", "REAL"),
    ("workspaces", "side_expanded", "INTEGER"),
    ("workspaces", "name_locked", "INTEGER"),
    ("workspaces", "launch_config_id", "TEXT"),
    // Sem o cwd não há como reabrir a sessão na mesma pasta: o PTY morre com o
    // app e o pane fica órfão. É o que faz a tab sumir no reopen (#50).
    ("sessions", "cwd", "TEXT"),
    ("host", "tunnels", "TEXT"),
    ("block", "alt_screen", "INTEGER NOT NULL DEFAULT 0"),
    ("block", "cwd", "TEXT"),
];

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, StoreError> {
    // `PRAGMA` não aceita parâmetro ligado; `table` vem de constante do próprio
    // código, nunca de entrada externa.
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Migração por degrau, guardada por `PRAGMA user_version`.
///
/// Roda depois do `SCHEMA`, que só cria o que falta: num banco novo tudo já
/// nasceu na forma final e os degraus são no-op — o que os deixa passar é
/// justamente a checagem de coluna, não a versão.
///
/// # Um degrau que não pega não é motivo para perder o banco
///
/// Erro de degrau **não** sobe como `Err`. As instruções que este `migrate`
/// substituiu eram `let _ = conn.execute(...)`, engolidas de propósito; trocar
/// isso por `?` transformaria estados de banco que hoje só degradam — índice,
/// view ou trigger sobrando sobre `sessions.scrollback`, banco editado à mão,
/// restauração parcial de backup — em `Store::open` devolvendo `Err`. E o que
/// há do outro lado do `Err` é o `open_store` caindo para um banco **em
/// memória**: o usuário abre o app depois de atualizar, não encontra nenhuma
/// sessão, nenhum layout e nenhum histórico, e tudo que fizer nessa abertura
/// morre com o processo. Isto rodaria na primeira abertura de todo mundo.
///
/// Então o degrau que falha vira linha no relatório, e o banco do disco segue
/// sendo o banco. Fatal de verdade — não dá para ler `user_version`, não dá
/// para carimbar a versão nova — continua subindo como `Err`: aí o arquivo não
/// é um banco utilizável e cair para memória é a única saída que ainda tem app.
///
/// # A versão só anda até o degrau contíguo que pegou
///
/// Carimbar `SCHEMA_VERSION` com degrau pendente marcaria como concluída uma
/// migração que não aconteceu, e ela nunca mais seria tentada. Todos os degraus
/// **rodam** de todo jeito (o 2 tira output de terminal do disco — princípio
/// #10 —, e adiar isso porque o 1 falhou seria o pior dos dois mundos), mas a
/// versão gravada é a do último que pegou sem buraco antes dele. O custo de
/// ficar para trás é reexecutar um punhado de `PRAGMA table_info` por abertura,
/// até a próxima que der certo.
/// A base de subcomando e flag, extraída dos specs do Fig em tempo de build.
///
/// Derivada de `withfig/autocomplete`, MIT, Copyright (c) 2021 Hercules Labs
/// Inc. (Fig) — o aviso completo está em `THIRD_PARTY_NOTICES.md`.
///
/// Formato: uma linha por entrada, campos separados por TAB — `command`,
/// `path`, `kind`, `description`. TAB porque nenhum nome de comando, caminho ou
/// flag o contém, e descrição com tabulação seria a exceção que o extrator já
/// não produz.
///
/// Texto e não SQL: o `INSERT` fica aqui, num lugar só, em vez de repetido
/// milhares de vezes no artefato gerado — e o artefato deixa de poder executar
/// qualquer coisa que não seja dado.
const COMMAND_SPEC_SEED: &str = include_str!("command_spec.tsv");

/// Enche a `command_spec`, uma vez, no degrau 6.
fn seed_command_spec(conn: &Connection) -> Result<(), StoreError> {
    // Uma transação para as 6.774 linhas. Sem ela cada `INSERT` vira uma
    // transação própria, com o fsync que vem junto — e o degrau, que roda uma
    // vez na vida do banco do usuário, passou a rodar em TODO teste que abre um
    // `Store`. A suíte foi de 1,1s para 7,5s, e foi assim que isto apareceu.
    conn.execute_batch("BEGIN")?;
    let resultado = seed_rows(conn);
    match resultado {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

fn seed_rows(conn: &Connection) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO command_spec (command, path, kind, description)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for linha in COMMAND_SPEC_SEED.lines() {
        if linha.is_empty() {
            continue;
        }
        let mut campos = linha.split('\t');
        let (Some(command), Some(path), Some(kind)) = (campos.next(), campos.next(), campos.next())
        else {
            continue;
        };
        // Descrição ausente é `None`, não string vazia: a lista mostra coluna
        // quando há texto, e `""` faria aparecer uma coluna vazia.
        let description = campos.next().filter(|d| !d.is_empty());
        stmt.execute(params![command, path, kind, description])?;
    }
    Ok(())
}

/// Degrau 8 numa transação só: coluna sem backfill seria pior que coluna
/// nenhuma — a próxima tentativa veria a coluna pronta, pularia o backfill, e
/// as sessões SSH vivas seriam esquecidas no boot.
fn migrate_ssh_auth(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        if !has_column(conn, "host", "auth_method")? {
            conn.execute(
                "ALTER TABLE host ADD COLUMN auth_method TEXT NOT NULL DEFAULT 'auto'",
                [],
            )?;
        }
        if !has_column(conn, "host", "agent_key")? {
            conn.execute("ALTER TABLE host ADD COLUMN agent_key TEXT", [])?;
        }
        if !has_column(conn, "sessions", "ssh_logged_in")? {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN ssh_logged_in INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
            conn.execute(
                "UPDATE sessions SET ssh_logged_in = 1
                 WHERE json_valid(kind) AND json_extract(kind, '$.type') = 'ssh'",
                [],
            )?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// Degrau 9, numa transação só, pelo mesmo motivo do 8: a coluna e o índice do
/// histórico por Host nascem juntos ou não nascem — o ranking da regra 19
/// consulta os dois.
///
/// Conferido em 2026-09-17: nenhuma branch remota usava versão acima de 8.
fn migrate_ssh_integration(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        if !has_column(conn, "host", "integration_enabled")? {
            // Ligada por padrão: o Host que já existia passa a integrar sem o
            // dono precisar reabrir o formulário.
            conn.execute(
                "ALTER TABLE host ADD COLUMN integration_enabled INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        if !has_column(conn, "sessions", "ssh_integration")? {
            // SEM backfill, e é o ponto: linha ausente = sessão que já estava
            // viva quando esta versão chegou (regra 12). Preencher aqui com
            // qualquer valor apagaria justamente o que distingue as duas.
            conn.execute("ALTER TABLE sessions ADD COLUMN ssh_integration TEXT", [])?;
        }
        if !has_column(conn, "command_history", "host_id")? {
            conn.execute("ALTER TABLE command_history ADD COLUMN host_id TEXT", [])?;
        }
        // O índice nasce AQUI e nunca no `SCHEMA`, como o de `import_key`.
        // `SCHEMA` roda a cada abertura, ANTES desta migração: num banco na
        // versão 8 a coluna ainda não existe, o `CREATE INDEX` devolve "no such
        // column: host_id" e o `Store::open` inteiro vira `Err` — que é o
        // caminho que derruba o usuário para um banco em memória, sem sessão,
        // sem layout e sem histórico. Pego pelo teste do degrau 8 → 9.
        conn.execute(
            "CREATE INDEX IF NOT EXISTS command_history_by_host
             ON command_history (host_id, started_at_ms DESC)",
            [],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// Degrau 16, numa transação só: as duas colunas andam juntas (a aba de
/// login sem o perfil dela não teria sentido).
fn migrate_profile_columns(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        if !has_column(conn, "sessions", "profile")? {
            conn.execute("ALTER TABLE sessions ADD COLUMN profile TEXT", [])?;
        }
        if !has_column(conn, "sessions", "login_for")? {
            conn.execute("ALTER TABLE sessions ADD COLUMN login_for TEXT", [])?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// Degrau 17: o modo de perfil da sessão (NULL = Automático), o gancho e o
/// perfil de nascimento. Nascem vazios: sessão de antes não tem gancho.
fn migrate_profile_mode_column(conn: &Connection) -> Result<(), StoreError> {
    if !has_column(conn, "sessions", "profile_mode")? {
        conn.execute("ALTER TABLE sessions ADD COLUMN profile_mode TEXT", [])?;
    }
    if !has_column(conn, "sessions", "follows_cd")? {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN follows_cd INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column(conn, "sessions", "profile_born_in")? {
        conn.execute("ALTER TABLE sessions ADD COLUMN profile_born_in TEXT", [])?;
    }
    Ok(())
}

/// Degrau 18: com o que cada pasta recente foi aberta. Linha antiga = shell.
fn migrate_recent_folder_kind(conn: &Connection) -> Result<(), StoreError> {
    if !has_column(conn, "recent_folder", "kind")? {
        conn.execute(
            "ALTER TABLE recent_folder
             ADD COLUMN kind TEXT NOT NULL DEFAULT '{\"type\":\"shell\"}'",
            [],
        )?;
    }
    Ok(())
}

/// Degrau 10, numa transação só: as três colunas e o índice nascem juntos. O
/// fechamento das pendentes por sessão consulta `status` pelo índice, e linha
/// com `origin` sem `status` não teria como dizer se já foi decidida.
///
/// O índice nasce AQUI e nunca no `SCHEMA`, pelo mesmo motivo do degrau 9: o
/// `SCHEMA` roda antes da migração, e num banco na 9 a coluna `status` ainda
/// não existe — o `CREATE INDEX` derrubaria o `Store::open` inteiro.
fn migrate_approval_origin(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        if !has_column(conn, "approval_history", "origin")? {
            // Toda linha que já existe foi decidida pelo gate do TYBA: o
            // default é a verdade dela, não um palpite.
            conn.execute(
                "ALTER TABLE approval_history ADD COLUMN origin TEXT NOT NULL DEFAULT 'tyba'",
                [],
            )?;
        }
        if !has_column(conn, "approval_history", "call_key")? {
            conn.execute("ALTER TABLE approval_history ADD COLUMN call_key TEXT", [])?;
        }
        if !has_column(conn, "approval_history", "status")? {
            conn.execute(
                "ALTER TABLE approval_history ADD COLUMN status TEXT NOT NULL DEFAULT 'resolved'",
                [],
            )?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS approval_history_by_session_status
             ON approval_history (session_id, status)",
            [],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// Degrau 14, numa transação só pelo mesmo motivo do 8: as duas colunas são as
/// opções do mesmo slot, e o `SELECT` do load lê as duas — com uma só, toda
/// launch config deixaria de carregar.
fn migrate_launch_slot_options(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        if !has_column(conn, "launch_config_slot", "model")? {
            conn.execute("ALTER TABLE launch_config_slot ADD COLUMN model TEXT", [])?;
        }
        if !has_column(conn, "launch_config_slot", "run_on_open")? {
            conn.execute(
                "ALTER TABLE launch_config_slot
                 ADD COLUMN run_on_open INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

/// Tabelas do grafo de antes do nome Orbit (o recurso se chamava Maestro) e a
/// nova de cada uma, com as colunas — as mesmas nos dois lados.
const ORBIT_LEGACY_TABLES: &[(&str, &str, &str)] = &[
    (
        "maestro_graph",
        "orbit_graph",
        "id, name, dir, body_json, updated_at_ms, imported_hash, consented",
    ),
    (
        "maestro_integration",
        "orbit_integration",
        "id, name, body_json, updated_at_ms, imported_hash, consented",
    ),
    (
        "maestro_run",
        "orbit_run",
        "id, graph_id, started_at_ms, finished_at_ms, status, body_json",
    ),
];

/// Degrau 15: `maestro_*` → `orbit_*`. As tabelas novas já nasceram vazias
/// pelo [`SCHEMA`], então é cópia e não `RENAME`: as linhas vão para a nova e
/// a antiga sai (o índice dela vai junto). Numa transação só — copiar sem
/// apagar deixaria a próxima tentativa copiar de novo por cima do que o dono
/// editou depois; apagar sem copiar perderia os grafos.
fn migrate_orbit_tables(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN")?;
    let result = (|| -> Result<(), StoreError> {
        for (old, new, columns) in ORBIT_LEGACY_TABLES {
            let exists: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                params![old],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            // Nomes vêm da constante acima, nunca de entrada externa.
            conn.execute(
                &format!("INSERT OR IGNORE INTO {new} ({columns}) SELECT {columns} FROM {old}"),
                [],
            )?;
            conn.execute(&format!("DROP TABLE {old}"), [])?;
        }
        // As saídas de cada nó guardam o caminho absoluto do arquivo, dentro
        // de `<perfil>/maestro/runs/`; a pasta muda para `orbit/runs/` no boot
        // (`orbit::run::default_root`). No JSON, a barra invertida do Windows
        // vem dobrada.
        conn.execute(
            "UPDATE orbit_run SET body_json =
                replace(replace(body_json, '/maestro/runs/', '/orbit/runs/'),
                        '\\\\maestro\\\\runs\\\\', '\\\\orbit\\\\runs\\\\')
             WHERE body_json LIKE '%maestro%'",
            [],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

fn migrate(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let from: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if from >= SCHEMA_VERSION {
        return Ok(Vec::new());
    }

    let mut skipped: Vec<String> = Vec::new();

    let baseline_applied = if from < 1 {
        let mut applied = true;
        for (table, column, kind) in BASELINE_COLUMNS {
            match has_column(conn, table, column) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    skipped.push(format!("{table}.{column}: {e}"));
                    applied = false;
                    continue;
                }
            }
            if let Err(e) = conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                [],
            ) {
                skipped.push(format!("{table}.{column}: {e}"));
                applied = false;
            }
        }
        applied
    } else {
        true
    };

    let scrollback_applied = if from < 2 {
        match has_column(conn, "sessions", "scrollback") {
            Ok(true) => match conn.execute("ALTER TABLE sessions DROP COLUMN scrollback", []) {
                Ok(_) => true,
                Err(e) => {
                    skipped.push(format!("sessions.scrollback: {e}"));
                    false
                }
            },
            Ok(false) => true,
            Err(e) => {
                skipped.push(format!("sessions.scrollback: {e}"));
                false
            }
        }
    } else {
        true
    };

    // A chave que torna o import idempotente. **Não** entra em
    // `BASELINE_COLUMNS`: quem já está na versão 2 nunca mais roda o degrau 1, e
    // ficaria com a tabela sem a coluna enquanto o import a consulta.
    let import_key_applied = if from < 3 {
        let mut applied = true;
        match has_column(conn, "command_history", "import_key") {
            Ok(true) => {}
            Ok(false) => {
                if let Err(e) =
                    conn.execute("ALTER TABLE command_history ADD COLUMN import_key TEXT", [])
                {
                    skipped.push(format!("command_history.import_key: {e}"));
                    applied = false;
                }
            }
            Err(e) => {
                skipped.push(format!("command_history.import_key: {e}"));
                applied = false;
            }
        }
        // Só depois da coluna existir, e é este índice que dá a idempotência: no
        // SQLite NULL não colide com NULL em índice UNIQUE, então a linha viva
        // (chave nula) não é afetada por ele.
        if applied {
            if let Err(e) = conn.execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS command_history_import_key
                 ON command_history (import_key)",
                [],
            ) {
                skipped.push(format!("command_history_import_key: {e}"));
                applied = false;
            }
        }
        applied
    } else {
        true
    };

    let conversation_applied = if from < 4 {
        match has_column(conn, "sessions", "agent_conversation_id") {
            Ok(true) => true,
            Ok(false) => match conn.execute(
                "ALTER TABLE sessions ADD COLUMN agent_conversation_id TEXT",
                [],
            ) {
                Ok(_) => true,
                Err(e) => {
                    skipped.push(format!("sessions.agent_conversation_id: {e}"));
                    false
                }
            },
            Err(e) => {
                skipped.push(format!("sessions.agent_conversation_id: {e}"));
                false
            }
        }
    } else {
        true
    };

    // A aprovação passa a carregar o repositório em vez de perguntá-lo à
    // sessão. O backfill recupera o que ainda dá: linha cuja sessão sobreviveu
    // ganha o repo dela; linha órfã fica com NULL, que é honesto — ninguém tem
    // como saber a qual repositório ela pertencia.
    let approval_repo_applied = if from < 5 {
        let mut applied = true;
        match has_column(conn, "approval_history", "repo_root") {
            Ok(true) => {}
            Ok(false) => {
                if let Err(e) =
                    conn.execute("ALTER TABLE approval_history ADD COLUMN repo_root TEXT", [])
                {
                    skipped.push(format!("approval_history.repo_root: {e}"));
                    applied = false;
                }
            }
            Err(e) => {
                skipped.push(format!("approval_history.repo_root: {e}"));
                applied = false;
            }
        }
        if applied {
            if let Err(e) = conn.execute(
                "UPDATE approval_history
                 SET repo_root = (
                     SELECT s.repo_root FROM sessions s
                     WHERE s.id = approval_history.session_id)
                 WHERE repo_root IS NULL",
                [],
            ) {
                skipped.push(format!("approval_history.repo_root (backfill): {e}"));
                applied = false;
            }
        }
        applied
    } else {
        true
    };

    // A semente da base de specs. A tabela já nasceu no `SCHEMA`; aqui ela
    // ENCHE, e uma vez só.
    //
    // `INSERT OR IGNORE` contra o índice único `(command, path, kind)`: se este
    // degrau rodar duas vezes — banco restaurado de backup, degrau anterior que
    // falhou e não carimbou —, a base não duplica porque o banco recusa, não
    // porque alguém acertou a contabilidade. É a mesma escolha do import de
    // histórico.
    // O degrau 7 é a MESMA semeadura de novo, e por isso divide a variável com o
    // degrau 6. O artefato cresce entre versões do app — os 171 `openssl`
    // entraram depois —, e sem reesemear as linhas novas chegariam só em
    // instalação nova: quem já usa o app está carimbado na 6, e `migrate` corta
    // em `from >= SCHEMA_VERSION` antes de olhar degrau nenhum.
    //
    // Falha aqui devolve 5, não 6, e isso está certo nos dois sentidos: com
    // `from = 0` o degrau 6 é justamente esta semeadura, que não aconteceu; com
    // `from = 6` o `reached > from` abaixo recusa o retrocesso e o carimbo fica
    // onde estava.
    let spec_seed_applied = if from < 7 {
        match seed_command_spec(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("command_spec: {e}"));
                false
            }
        }
    } else {
        true
    };

    let ssh_auth_applied = if from < 8 {
        match migrate_ssh_auth(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("ssh auth (degrau 8): {e}"));
                false
            }
        }
    } else {
        true
    };

    let ssh_integration_applied = if from < 9 {
        match migrate_ssh_integration(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("ssh integration (degrau 9): {e}"));
                false
            }
        }
    } else {
        true
    };

    let approval_origin_applied = if from < 10 {
        match migrate_approval_origin(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("approval_history origem (degrau 10): {e}"));
                false
            }
        }
    } else {
        true
    };

    // Degrau 11: a mesma semeadura, pelo mesmo motivo do 7 — o artefato
    // cresceu, e quem já está carimbado só recebe o que cresceu por aqui.
    // Abaixo de 7 a semeadura acima JÁ usou o artefato de hoje; rodá-la de novo
    // seria pagar a conferência de milhares de linhas para nada.
    let spec_reseed_applied = if (7..11).contains(&from) {
        match seed_command_spec(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("command_spec (degrau 11): {e}"));
                false
            }
        }
    } else {
        true
    };

    let conversation_cwd_applied = if from < 12 {
        match has_column(conn, "sessions", "agent_conversation_cwd") {
            Ok(true) => true,
            Ok(false) => match conn.execute(
                "ALTER TABLE sessions ADD COLUMN agent_conversation_cwd TEXT",
                [],
            ) {
                Ok(_) => true,
                Err(e) => {
                    skipped.push(format!("sessions.agent_conversation_cwd: {e}"));
                    false
                }
            },
            Err(e) => {
                skipped.push(format!("sessions.agent_conversation_cwd: {e}"));
                false
            }
        }
    } else {
        true
    };

    // Degrau 13: a mesma semeadura do 11, de novo porque o artefato cresceu.
    // Abaixo de 11 a semeadura do degrau 6 ou do 11 já usou o artefato de hoje.
    let spec_reseed_13_applied = if (11..13).contains(&from) {
        match seed_command_spec(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("command_spec (degrau 13): {e}"));
                false
            }
        }
    } else {
        true
    };

    let launch_slot_options_applied = if from < 14 {
        match migrate_launch_slot_options(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("launch_config_slot opções (degrau 14): {e}"));
                false
            }
        }
    } else {
        true
    };

    let orbit_tables_applied = if from < 15 {
        match migrate_orbit_tables(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("tabelas do Orbit (degrau 15): {e}"));
                false
            }
        }
    } else {
        true
    };

    let profile_columns_applied = if from < 16 {
        match migrate_profile_columns(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("sessions.profile/login_for (degrau 16): {e}"));
                false
            }
        }
    } else {
        true
    };

    let profile_mode_applied = if from < 17 {
        match migrate_profile_mode_column(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("sessions.profile_mode (degrau 17): {e}"));
                false
            }
        }
    } else {
        true
    };

    let recent_folder_kind_applied = if from < 18 {
        match migrate_recent_folder_kind(conn) {
            Ok(()) => true,
            Err(e) => {
                skipped.push(format!("recent_folder.kind (degrau 18): {e}"));
                false
            }
        }
    } else {
        true
    };

    let reached = match (
        baseline_applied,
        scrollback_applied,
        import_key_applied,
        conversation_applied,
        approval_repo_applied,
        spec_seed_applied,
        ssh_auth_applied,
        ssh_integration_applied,
        approval_origin_applied,
        spec_reseed_applied,
        conversation_cwd_applied,
        spec_reseed_13_applied,
        launch_slot_options_applied,
        orbit_tables_applied,
        profile_columns_applied,
        profile_mode_applied,
        recent_folder_kind_applied,
    ) {
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
        ) => SCHEMA_VERSION,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
        ) => 17,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            _,
        ) => 16,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            _,
            _,
        ) => 15,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            _,
            _,
            _,
        ) => 14,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            _,
            _,
            _,
            _,
        ) => 13,
        (
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            _,
            _,
            _,
            _,
            _,
        ) => 12,
        (true, true, true, true, true, true, true, true, true, true, false, _, _, _, _, _, _) => 11,
        (true, true, true, true, true, true, true, true, true, false, _, _, _, _, _, _, _) => 10,
        (true, true, true, true, true, true, true, true, false, _, _, _, _, _, _, _, _) => 9,
        (true, true, true, true, true, true, true, false, _, _, _, _, _, _, _, _, _) => 8,
        (true, true, true, true, true, true, false, _, _, _, _, _, _, _, _, _, _) => 7,
        (true, true, true, true, true, false, _, _, _, _, _, _, _, _, _, _, _) => 5,
        (true, true, true, true, false, _, _, _, _, _, _, _, _, _, _, _, _) => 4,
        (true, true, true, false, _, _, _, _, _, _, _, _, _, _, _, _, _) => 3,
        (true, true, false, _, _, _, _, _, _, _, _, _, _, _, _, _, _) => 2,
        (true, false, _, _, _, _, _, _, _, _, _, _, _, _, _, _, _) => 1,
        (false, _, _, _, _, _, _, _, _, _, _, _, _, _, _, _, _) => from,
    };
    if reached > from {
        conn.pragma_update(None, "user_version", reached)?;
    }

    Ok(skipped)
}

/// O que a coluna `block_checkpoint.bytes` guarda. Ver [`Store::save_checkpoint`].
#[derive(serde::Serialize, serde::Deserialize)]
struct CheckpointBody {
    lines: Vec<crate::blocks::LogicalLine>,
    /// Cortadas no momento da gravação — o dreno não tem mais os bytes para
    /// recontá-las.
    truncated: usize,
}

/// Marca em `settings` de que a redação de [`Store::redact_legacy_once`] já
/// rodou neste banco. Gravada na MESMA transação da redação: ou as duas
/// entram, ou nenhuma. Fora do prefixo `pref.`, então não vai para o front.
const LEGACY_REDACTION_KEY: &str = "meta.legacy_redaction_v2";

/// Marca própria do `VACUUM` que segue a redação. Separada para que um
/// `VACUUM` que falha seja a única coisa retentada no boot seguinte.
const LEGACY_VACUUM_KEY: &str = "meta.legacy_vacuum_v2";

/// Colunas de texto que vieram do terminal ou do agente. As linhas de bloco e
/// de checkpoint são JSON, e `command_history.command` carrega a chave de
/// import junto — as três têm passada própria.
const LEGACY_TEXT_COLUMNS: &[(&str, &str)] = &[
    ("sessions", "title"),
    ("block", "command"),
    ("block", "cwd"),
    ("block_checkpoint", "command"),
    ("command_history", "cwd"),
    ("approval_history", "command"),
    ("approval_history", "cwd"),
    ("notification", "session_title"),
    ("notification", "command"),
    ("notification", "detail"),
];

fn has_setting(conn: &Connection, key: &str) -> Result<bool, StoreError> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            params![key],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn set_marker(conn: &Connection, key: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = '1'",
        params![key],
    )?;
    Ok(())
}

/// `redact` numa coluna inteira; reescreve só a linha que muda. Coluna que
/// não existe (banco degradado) é pulada, não derruba a passada.
fn redact_text_column(conn: &Connection, table: &str, column: &str) -> Result<usize, StoreError> {
    if !has_column(conn, table, column)? {
        return Ok(0);
    }
    // `table` e `column` vêm de constante do próprio código.
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
        ))?;
        let mapped = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        mapped
    };
    let mut changes = 0;
    for (rowid, text) in rows {
        let redacted = redact(&text);
        if redacted != text {
            conn.execute(
                &format!("UPDATE {table} SET {column} = ?2 WHERE rowid = ?1"),
                params![rowid, redacted.as_ref()],
            )?;
            changes += 1;
        }
    }
    Ok(changes)
}

/// `command_history.command`, com a `import_key` recalculada sobre o comando
/// redigido: a antiga é hash do texto com a senha, e um dicionário offline a
/// recupera. Se a chave nova já existe, a linha é a mesma entrada importada
/// duas vezes e sai.
fn redact_command_history(conn: &Connection) -> Result<usize, StoreError> {
    if !has_column(conn, "command_history", "command")? {
        return Ok(0);
    }
    let keyed = has_column(conn, "command_history", "import_key")?;
    let rows: Vec<(i64, String, i64, Option<String>)> = {
        let key = if keyed { "import_key" } else { "NULL" };
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, command, started_at_ms, {key} FROM command_history"
        ))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        mapped
    };
    let mut changes = 0;
    for (rowid, command, started_at_ms, old_key) in rows {
        let redacted = redact(&command);
        if redacted == command {
            continue;
        }
        changes += 1;
        if !keyed {
            conn.execute(
                "UPDATE command_history SET command = ?2 WHERE rowid = ?1",
                params![rowid, redacted.as_ref()],
            )?;
            continue;
        }
        // Prefixo desconhecido: sem como recalcular, a chave sai (NULL não
        // colide no índice único).
        let new_key = old_key
            .as_deref()
            .and_then(|k| crate::history::import::rekey(k, &redacted, started_at_ms));
        if let Some(key) = &new_key {
            let taken: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM command_history
                               WHERE import_key = ?1 AND rowid <> ?2)",
                params![key, rowid],
                |row| row.get(0),
            )?;
            if taken {
                conn.execute(
                    "DELETE FROM command_history WHERE rowid = ?1",
                    params![rowid],
                )?;
                continue;
            }
        }
        conn.execute(
            "UPDATE command_history SET command = ?2, import_key = ?3 WHERE rowid = ?1",
            params![rowid, redacted.as_ref(), new_key],
        )?;
    }
    Ok(changes)
}

/// `blocks::redact_lines` em cada bloco, um redator por bloco. Linha que não
/// desserializa fica como está: `list_blocks` já não a mostra, e reescrevê-la
/// exigiria adivinhar o formato.
fn redact_block_lines(conn: &Connection) -> Result<usize, StoreError> {
    if !has_column(conn, "block", "lines")? {
        return Ok(0);
    }
    let rows: Vec<(i64, String)> = {
        let mut stmt = conn.prepare("SELECT id, lines FROM block")?;
        let mapped = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        mapped
    };
    let mut changes = 0;
    for (id, json) in rows {
        let Ok(lines) = serde_json::from_str::<Vec<crate::blocks::LogicalLine>>(&json) else {
            continue;
        };
        let redacted = crate::blocks::redact_lines(lines.clone());
        if redacted != lines {
            // Mesma serialização e mesma conta de `bytes` do `insert_block`.
            let json = serde_json::to_string(&redacted)?;
            conn.execute(
                "UPDATE block SET lines = ?2, bytes = ?3 WHERE id = ?1",
                params![id, json, json.len() as i64],
            )?;
            changes += 1;
        }
    }
    Ok(changes)
}

/// O mesmo nas linhas de checkpoint. O byte cru do formato antigo é do dreno,
/// que roda antes no boot e redige ao montar o bloco.
fn redact_checkpoint_lines(conn: &Connection) -> Result<usize, StoreError> {
    if !has_column(conn, "block_checkpoint", "bytes")? {
        return Ok(0);
    }
    let rows: Vec<(String, Vec<u8>)> = {
        let mut stmt = conn.prepare("SELECT session_id, bytes FROM block_checkpoint")?;
        let mapped = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        mapped
    };
    let mut changes = 0;
    for (session_id, bytes) in rows {
        let Ok(body) = serde_json::from_slice::<CheckpointBody>(&bytes) else {
            continue;
        };
        let redacted = crate::blocks::redact_lines(body.lines.clone());
        if redacted != body.lines {
            let bytes = serde_json::to_vec(&CheckpointBody {
                lines: redacted,
                truncated: body.truncated,
            })?;
            conn.execute(
                "UPDATE block_checkpoint SET bytes = ?2 WHERE session_id = ?1",
                params![session_id, bytes],
            )?;
            changes += 1;
        }
    }
    Ok(changes)
}

pub struct Store {
    conn: Mutex<Connection>,
    /// Ver [`Store::degraded`].
    degraded: Option<String>,
    /// O arquivo do banco, quando ele é do disco (`None` no de memória).
    path: Option<PathBuf>,
}

/// Um `.tyba/config.toml` aprovado pelo dono (ver [`Store::approved_configs`]).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ApprovedConfig {
    pub repo_root: String,
    pub config_hash: String,
    pub decided_at: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let span = crate::boot::Span::start("store.connection_open");
        let conn = Connection::open(path)?;
        span.end();

        conn.pragma_update(None, "journal_mode", "WAL")?;
        // O par correto do WAL. O default (`FULL`) fazia um fsync por commit —
        // e este banco leva commit pequeno o tempo todo (bloco, histórico,
        // layout). Com `NORMAL` o fsync acontece no checkpoint: um corte de
        // energia pode custar as últimas transações, nunca o banco.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Sem timeout, qualquer escrita concorrente devolve SQLITE_BUSY na hora
        // — e o app tem várias threads gravando (histórico, blocos, sessões).
        conn.pragma_update(None, "busy_timeout", 5_000)?;
        // Negativo = KiB em vez de páginas. 16 MiB cobre o banco inteiro do uso
        // real (~2,4 MB) com folga, então leitura repetida não volta ao disco.
        conn.pragma_update(None, "cache_size", -16_000)?;
        // Explícito porque o default (1000 páginas) é implícito demais para uma
        // decisão que se paga: no disco de quem usa o app o WAL já foi visto com
        // 5,8 MB para um banco de 2,4 MB. Meio disso segura o arquivo pequeno
        // sem transformar cada commit em checkpoint.
        conn.pragma_update(None, "wal_autocheckpoint", 512)?;

        let span = crate::boot::Span::start("store.init");
        let store = Self::init(conn).map(|store| Self {
            path: Some(path.to_path_buf()),
            ..store
        });
        span.end();
        store
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // `DELETE` zera o conteúdo em vez de só marcar a página como livre:
        // checkpoint, bloco podado e histórico apagado não ficam legíveis no
        // arquivo depois de sair da tabela (princípio #10).
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(SCHEMA)?;
        let skipped = migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path: None,
            degraded: (!skipped.is_empty()).then(|| {
                format!(
                    "a migração do banco de sessões não aplicou {} passo(s): {}",
                    skipped.len(),
                    skipped.join("; ")
                )
            }),
        })
    }

    /// O banco abriu, mas o schema não chegou onde este binário espera.
    ///
    /// `Some` significa que algum degrau da migração não pegou: as colunas que
    /// ele criaria podem faltar, e a consulta que depender delas vai falhar
    /// sozinha. Não é motivo para recusar o banco — é motivo para o usuário
    /// **saber**, porque o sintoma é lista vazia e lista vazia é indistinguível
    /// de "não tem nada". Quem lê isto é o `open_store`, que transforma a
    /// mensagem em falha de boot (`app://boot-failed` + `bootFailure`).
    pub fn degraded(&self) -> Option<&str> {
        self.degraded.as_deref()
    }

    /// O banco é o arquivo do disco, não o de memória que o `open_store`
    /// usa quando o do disco não abre.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn is_on_disk(&self) -> bool {
        self.path.is_some()
    }

    /// Onde ficam as sessões cuja gravação falhou ([`Store::note_unsaved`]):
    /// um arquivo ao lado do banco, porque o banco é justamente o que falhou.
    fn unsaved_marker(&self) -> Option<PathBuf> {
        Some(self.path.as_ref()?.with_file_name("daemon-unsaved"))
    }

    /// A sessão `id` não foi gravada (D6): o boot não a dá por órfã no
    /// daemon só porque o banco não a conhece. Só o id, nada da sessão.
    pub fn note_unsaved(&self, id: SessionId) {
        use std::io::Write;
        let Some(marker) = self.unsaved_marker() else {
            return;
        };
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&marker);
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{id}");
        }
    }

    /// As sessões que alguma execução não conseguiu gravar. `None`: há
    /// marca e ela não dá para ler — nada é confiável.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn unsaved(&self) -> Option<std::collections::HashSet<SessionId>> {
        let Some(marker) = self.unsaved_marker() else {
            return Some(Default::default());
        };
        match std::fs::read_to_string(&marker) {
            Ok(text) => Some(text.lines().filter_map(|l| l.trim().parse().ok()).collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Default::default()),
            Err(_) => None,
        }
    }

    /// Esquece da marca as sessões que não estão mais em `keep` (o daemon
    /// não as tem): a lista não cresce para sempre.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    pub fn keep_unsaved(&self, keep: &std::collections::HashSet<SessionId>) {
        let (Some(marker), Some(now)) = (self.unsaved_marker(), self.unsaved()) else {
            return;
        };
        let left: Vec<String> = now
            .iter()
            .filter(|id| keep.contains(id))
            .map(SessionId::to_string)
            .collect();
        if left.is_empty() {
            let _ = std::fs::remove_file(&marker);
        } else if left.len() != now.len() {
            let _ = std::fs::write(&marker, left.join("\n") + "\n");
        }
    }

    /// Devolve o WAL ao tamanho do que ele realmente precisa.
    ///
    /// Checkpoint passivo reaproveita o arquivo mas nunca o encolhe: o WAL fica
    /// na maior marca que já atingiu, para sempre. `TRUNCATE` é o único que
    /// devolve o espaço — e por isso roda uma vez, na thread de boot, fora da
    /// main thread e fora do caminho de qualquer clique.
    pub fn checkpoint_truncate(&self) {
        let conn = self.conn.lock();
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    pub fn upsert_session(&self, s: &Session) -> Result<(), StoreError> {
        let kind = serde_json::to_string(&s.kind)?;
        let status = serde_json::to_string(&s.status)?;
        let worktree = match &s.worktree {
            Some(w) => Some(serde_json::to_string(w)?),
            None => None,
        };
        let repo_root = s
            .repo_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let cwd = s.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
        let conversation_cwd = s
            .agent_conversation_cwd
            .as_ref()
            .and_then(|p| p.to_str().map(str::to_string));
        let profile = match &s.profile {
            Some(p) => Some(serde_json::to_string(p)?),
            None => None,
        };
        let profile_mode = serde_json::to_string(&s.profile_mode)?;

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO sessions (id, kind, title, repo_root, worktree, status, created_at, cwd,
                                   agent_conversation_id, agent_conversation_cwd, profile,
                                   login_for, profile_mode, follows_cd, profile_born_in)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(id) DO UPDATE SET
                kind = ?2, title = ?3, repo_root = ?4, worktree = ?5, status = ?6, cwd = ?8,
                profile = ?11, login_for = ?12, profile_mode = ?13, follows_cd = ?14,
                profile_born_in = ?15,
                -- Nunca apaga um id já gravado: o upsert corre a cada troca de
                -- status, e a `Session` em memória pode ainda não ter lido o
                -- transcript. Quem esquece a conversa é o descarte da sessão.
                agent_conversation_id = COALESCE(?9, agent_conversation_id),
                -- A pasta anda em PAR com o id: só muda quando vem id, e então
                -- vale a que veio junto (mesmo NULL). Senão um id novo herdaria
                -- a pasta da conversa anterior.
                agent_conversation_cwd = CASE WHEN ?9 IS NULL
                    THEN agent_conversation_cwd ELSE ?10 END",
            params![
                s.id.to_string(),
                kind,
                // O título pode vir do terminal (OSC 0/2) — princípio #10.
                redact(&s.title),
                repo_root,
                worktree,
                status,
                s.created_at.to_rfc3339(),
                cwd,
                s.agent_conversation_id,
                conversation_cwd,
                profile,
                s.login_for,
                profile_mode,
                s.follows_cd,
                s.profile_born_in,
            ],
        )?;
        Ok(())
    }

    /// Descarta a sessão e tudo que ela gravou.
    ///
    /// Blocos e checkpoint moram em tabelas separadas, sem FK, e ficariam para
    /// trás se só a linha de `sessions` saísse. Quem descarta uma sessão quer
    /// que a saída dela suma — deixá-la no disco esperando a retenção contraria
    /// justamente o gesto (princípio #10).
    ///
    /// Numa transação porque todas apagam a mesma coisa: meio descarte é
    /// output órfão que ninguém mais tem como listar nem apagar.
    pub fn remove_session(&self, id: SessionId) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let key = id.to_string();
        tx.execute("DELETE FROM sessions WHERE id = ?1", params![key])?;
        tx.execute("DELETE FROM block WHERE session_id = ?1", params![key])?;
        tx.execute(
            "DELETE FROM session_shell WHERE session_id = ?1",
            params![key],
        )?;
        tx.execute(
            "DELETE FROM block_checkpoint WHERE session_id = ?1",
            params![key],
        )?;
        // O histórico de notificações também é saída da sessão. A auditoria
        // de aprovações (`approval_history`) fica.
        tx.execute(
            "DELETE FROM notification WHERE session_id = ?1",
            params![key],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Os perfis de conta, na ordem em que foram criados: é ela que desempata
    /// dois padrões do mesmo tamanho ([`crate::account_profile::resolve`]).
    /// Linha que não lê (cor ou acesso desconhecidos) fica de fora.
    pub fn load_account_profiles(
        &self,
    ) -> Result<Vec<crate::account_profile::AccountProfile>, StoreError> {
        use crate::account_profile::{AccountProfile, GitAccess, ProfileColor};
        type Row = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
        );
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, color, folders, git_access, git_name, git_email, vars
             FROM account_profile ORDER BY created_at_ms, rowid",
        )?;
        let rows: Vec<Row> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(
                |(id, name, color, folders, access, git_name, git_email, vars)| {
                    // Id fora do charset (banco adulterado) nunca vira pasta.
                    if !crate::account_profile::valid_id(&id) {
                        return None;
                    }
                    Some(AccountProfile {
                        id,
                        name,
                        color: ProfileColor::parse(&color)?,
                        folders: serde_json::from_str(&folders).ok()?,
                        git_access: GitAccess::parse(&access)?,
                        git_name,
                        git_email,
                        vars: serde_json::from_str(&vars).ok()?,
                    })
                },
            )
            .collect())
    }

    /// Grava o perfil. Atualizar não mexe em `created_at_ms`.
    pub fn upsert_account_profile(
        &self,
        p: &crate::account_profile::AccountProfile,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let folders = serde_json::to_string(&p.folders)?;
        let vars = serde_json::to_string(&p.vars)?;
        self.conn.lock().execute(
            "INSERT INTO account_profile
                 (id, name, color, folders, git_access, git_name, git_email, vars, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = ?2, color = ?3, folders = ?4, git_access = ?5, git_name = ?6,
                git_email = ?7, vars = ?8",
            params![
                p.id,
                p.name,
                p.color.as_str(),
                folders,
                p.git_access.as_str(),
                p.git_name,
                p.git_email,
                vars,
                now_ms,
            ],
        )?;
        Ok(())
    }

    pub fn remove_account_profile(&self, id: &str) -> Result<(), StoreError> {
        self.conn
            .lock()
            .execute("DELETE FROM account_profile WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_host(&self, h: &Host) -> Result<(), StoreError> {
        let tunnels = serde_json::to_string(&h.tunnels)?;
        let auth_method = serde_json::to_value(h.auth_method)?
            .as_str()
            .unwrap_or("auto")
            .to_string();
        let agent_key = match &h.agent_key {
            Some(k) => Some(serde_json::to_string(k)?),
            None => None,
        };
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO host (id, alias, hostname, port, username, identity_file, proxy_jump, group_id, color, notes, position, created_at, last_connected_at, tunnels, auth_method, agent_key, integration_enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(id) DO UPDATE SET
                alias = ?2, hostname = ?3, port = ?4, username = ?5, identity_file = ?6,
                proxy_jump = ?7, group_id = ?8, color = ?9, notes = ?10, position = ?11,
                last_connected_at = ?13, tunnels = ?14, auth_method = ?15, agent_key = ?16,
                integration_enabled = ?17",
            params![
                h.id,
                h.alias,
                h.hostname,
                h.port,
                h.username,
                h.identity_file,
                h.proxy_jump,
                h.group_id,
                h.color,
                h.notes,
                h.position,
                h.created_at.to_rfc3339(),
                h.last_connected_at.map(|t| t.to_rfc3339()),
                tunnels,
                auth_method,
                agent_key,
                h.integration_enabled,
            ],
        )?;
        Ok(())
    }

    pub fn load_hosts(&self) -> Result<Vec<Host>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, alias, hostname, port, username, identity_file, proxy_jump, group_id, color, notes, position, created_at, last_connected_at, tunnels, auth_method, agent_key, integration_enabled
             FROM host ORDER BY position, alias",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(RawHost {
                id: row.get(0)?,
                alias: row.get(1)?,
                hostname: row.get(2)?,
                port: row.get(3)?,
                username: row.get(4)?,
                identity_file: row.get(5)?,
                proxy_jump: row.get(6)?,
                group_id: row.get(7)?,
                color: row.get(8)?,
                notes: row.get(9)?,
                position: row.get(10)?,
                created_at: row.get(11)?,
                last_connected_at: row.get(12)?,
                tunnels: row.get(13)?,
                auth_method: row.get(14)?,
                agent_key: row.get(15)?,
                integration_enabled: row.get(16)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_host()?);
        }
        Ok(out)
    }

    pub fn add_session_tunnel(&self, t: &SessionTunnel) -> Result<(), StoreError> {
        let kind = serde_json::to_string(&t.tunnel.kind)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO session_tunnel (id, session_id, kind, listen_port, listen_host, target_host, target_port, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                t.id,
                t.session_id.to_string(),
                kind,
                t.tunnel.listen_port,
                t.tunnel.listen_host,
                t.tunnel.target_host,
                t.tunnel.target_port,
                t.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn load_session_tunnels(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SessionTunnel>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, kind, listen_port, listen_host, target_host, target_port, created_at
             FROM session_tunnel WHERE session_id = ?1 ORDER BY created_at",
        )?;
        let rows = stmt.query_map(params![session_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u16>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<u16>>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, sid, kind, listen_port, listen_host, target_host, target_port, created_at) =
                row?;
            out.push(SessionTunnel {
                id,
                session_id: Uuid::parse_str(&sid)?,
                tunnel: Tunnel {
                    kind: serde_json::from_str(&kind)?,
                    listen_port,
                    listen_host,
                    target_host,
                    target_port,
                },
                state: TunnelState::Opening,
                created_at: DateTime::parse_from_rfc3339(&created_at)?.with_timezone(&Utc),
            });
        }
        Ok(out)
    }

    pub fn remove_session_tunnel(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM session_tunnel WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn remove_session_tunnels(&self, session_id: SessionId) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM session_tunnel WHERE session_id = ?1",
            params![session_id.to_string()],
        )?;
        Ok(())
    }

    pub fn remove_host(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM host WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// O Cano desta sessão chegou a autenticar alguma vez. É o que decide, no
    /// boot, entre religar a sessão e esquecê-la.
    pub fn mark_ssh_logged_in(&self, id: SessionId) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE sessions SET ssh_logged_in = 1 WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }

    /// O que o core decidiu sobre a integração desta sessão, no spawn.
    ///
    /// `None` é "não decidiu nada" — a sessão nasceu antes desta entrega e
    /// segue como terminal comum até ser fechada (regra 12).
    pub fn session_integration(
        &self,
        id: SessionId,
    ) -> Result<Option<crate::ssh::IntegrationPlan>, StoreError> {
        let conn = self.conn.lock();
        let found = conn.query_row(
            "SELECT ssh_integration FROM sessions WHERE id = ?1",
            params![id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        );
        match found {
            Ok(Some(json)) => Ok(serde_json::from_str(&json).ok()),
            Ok(None) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Grava a decisão de integração da sessão.
    ///
    /// **A linha da sessão tem de existir antes.** É `UPDATE`, e `UPDATE` em
    /// linha inexistente não falha no SQLite — some. Foi o que aconteceu quando
    /// o `spawn_ssh` gravava a decisão ANTES de registrar a sessão: a gravação
    /// se perdia em silêncio, e a mesma sessão reatava depois como "veio de
    /// antes da versão", pela regra 12, sem nunca ter vindo. Por isso zero linha
    /// afetada é erro aqui.
    pub fn set_session_integration(
        &self,
        id: SessionId,
        plan: &crate::ssh::IntegrationPlan,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(plan)?;
        let conn = self.conn.lock();
        let afetadas = conn.execute(
            "UPDATE sessions SET ssh_integration = ?2 WHERE id = ?1",
            params![id.to_string(), json],
        )?;
        if afetadas == 0 {
            return Err(StoreError::NoSuchSession(id));
        }
        Ok(())
    }

    /// O shell da sessão acabou de nascer: grava se o hook do TYBA foi
    /// injetado e esquece o modo prompt de um shell anterior no mesmo id (o
    /// novo ainda não reportou nada). Ver [`ShellMemory`].
    ///
    /// `false` quando a linha da sessão não existe: nada é gravado, para não
    /// sobrar registro de sessão que nunca foi ao banco.
    pub fn set_shell_spawned(
        &self,
        id: SessionId,
        hook_expected: bool,
    ) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        let written = conn.execute(
            "INSERT INTO session_shell (session_id, hook_expected, prompt_mode)
             SELECT ?1, ?2, NULL WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?1)
             ON CONFLICT(session_id) DO UPDATE SET hook_expected = ?2, prompt_mode = NULL",
            params![id.to_string(), hook_expected],
        )?;
        Ok(written > 0)
    }

    /// O último modo prompt que o shell da sessão reportou (`633;P`).
    /// `false` quando a linha da sessão não existe, como em
    /// [`Self::set_shell_spawned`].
    pub fn set_shell_prompt_mode(&self, id: SessionId, on: bool) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        let written = conn.execute(
            "INSERT INTO session_shell (session_id, prompt_mode)
             SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?1)
             ON CONFLICT(session_id) DO UPDATE SET prompt_mode = ?2",
            params![id.to_string(), on],
        )?;
        Ok(written > 0)
    }

    /// O que foi guardado do shell da sessão. Tudo `None` para a sessão que
    /// nasceu antes de a tabela existir (ou que nunca gravou nada).
    pub fn shell_memory(&self, id: SessionId) -> Result<crate::pty::ShellMemory, StoreError> {
        let conn = self.conn.lock();
        let found = conn.query_row(
            "SELECT hook_expected, prompt_mode FROM session_shell WHERE session_id = ?1",
            params![id.to_string()],
            |row| {
                Ok(crate::pty::ShellMemory {
                    hook_expected: row.get(0)?,
                    prompt_mode: row.get(1)?,
                })
            },
        );
        match found {
            Ok(memory) => Ok(memory),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Default::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn ssh_logged_in(&self, id: SessionId) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        let found = conn.query_row(
            "SELECT ssh_logged_in FROM sessions WHERE id = ?1",
            params![id.to_string()],
            |row| row.get::<_, i64>(0),
        );
        match found {
            Ok(v) => Ok(v != 0),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn touch_host_connected(&self, id: &str, when: DateTime<Utc>) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE host SET last_connected_at = ?2 WHERE id = ?1",
            params![id, when.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn upsert_host_group(&self, g: &HostGroup) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO host_group (id, name, color, notes, position, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                name = ?2, color = ?3, notes = ?4, position = ?5",
            params![
                g.id,
                g.name,
                g.color,
                g.notes,
                g.position,
                g.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn load_host_groups(&self) -> Result<Vec<HostGroup>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, color, notes, position, created_at
             FROM host_group ORDER BY position, name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(RawHostGroup {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
                notes: row.get(3)?,
                position: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_group()?);
        }
        Ok(out)
    }

    pub fn remove_host_group(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM host_group WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Todas as preferências de uma vez. O mount do front lia dezesseis chaves,
    /// uma por `invoke`: paralelo do lado do JS, fila do lado do core, porque
    /// cada uma pegava o mesmo `Mutex<Connection>`.
    pub fn prefs(&self) -> Result<std::collections::HashMap<String, String>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT key, value FROM settings WHERE key LIKE 'pref.%'")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (key, value) = row?;
            out.insert(key, value);
        }
        Ok(out)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn setup_consent(
        &self,
        repo_root: &str,
        script_hash: &str,
    ) -> Result<Option<bool>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT allowed FROM setup_consents WHERE repo_root = ?1 AND script_hash = ?2",
            params![repo_root, script_hash],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn set_setup_consent(
        &self,
        repo_root: &str,
        script_hash: &str,
        allowed: bool,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO setup_consents (repo_root, script_hash, allowed, decided_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(repo_root, script_hash) DO UPDATE SET allowed = ?3, decided_at = ?4",
            params![repo_root, script_hash, allowed, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn config_consent(
        &self,
        repo_root: &str,
        config_hash: &str,
    ) -> Result<Option<bool>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT allowed FROM config_consents WHERE repo_root = ?1 AND config_hash = ?2",
            params![repo_root, config_hash],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn set_config_consent(
        &self,
        repo_root: &str,
        config_hash: &str,
        allowed: bool,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO config_consents (repo_root, config_hash, allowed, decided_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(repo_root, config_hash) DO UPDATE SET allowed = ?3, decided_at = ?4",
            params![repo_root, config_hash, allowed, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Repos cujo `.tyba/config.toml` está aprovado: a decisão mais nova de
    /// cada repo, quando ela é "aprovar" (Configurações → Segurança, "Ver
    /// aprovados"). Mais recentes primeiro.
    pub fn approved_configs(&self) -> Result<Vec<ApprovedConfig>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT repo_root, config_hash, decided_at FROM config_consents c
             WHERE c.allowed = 1 AND c.rowid = (
               SELECT d.rowid FROM config_consents d WHERE d.repo_root = c.repo_root
               ORDER BY d.decided_at DESC, d.rowid DESC LIMIT 1)
             ORDER BY c.decided_at DESC, c.repo_root",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ApprovedConfig {
                repo_root: row.get(0)?,
                config_hash: row.get(1)?,
                decided_at: row.get(2)?,
            })
        })?;
        rows.collect::<Result<_, _>>().map_err(StoreError::from)
    }

    pub fn lsp_managed_consent(&self, server_id: &str) -> Result<bool, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let found: Option<String> = conn
            .query_row(
                "SELECT version FROM lsp_managed_consents WHERE server_id = ?1",
                params![server_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn set_lsp_managed_consent(
        &self,
        server_id: &str,
        version: &str,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO lsp_managed_consents (server_id, version, decided_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(server_id) DO UPDATE SET version = ?2, decided_at = ?3",
            params![server_id, version, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn insert_approval_history(&self, entry: &ApprovalHistoryEntry) -> Result<(), StoreError> {
        let command = redact(&entry.command);
        let cwd = entry.cwd.as_ref().map(|c| redact(c).into_owned());
        let conn = self.conn.lock();
        conn.execute(
            // O repo vem da sessão AQUI, enquanto ela existe. Guardar em vez
            // de consultar depois é o que faz a linha sobreviver ao dono: a
            // sessão some no `remove_session`, e um `EXISTS` sobre `sessions`
            // deixaria a aprovação sem repo nenhum — contando no total e
            // sumindo de todo escopo.
            "INSERT INTO approval_history
                 (session_id, repo_root, command, cwd, risk, decision,
                  requested_at_ms, resolved_at_ms)
             VALUES (?1, (SELECT repo_root FROM sessions WHERE id = ?1),
                     ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                entry.session_id,
                command.as_ref(),
                cwd,
                entry.risk,
                entry.decision,
                entry.requested_at_ms,
                entry.resolved_at_ms,
            ],
        )?;
        Ok(())
    }

    /// O prompt nativo do Claude abriu para esta chamada: linha **pendente**,
    /// com origem `claude_native_inferred`.
    ///
    /// Nasce `pending` porque o Claude não tem evento de "o usuário negou" — o
    /// desfecho é deduzido depois (R8): `PostToolUse` da mesma `call_key` ⇒
    /// aprovada; o turno seguir sem ele ⇒ negada. `resolved_at_ms` é NOT NULL
    /// no schema, então nasce igual ao pedido e ganha o valor real ao fechar.
    ///
    /// Mesma redação de [`Store::insert_approval_history`] (princípio nº 10): o
    /// comando é o texto que o agente pediu para rodar, e é onde secret aparece.
    pub fn insert_pending_inferred(
        &self,
        session_id: &str,
        command: &str,
        cwd: Option<&str>,
        risk: &str,
        call_key: &str,
        now_ms: u64,
    ) -> Result<i64, StoreError> {
        let command = redact(command);
        let cwd = cwd.map(|c| redact(c).into_owned());
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO approval_history
                 (session_id, repo_root, command, cwd, risk, decision,
                  requested_at_ms, resolved_at_ms, origin, call_key, status)
             VALUES (?1, (SELECT repo_root FROM sessions WHERE id = ?1),
                     ?2, ?3, ?4, 'pending', ?5, ?5,
                     'claude_native_inferred', ?6, 'pending')",
            params![session_id, command.as_ref(), cwd, risk, now_ms, call_key],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// O `PostToolUse` da chamada chegou: ela rodou, logo o prompt nativo foi
    /// aprovado. Devolve o `id` da linha fechada, se alguma foi (é por ele que
    /// a entrada do histórico de notificações acompanha a linha).
    ///
    /// Pega a linha deduzida **mais recente** com a chave que ainda está
    /// pendente — ou que já foi fechada como `denied` por dedução. O segundo
    /// caso é o conserto de uma dedução errada: um `PreToolUse` de outra
    /// chamada (subagente, ferramenta em paralelo) pode chegar com este prompt
    /// ainda aberto e fechá-lo como negado; o `PostToolUse` é prova de que a
    /// chamada rodou, e vale mais que a dedução. Não há como uma negação de
    /// verdade ser desfeita assim: a chave carrega o `prompt_id`, e negar no
    /// prompt nativo encerra o turno (medido no B0) — a mesma chave não volta.
    pub fn resolve_inferred_by_call_key(
        &self,
        session_id: &str,
        call_key: &str,
        decision: &str,
        now_ms: u64,
    ) -> Result<Option<i64>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM approval_history
                 WHERE session_id = ?1 AND call_key = ?2
                   AND origin = 'claude_native_inferred'
                   AND (status = 'pending' OR decision = 'denied')
                 ORDER BY id DESC LIMIT 1",
                params![session_id, call_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            conn.execute(
                "UPDATE approval_history
                 SET decision = ?2, status = 'resolved', resolved_at_ms = ?3
                 WHERE id = ?1",
                params![id, decision, now_ms],
            )?;
        }
        Ok(id)
    }

    /// Fecha como `denied` toda linha deduzida ainda pendente da sessão.
    ///
    /// Chamado quando o turno seguiu sem o `PostToolUse` (próximo `PreToolUse`,
    /// `UserPromptSubmit`, `SessionEnd`) ou quando a sessão acaba. Devolve
    /// quantas fechou.
    pub fn deny_pending_inferred_for_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        let changed = conn.execute(
            "UPDATE approval_history
             SET decision = 'denied', status = 'resolved', resolved_at_ms = ?2
             WHERE session_id = ?1 AND status = 'pending'
               AND origin = 'claude_native_inferred'",
            params![session_id, now_ms],
        )?;
        Ok(changed)
    }

    /// Quantos vermelhos a sessão pediu (CA-16) — o insumo da decisão futura de
    /// afrouxar a classificação (R7). Pendente fica de fora, como em toda
    /// contagem.
    pub fn red_count_by_session(&self, session_id: &str) -> Result<u32, StoreError> {
        let conn = self.conn.lock();
        let count: u32 = conn.query_row(
            "SELECT COUNT(*) FROM approval_history
             WHERE session_id = ?1 AND risk = 'red' AND status = 'resolved'",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    pub fn list_approval_history(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ApprovalHistoryEntry>, StoreError> {
        let conn = self.conn.lock();
        let map_row = |row: &rusqlite::Row| {
            Ok(ApprovalHistoryEntry {
                session_id: row.get(0)?,
                command: row.get(1)?,
                cwd: row.get(2)?,
                risk: row.get(3)?,
                decision: row.get(4)?,
                requested_at_ms: row.get(5)?,
                resolved_at_ms: row.get(6)?,
            })
        };
        let entries = match session_id {
            Some(sid) => {
                let mut stmt = conn.prepare(
                    "SELECT session_id, command, cwd, risk, decision, requested_at_ms, resolved_at_ms
                     FROM approval_history WHERE session_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![sid, limit as i64], map_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT session_id, command, cwd, risk, decision, requested_at_ms, resolved_at_ms
                     FROM approval_history
                     ORDER BY id DESC LIMIT ?1",
                )?;
                let rows = stmt
                    .query_map(params![limit as i64], map_row)?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            }
        };
        Ok(entries)
    }

    /// Tudo que o painel de estatísticas de agente mostra, agregado em SQL.
    ///
    /// Agregar aqui e não no React é o princípio #1: o webview recebe número
    /// pronto. Trazer linha crua para somar do outro lado significaria mandar o
    /// `approval_history` inteiro pelo IPC — e o texto de cada comando junto,
    /// que é exatamente o que não precisa atravessar para desenhar um cartão.
    ///
    /// As cinco consultas rodam sob o MESMO `lock`: todo acesso ao banco passa
    /// por ele, então nenhuma escrita entra no meio e os cartões não podem
    /// discordar das tabelas.
    ///
    /// `since_ms` é o começo da janela (0 = tudo) e `repo` o escopo por
    /// repositório. Nem `approval_history` nem `block` guardam `repo_root`:
    /// quem sabe o repo é `sessions`, então o escopo é um `EXISTS` na sessão
    /// dona da linha.
    pub fn agent_stats(
        &self,
        since_ms: u64,
        repo: Option<&str>,
    ) -> Result<crate::stats::AgentStats, StoreError> {
        let since = since_ms.min(i64::MAX as u64) as i64;
        let conn = self.conn.lock();
        Ok(crate::stats::AgentStats {
            totals: Self::approval_totals(&conn, since, repo)?,
            commands: Self::command_stats(&conn, since, repo)?,
            sessions: Self::session_stats(&conn, since, repo)?,
            repos: Self::stats_repos(&conn, since)?,
        })
    }

    fn approval_totals(
        conn: &Connection,
        since: i64,
        repo: Option<&str>,
    ) -> Result<crate::stats::ApprovalTotals, StoreError> {
        use crate::stats::{percent, AUTO_DECISIONS, HUMAN_DECISIONS, HUMAN_ORIGIN};

        let (requested, auto_approved, human_decided, denied): (u64, u64, u64, u64) = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*),
                            COALESCE(SUM(decision IN ({AUTO_DECISIONS})), 0),
                            COALESCE(SUM({HUMAN_ORIGIN} AND decision IN ({HUMAN_DECISIONS})), 0),
                            COALESCE(SUM(decision = 'denied'), 0)
                     FROM approval_history
                     WHERE {APPROVAL_SCOPE}"
                ),
                params![since, repo],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;

        // Mediana em SQL, com o par e o ímpar no mesmo passo: `ROW_NUMBER` sobre
        // a duração ordenada e a média das posições centrais. Ímpar escolhe duas
        // vezes a mesma linha ((n+1)/2 == (n+2)/2 com divisão inteira) e a média
        // de uma linha com ela mesma é ela. Período sem decisão humana nenhuma
        // devolve `NULL` do `AVG` — nunca `0 / 0`.
        //
        // `MAX(…, 0)` porque o relógio do sistema pode andar para trás entre o
        // pedido e a decisão, e uma espera negativa mentiria para baixo.
        let median: Option<f64> = conn.query_row(
            &format!(
                "SELECT AVG(elapsed) FROM (
                     SELECT MAX(resolved_at_ms - requested_at_ms, 0) AS elapsed,
                            ROW_NUMBER() OVER (
                                ORDER BY MAX(resolved_at_ms - requested_at_ms, 0)
                            ) AS pos,
                            COUNT(*) OVER () AS total
                     FROM approval_history
                     WHERE {APPROVAL_SCOPE} AND {HUMAN_ORIGIN}
                       AND decision IN ({HUMAN_DECISIONS})
                 )
                 WHERE pos IN ((total + 1) / 2, (total + 2) / 2)"
            ),
            params![since, repo],
            |row| row.get(0),
        )?;

        Ok(crate::stats::ApprovalTotals {
            requested,
            auto_approved,
            human_decided,
            denied,
            auto_approved_pct: percent(auto_approved, requested),
            human_decided_pct: percent(human_decided, requested),
            denied_pct: percent(denied, requested),
            median_human_ms: median.map(|ms| ms.round().max(0.0) as u64),
        })
    }

    fn command_stats(
        conn: &Connection,
        since: i64,
        repo: Option<&str>,
    ) -> Result<Vec<crate::stats::CommandStat>, StoreError> {
        use crate::stats::{percent, risk_from_severity, APPROVING_DECISIONS, COMMAND_ROWS};

        let mut stmt = conn.prepare(&format!(
            "SELECT command,
                    COUNT(*) AS requests,
                    MAX(CASE risk WHEN 'red' THEN 3 WHEN 'yellow' THEN 2 ELSE 1 END) AS severity,
                    COALESCE(SUM(decision IN ({APPROVING_DECISIONS})), 0) AS approved
             FROM approval_history
             WHERE {APPROVAL_SCOPE}
             GROUP BY command
             ORDER BY requests DESC, command
             LIMIT ?3"
        ))?;
        let rows = stmt
            .query_map(params![since, repo, COMMAND_ROWS as i64], |row| {
                let command: String = row.get(0)?;
                let requests: u64 = row.get(1)?;
                let severity: i64 = row.get(2)?;
                let approved: u64 = row.get(3)?;
                Ok(crate::stats::CommandStat {
                    // Redigido de novo na saída: o `INSERT` de hoje redige, mas
                    // o que sai daqui vai para a tela e não custa nada garantir
                    // (princípio #10).
                    command: redact(&command).into_owned(),
                    requests,
                    risk: risk_from_severity(severity).to_string(),
                    approved,
                    approval_rate: percent(approved, requests),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn session_stats(
        conn: &Connection,
        since: i64,
        repo: Option<&str>,
    ) -> Result<Vec<crate::stats::SessionStat>, StoreError> {
        use crate::stats::SESSION_ROWS;

        // Uma sessão entra na tabela se pediu aprovação no período OU se é de
        // agente e executou comando. Só aprovação não bastaria (a sessão que
        // rodou muito e nunca precisou de aval sumiria); só bloco também não
        // (sessão de shell entraria como linha de zeros). Aprovação sozinha já
        // implica agente — quem grava `approval_history` é o hook de agente.
        let mut stmt = conn.prepare(&format!(
            "WITH ap AS (
                 SELECT session_id, COUNT(*) AS n
                 FROM approval_history
                 WHERE {APPROVAL_SCOPE}
                 GROUP BY session_id
             ),
             bl AS (
                 SELECT session_id,
                        COUNT(*) AS n,
                        COALESCE(SUM(MAX(finished_at_ms - started_at_ms, 0)), 0) AS ms
                 FROM block
                 WHERE started_at_ms >= ?1
                   AND (?2 IS NULL OR EXISTS (
                       SELECT 1 FROM sessions s
                       WHERE s.id = block.session_id AND s.repo_root = ?2))
                   AND EXISTS (
                       SELECT 1 FROM sessions s
                       WHERE s.id = block.session_id AND {AGENT_SESSION})
                 GROUP BY session_id
             )
             SELECT ids.session_id AS session_id,
                    COALESCE(
                        (SELECT title FROM sessions WHERE id = ids.session_id),
                        ids.session_id
                    ) AS title,
                    COALESCE(bl.n, 0) AS commands,
                    COALESCE(ap.n, 0) AS approvals,
                    COALESCE(bl.ms, 0) AS total_ms
             FROM (SELECT session_id FROM ap UNION SELECT session_id FROM bl) AS ids
             LEFT JOIN ap ON ap.session_id = ids.session_id
             LEFT JOIN bl ON bl.session_id = ids.session_id
             ORDER BY approvals DESC, commands DESC, title
             LIMIT ?3"
        ))?;
        let rows = stmt
            .query_map(params![since, repo, SESSION_ROWS as i64], |row| {
                let title: String = row.get(1)?;
                Ok(crate::stats::SessionStat {
                    session_id: row.get(0)?,
                    title: redact(&title).into_owned(),
                    commands: row.get(2)?,
                    approvals: row.get(3)?,
                    total_ms: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Repos que aparecem no filtro.
    ///
    /// Deliberadamente sem o escopo de repo: a lista é a que permite trocar de
    /// escopo, e filtrá-la pelo escopo vigente prenderia a pessoa no repo que
    /// ela acabou de escolher.
    fn stats_repos(conn: &Connection, since: i64) -> Result<Vec<String>, StoreError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT repo_root FROM sessions s
             WHERE s.repo_root IS NOT NULL
               AND s.repo_root <> ''
               AND (EXISTS (
                       SELECT 1 FROM approval_history a
                       WHERE a.session_id = s.id AND a.requested_at_ms >= ?1
                         AND a.status = 'resolved')
                    OR ({AGENT_SESSION} AND EXISTS (
                       SELECT 1 FROM block b
                       WHERE b.session_id = s.id AND b.started_at_ms >= ?1)))
             ORDER BY repo_root"
        ))?;
        let rows = stmt
            .query_map(params![since], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Redige antes de gravar: `export TOKEN=sk-…` é o caso comum de linha de
    /// comando com secret, não o exótico (princípio #10).
    pub fn insert_command(&self, record: &crate::history::CommandRecord) -> Result<(), StoreError> {
        let command = redact(&record.command);
        let cwd = record.cwd.as_ref().map(|c| redact(c).into_owned());
        let conn = self.conn.lock();
        // Repetir o comando anterior não vira linha nova — `ls` três vezes
        // seguidas polui o ranking e não diz nada.
        let previous: Option<String> = conn
            .query_row(
                "SELECT command FROM command_history ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .ok();
        if previous.as_deref() == Some(command.as_ref()) {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO command_history
                 (session_id, cwd, command, exit_code, started_at_ms, duration_ms, host_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                record.session_id,
                cwd,
                command.as_ref(),
                record.exit_code,
                record.started_at_ms,
                record.duration_ms,
                record.host_id,
            ],
        )?;
        evict_command_history(&conn, COMMAND_HISTORY_CAP)?;
        Ok(())
    }

    /// Grava um lote de entradas importadas numa transação só.
    ///
    /// **Não passa por `insert_command`**, e não é economia de código: aquele
    /// caminho faz um `SELECT` do comando anterior e um `DELETE` de eviction a
    /// cada linha. Correto para uma linha por vez, catastrófico para 100 000.
    ///
    /// `INSERT OR IGNORE` contra o índice único de `import_key`: reimportar não
    /// duplica porque o banco recusa, não porque alguém acertou a contabilidade.
    /// Devolve quantas linhas entraram de fato.
    pub fn insert_imported_batch(
        &self,
        rows: &[crate::history::import::ImportRow],
    ) -> Result<usize, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut inserted = 0;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO command_history
                     (command, started_at_ms, duration_ms, import_key)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for row in rows {
                inserted += stmt.execute(params![
                    row.command,
                    row.started_at_ms,
                    row.duration_ms,
                    row.import_key,
                ])?;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Corta o histórico no teto. O import chama uma vez, ao fim.
    pub fn evict_command_history(&self) -> Result<(), StoreError> {
        evict_command_history(&self.conn.lock(), COMMAND_HISTORY_CAP)
    }

    /// Candidatos crus do histórico, agregados por comando. O ranking (fuzzy +
    /// frecência) fica em `history::frecency` — aqui só o que o SQL faz melhor.
    ///
    /// Com `query`, o corte de `HISTORY_CANDIDATES` passa a valer sobre o que
    /// casa, e não sobre a tabela inteira. Sem isso, comando importado — que tem
    /// data velha — fica fora da janela de recentes e nunca chega ao fuzzy, por
    /// mais exata que seja a busca.
    pub fn history_candidates(
        &self,
        query: Option<&str>,
        cwd: Option<&str>,
        repo_root: Option<&str>,
    ) -> Result<Vec<crate::history::HistoryCandidate>, StoreError> {
        self.history_candidates_of_host(query, cwd, repo_root, None)
    }

    /// O mesmo, do ponto de vista de uma sessão de Host (regra 19).
    ///
    /// Método à parte, e não mais um argumento no de cima, pelo mesmo motivo do
    /// `history_candidates_filtered`: quase toda chamada é de sessão local, e
    /// obrigá-las a passar `None` espalharia ruído por caminhos que nunca vão
    /// perguntar por Host.
    pub fn history_candidates_of_host(
        &self,
        query: Option<&str>,
        cwd: Option<&str>,
        repo_root: Option<&str>,
        host_id: Option<&str>,
    ) -> Result<Vec<crate::history::HistoryCandidate>, StoreError> {
        history_candidates_in(
            &self.conn.lock(),
            query,
            cwd,
            repo_root,
            None,
            host_id,
            &crate::history::HistoryFilter::default(),
            HISTORY_RECENT_ROWS,
        )
    }

    /// O mesmo, com escopo e filtros da paleta.
    ///
    /// Método à parte em vez de mais dois argumentos no de cima: quem alimenta o
    /// ghost text e a sugestão de linha quer o histórico inteiro, sempre, e
    /// obrigá-los a passar um filtro vazio só espalharia ruído por chamadas que
    /// nunca vão filtrar.
    pub fn history_candidates_filtered(
        &self,
        query: Option<&str>,
        cwd: Option<&str>,
        repo_root: Option<&str>,
        session_id: Option<&str>,
        filter: &crate::history::HistoryFilter,
    ) -> Result<Vec<crate::history::HistoryCandidate>, StoreError> {
        self.history_candidates_filtered_of_host(query, cwd, repo_root, session_id, None, filter)
    }

    /// O mesmo, do ponto de vista de uma sessão de Host (regra 19).
    #[allow(clippy::too_many_arguments)]
    pub fn history_candidates_filtered_of_host(
        &self,
        query: Option<&str>,
        cwd: Option<&str>,
        repo_root: Option<&str>,
        session_id: Option<&str>,
        host_id: Option<&str>,
        filter: &crate::history::HistoryFilter,
    ) -> Result<Vec<crate::history::HistoryCandidate>, StoreError> {
        history_candidates_in(
            &self.conn.lock(),
            query,
            cwd,
            repo_root,
            session_id,
            host_id,
            filter,
            HISTORY_RECENT_ROWS,
        )
    }

    /// Execuções uma a uma (não agrupadas), mais recentes primeiro — o painel
    /// Histórico mostra cada rodada com cwd, hora, exit code e duração.
    ///
    /// Escopo: a sessão (`session_id`) ou o repo (`repo_root`, cwd dentro dele);
    /// os dois `None` é tudo. Regra 19 vale igual: comando de outro Host nunca
    /// aparece numa sessão local.
    pub fn history_runs(
        &self,
        query: Option<&str>,
        session_id: Option<&str>,
        repo_root: Option<&str>,
        host_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<crate::history::HistoryRun>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT command, cwd, exit_code, started_at_ms, duration_ms
               FROM command_history
              WHERE (host_id IS NULL OR host_id = ?1)
                AND (?2 IS NULL OR command LIKE ?2 ESCAPE '\\')
                AND (?3 IS NULL OR session_id = ?3)
                AND (?4 IS NULL OR cwd = ?5 OR cwd LIKE ?4 ESCAPE '\\')
              ORDER BY started_at_ms DESC, id DESC
              LIMIT ?6",
        )?;
        let matching = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", escape_like(q)));
        let repo_like =
            repo_root.map(|root| format!("{}/%", escape_like(root.trim_end_matches('/'))));
        let rows = stmt
            .query_map(
                params![host_id, matching, session_id, repo_like, repo_root, limit],
                |row| {
                    Ok(crate::history::HistoryRun {
                        command: row.get(0)?,
                        cwd: row.get(1)?,
                        exit_code: row.get(2)?,
                        started_at_ms: row.get(3)?,
                        duration_ms: row.get(4)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Comandos distintos que começam com o prefixo, mais recentes primeiro.
    /// Alimenta a completação de subcomando e flag.
    /// Quantas vezes cada comando que começa com `prefix` rodou — é o "42×" da
    /// lista. Mais recentes primeiro, como `history_with_prefix`.
    pub fn history_counts_with_prefix(
        &self,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<(String, u32)>, StoreError> {
        if prefix.trim().is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT command, COUNT(*) AS uses, MAX(started_at_ms) AS last_ms
             FROM command_history
             WHERE command LIKE ?1 ESCAPE '\\'
               AND host_id IS NULL
             GROUP BY command
             ORDER BY last_ms DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![format!("{}%", escape_like(prefix)), limit], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn history_with_prefix(&self, prefix: &str, limit: i64) -> Result<Vec<String>, StoreError> {
        self.history_with_prefix_of_host(prefix, limit, None)
    }

    /// O mesmo, do ponto de vista de uma sessão de Host (regra 19).
    pub fn history_with_prefix_of_host(
        &self,
        prefix: &str,
        limit: i64,
        host_id: Option<&str>,
    ) -> Result<Vec<String>, StoreError> {
        if prefix.trim().is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT command, MAX(started_at_ms) AS last_ms
             FROM command_history
             WHERE command LIKE ?1 ESCAPE '\\'
               AND (host_id IS NULL OR host_id = ?3)
             GROUP BY command
             ORDER BY last_ms DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(
                params![format!("{}%", escape_like(prefix)), limit, host_id],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// O que a base oferece depois de `<comando> <escopo>`, filtrado pelo token.
    ///
    /// Devolve o **segmento seguinte**, não o caminho inteiro: quem digita
    /// `git com` está escolhendo o subcomando, e oferecer `commit --amend`
    /// junto pularia um passo que ele ainda não deu.
    ///
    /// `escopo` é o que já foi digitado depois do comando — vazio na raiz,
    /// `container` dentro de `docker container`. O filtro por segmento acontece
    /// em Rust e não em SQL: exprimir "exatamente mais uma palavra" em `LIKE`
    /// exigiria negar espaço com `GLOB`, que não usa o índice.
    ///
    /// A descrição vem junto porque é metade do valor da base — saber que
    /// `cherry-pick` existe ajuda menos do que saber o que ele faz.
    pub fn spec_completions(
        &self,
        command: &str,
        escopo: &str,
        token: &str,
        limit: i64,
    ) -> Result<Vec<(String, Option<String>)>, StoreError> {
        Ok(self
            .spec_completions_with_kind(command, escopo, token, limit)?
            .into_iter()
            .map(|(nome, descricao, _)| (nome, descricao))
            .collect())
    }

    /// O mesmo, com o tipo (`subcommand` ou `option`): é ele que separa a
    /// lista em grupos na tela.
    pub fn spec_completions_with_kind(
        &self,
        command: &str,
        escopo: &str,
        token: &str,
        limit: i64,
    ) -> Result<Vec<(String, Option<String>, String)>, StoreError> {
        if command.is_empty() {
            return Ok(Vec::new());
        }
        let escopo = escopo.trim();
        let prefixo = if escopo.is_empty() {
            token.to_string()
        } else {
            format!("{escopo} {token}")
        };
        // `escape_like` porque `_` casa com qualquer caractere em SQL — e nome
        // de flag tem `_` o tempo todo. Sem isto, digitar `_` traria tudo que
        // tem uma letra naquela posição.
        let padrao = format!("{}%", escape_like(&prefixo));
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT path, description, kind FROM command_spec
             WHERE command = ?1 AND path LIKE ?2 ESCAPE '\\'
             ORDER BY kind DESC, path
             LIMIT ?3",
        )?;
        let cortar = if escopo.is_empty() {
            0
        } else {
            escopo.len() + 1
        };
        let linhas = stmt
            .query_map(params![command, padrao, limit * 4], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut achados = Vec::new();
        for (path, descricao, kind) in linhas {
            let Some(resto) = path.get(cortar..) else {
                continue;
            };
            // Exatamente mais um segmento: `container ls` responde a
            // `docker container l`, mas `container ls --all` não — aquela flag
            // é de outro passo.
            if resto.is_empty() || resto.contains(' ') {
                continue;
            }
            achados.push((resto.to_string(), descricao, kind));
            if achados.len() as i64 >= limit {
                break;
            }
        }
        Ok(achados)
    }

    /// Quantos comandos o histórico guarda — a nota do grupo nas Configurações.
    pub fn command_history_total(&self) -> Result<i64, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.query_row("SELECT COUNT(*) FROM command_history", [], |row| row.get(0))?)
    }

    pub fn clear_command_history(&self, repo_root: Option<&str>) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        match repo_root {
            Some(root) => {
                let prefix = format!("{}/", root.trim_end_matches('/'));
                conn.execute(
                    "DELETE FROM command_history
                     WHERE cwd = ?1 OR cwd LIKE ?2 ESCAPE '\\'",
                    params![root, format!("{}%", escape_like(&prefix))],
                )?;
            }
            None => {
                conn.execute("DELETE FROM command_history", [])?;
            }
        }
        Ok(())
    }

    pub fn insert_block(&self, block: &crate::blocks::Block) -> Result<usize, StoreError> {
        let lines = serde_json::to_string(&block.lines)?;
        let bytes = lines.len() as i64;
        let conn = self.conn.lock();
        // O bloco emitido à tela já tem id (o contador vivo), e a linha é
        // gravada COM ele: a recarga do histórico junta por id, e um rowid
        // diferente do id da tela desenhava o mesmo `ls` duas vezes (print 12).
        conn.execute(
            "INSERT INTO block
                 (id, session_id, version, command, exit_code, started_at_ms,
                  finished_at_ms, truncated, bytes, lines, alt_screen, cwd)
             VALUES (NULLIF(?12, 0), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                block.session_id,
                BLOCK_VERSION,
                block.command,
                block.exit_code,
                block.started_at_ms,
                block.finished_at_ms,
                block.truncated as i64,
                bytes,
                lines,
                block.alt_screen,
                block.cwd,
                block.id as i64,
            ],
        )?;

        // Poda por contagem E por tamanho: um `cat` de log enorme estoura o
        // segundo teto muito antes do primeiro. Roda fora do caminho do que o
        // usuário vê — o bloco já foi emitido antes desta função ser chamada.
        let pruned = conn.execute(
            "DELETE FROM block WHERE session_id = ?1 AND id NOT IN (
                 SELECT id FROM (
                     SELECT id,
                            ROW_NUMBER() OVER (ORDER BY id DESC) AS pos,
                            SUM(bytes) OVER (ORDER BY id DESC) AS running
                     FROM block WHERE session_id = ?1
                 )
                 WHERE pos <= ?2 AND running <= ?3
             )",
            params![block.session_id, BLOCK_CAP_COUNT, BLOCK_CAP_BYTES],
        )?;
        Ok(pruned)
    }

    /// Maior id já gravado, de qualquer sessão.
    ///
    /// É o piso do contador de ids vivos: o bloco emitido para a tela e o bloco
    /// lido de volta do disco convivem na mesma lista.
    pub fn max_block_id(&self) -> Result<u64, StoreError> {
        let conn = self.conn.lock();
        // `AUTOINCREMENT` nunca reusa um id, nem o de linha apagada (sessão
        // fechada, poda): o próximo rowid sai do `sqlite_sequence`, não do
        // `MAX(id)`. Semear pelo `MAX` deixava o id vivo do bloco abaixo do
        // rowid gravado, e a recarga do histórico desenhava o mesmo `ls` duas
        // vezes — com ids diferentes, o merge não reconhecia a cópia.
        let max: Option<i64> = conn.query_row(
            "SELECT MAX(COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'block'), 0),
                        COALESCE((SELECT MAX(id) FROM block), 0))",
            [],
            |row| row.get(0),
        )?;
        Ok(max.unwrap_or(0).max(0) as u64)
    }

    /// Blocos de uma sessão, do mais antigo para o mais novo (ordem de leitura).
    pub fn list_blocks(
        &self,
        session_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::blocks::Block>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, version, command, exit_code, started_at_ms,
                    finished_at_ms, truncated, lines, alt_screen, cwd
             FROM block WHERE session_id = ?1
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![session_id, limit], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i32>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, bool>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut blocks: Vec<crate::blocks::Block> = rows
            .into_iter()
            .filter(|row| row.2 == BLOCK_VERSION)
            .filter_map(|row| {
                let lines = serde_json::from_str(&row.8).ok()?;
                Some(crate::blocks::Block {
                    id: row.0 as u64,
                    session_id: row.1,
                    command: row.3,
                    exit_code: row.4,
                    started_at_ms: row.5,
                    finished_at_ms: row.6,
                    lines,
                    truncated: row.7.max(0) as usize,
                    alt_screen: row.9,
                    cwd: row.10,
                })
            })
            .collect();
        blocks.reverse();
        Ok(blocks)
    }

    /// Apaga os blocos de uma sessão viva — é o `clear`.
    ///
    /// Diferente do descarte da sessão (`remove_session`), que leva a linha da
    /// sessão junto: aqui ela continua, só sem o que já rolou.
    pub fn drop_blocks(&self, session_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM block WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Fotografia do comando em execução.
    ///
    /// Sem isto, um crash no meio de um `cargo build` de cinco minutos perde a
    /// saída inteira — o bloco só nasce no `133;D`. Uma linha por sessão, sempre
    /// substituída.
    ///
    /// Recebe as linhas já extraídas e redigidas, nunca o byte cru do PTY (ver
    /// `blocks::for_disk`). Elas vão na coluna `bytes` como JSON: a coluna
    /// nova que o nome pediria custaria um degrau de schema, e o conteúdo é de
    /// passagem — uma linha por sessão, consumida no boot seguinte.
    #[allow(clippy::too_many_arguments)]
    pub fn save_checkpoint(
        &self,
        session_id: &str,
        command: &str,
        started_at_ms: i64,
        cols: u16,
        rows: u16,
        lines: &[crate::blocks::LogicalLine],
        truncated: usize,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(&CheckpointBody {
            lines: lines.to_vec(),
            truncated,
        })?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO block_checkpoint
                 (session_id, command, started_at_ms, cols, rows, bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(session_id) DO UPDATE SET
                 command = ?2, started_at_ms = ?3, cols = ?4, rows = ?5, bytes = ?6",
            params![session_id, command, started_at_ms, cols, rows, bytes],
        )?;
        Ok(())
    }

    pub fn clear_checkpoint(&self, session_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM block_checkpoint WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Quando começou o comando que o checkpoint de `session_id` guarda (D4:
    /// a sessão que segue viva no daemon refaz o bloco com esta hora).
    pub fn checkpoint_started_at(&self, session_id: &str) -> Result<Option<i64>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT started_at_ms FROM block_checkpoint WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Checkpoints órfãos viram blocos interrompidos e são consumidos.
    ///
    /// Rodado no boot: se existe checkpoint, o app morreu com um comando
    /// rodando — `exit_code` nulo é justamente o "não terminou".
    pub fn drain_checkpoints(&self) -> Result<usize, StoreError> {
        self.drain_checkpoints_where(|_| true)
    }

    /// [`Self::drain_checkpoints`] só das sessões em que `take` diz sim. O
    /// boot deixa de fora as que seguem vivas no daemon (D4), e drena a de
    /// uma delas que não religou.
    pub fn drain_checkpoints_where(
        &self,
        take: impl Fn(&str) -> bool,
    ) -> Result<usize, StoreError> {
        let rows: Vec<(String, String, i64, u16, u16, Vec<u8>)> = {
            let conn = self.conn.lock();
            let mut stmt = conn.prepare(
                "SELECT session_id, command, started_at_ms, cols, rows, bytes
                 FROM block_checkpoint",
            )?;
            let mapped = stmt
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        let rows: Vec<_> = rows.into_iter().filter(|row| take(&row.0)).collect();
        let count = rows.len();
        // No boot o dreno roda antes do `blocks::install` semear o contador.
        if count > 0 {
            crate::blocks::seed_ids(self.max_block_id()?);
        }
        for (session_id, command, started_at_ms, cols, rows_n, bytes) in rows {
            let (lines, truncated) = match serde_json::from_slice::<CheckpointBody>(&bytes) {
                Ok(body) => (body.lines, body.truncated),
                // Gravado por uma versão anterior: o byte cru do PTY.
                Err(_) => crate::blocks::extract_lines(&bytes, cols, rows_n),
            };
            // A mesma redação do `blocks::build`: o dreno monta o bloco por
            // fora dele. As linhas novas já chegam redigidas; as do formato
            // antigo, não.
            let lines = crate::blocks::redact_lines(lines);
            // Id do mesmo contador dos blocos vivos: rowid automático podia
            // tomar o id de um bloco vivo ainda na fila de gravação.
            let block = crate::blocks::Block {
                id: crate::blocks::next_id(),
                session_id: session_id.clone(),
                command: redact(&command).into_owned(),
                exit_code: None,
                // Checkpoint só existe fora de tela alternada, e não carrega
                // cwd: quem o gravou é a thread emitter, no meio do comando.
                alt_screen: false,
                cwd: None,
                started_at_ms,
                finished_at_ms: started_at_ms,
                lines,
                truncated,
            };
            self.insert_block(&block)?;
            self.clear_checkpoint(&session_id)?;
        }
        Ok(count)
    }

    /// Repassa a redação de hoje no que versões antigas já gravaram, uma vez.
    ///
    /// O dreno antigo montava bloco sem redação, e o `redact` ganhou padrões
    /// depois: o que está no banco não passa pelo caminho de gravação de novo.
    /// Esta passada reescreve só as linhas que mudam, e depois roda `VACUUM`:
    /// antes do `secure_delete`, todo checkpoint apagado deixava o byte cru do
    /// PTY em página livre — o que torna o `VACUUM` necessário mesmo quando
    /// nenhuma linha muda.
    ///
    /// Uma vez por banco, marcada em `settings`, e não por degrau de `migrate`:
    /// degrau é número disputado entre branches, e a passada não muda schema.
    /// Duas marcas: [`LEGACY_REDACTION_KEY`] entra na transação da redação, e
    /// [`LEGACY_VACUUM_KEY`] depois do `VACUUM` — se ele falhar, só ele é
    /// retentado no boot seguinte.
    ///
    /// Roda na thread de boot ANTES do `ready`: a tela não pode ler um bloco
    /// antigo antes da passada, e com o lock do store preso um comando
    /// síncrono travaria a main thread.
    ///
    /// Devolve `None` se não havia nada a fazer, ou quantas alterações fez
    /// (célula reescrita ou linha duplicada removida — não linhas distintas).
    pub fn redact_legacy_once(&self) -> Result<Option<usize>, StoreError> {
        let mut conn = self.conn.lock();
        let redacted = has_setting(&conn, LEGACY_REDACTION_KEY)?;
        let vacuumed = has_setting(&conn, LEGACY_VACUUM_KEY)?;
        if redacted && vacuumed {
            return Ok(None);
        }

        let mut changes = 0;
        if !redacted {
            let tx = conn.transaction()?;
            for (table, column) in LEGACY_TEXT_COLUMNS {
                changes += redact_text_column(&tx, table, column)?;
            }
            changes += redact_command_history(&tx)?;
            changes += redact_block_lines(&tx)?;
            changes += redact_checkpoint_lines(&tx)?;
            set_marker(&tx, LEGACY_REDACTION_KEY)?;
            tx.commit()?;
        }
        if !vacuumed {
            conn.execute_batch("VACUUM")?;
            set_marker(&conn, LEGACY_VACUUM_KEY)?;
        }
        Ok(Some(changes))
    }

    pub fn list_snippets(&self) -> Result<Vec<crate::snippet::Snippet>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, command, description, tags FROM snippet
             ORDER BY uses DESC, last_used_at_ms DESC, name ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let tags: Option<String> = row.get(4)?;
                Ok(crate::snippet::Snippet {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    command: row.get(2)?,
                    description: row.get(3)?,
                    tags: tags
                        .map(|raw| {
                            raw.split('\u{1f}')
                                .filter(|tag| !tag.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    source: crate::snippet::Source::Local,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn save_snippet(&self, snippet: &crate::snippet::Snippet) -> Result<(), StoreError> {
        let tags = snippet.tags.join("\u{1f}");
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO snippet (id, name, command, description, tags, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 name = ?2, command = ?3, description = ?4, tags = ?5",
            params![
                snippet.id,
                snippet.name,
                snippet.command,
                snippet.description,
                tags,
                crate::approvals::now_ms() as i64,
            ],
        )?;
        Ok(())
    }

    pub fn delete_snippet(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM snippet WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// "Não perguntar mais": a assinatura entra redigida, como tudo que vai
    /// ao disco (princípio #10).
    pub fn refuse_snippet_invite(&self, signature: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR IGNORE INTO snippet_invite_refusal (signature, created_at_ms)
             VALUES (?1, ?2)",
            params![
                redact(signature).as_ref(),
                crate::approvals::now_ms() as i64
            ],
        )?;
        Ok(())
    }

    pub fn snippet_invite_refused(&self, signature: &str) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM snippet_invite_refusal WHERE signature = ?1)",
            params![redact(signature).as_ref()],
            |row| row.get(0),
        )?)
    }

    pub fn list_snippet_invite_refusals(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT signature FROM snippet_invite_refusal ORDER BY created_at_ms DESC")?;
        let rows = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    pub fn delete_snippet_invite_refusal(&self, signature: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM snippet_invite_refusal WHERE signature = ?1",
            params![signature],
        )?;
        Ok(())
    }

    /// Os `curl` do histórico que começaram antes de `before_ms`, os mais
    /// novos primeiro — o convite conta repetições que atravessam reinícios.
    pub fn curl_history_before(
        &self,
        before_ms: i64,
        limit: i64,
    ) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT command FROM command_history
             WHERE command LIKE 'curl %' AND started_at_ms < ?1
             ORDER BY started_at_ms DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![before_ms, limit], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    pub fn touch_snippet(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE snippet SET uses = uses + 1, last_used_at_ms = ?2 WHERE id = ?1",
            params![id, crate::approvals::now_ms() as i64],
        )?;
        Ok(())
    }

    /// Põe `path` no topo das pastas recentes (upsert pelo caminho) e poda o
    /// que passou de [`RECENT_FOLDERS_KEPT`], os mais antigos primeiro. `kind`
    /// toma o lugar do modo anterior; `None` mantém o que a pasta tinha (shell,
    /// se ela é nova na lista).
    pub fn touch_recent_folder(
        &self,
        path: &str,
        at_ms: i64,
        kind: Option<&SessionKind>,
    ) -> Result<(), StoreError> {
        let new_kind = kind.map(serde_json::to_string).transpose()?;
        let shell = serde_json::to_string(&SessionKind::Shell)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO recent_folder (path, last_opened_at_ms, kind) VALUES (?1, ?2, COALESCE(?3, ?4))
             ON CONFLICT(path) DO UPDATE SET
                last_opened_at_ms = excluded.last_opened_at_ms,
                kind = COALESCE(?3, recent_folder.kind)",
            params![path, at_ms, new_kind, shell],
        )?;
        conn.execute(
            "DELETE FROM recent_folder WHERE path NOT IN (
                 SELECT path FROM recent_folder
                 ORDER BY last_opened_at_ms DESC, path ASC LIMIT ?1)",
            params![RECENT_FOLDERS_KEPT],
        )?;
        Ok(())
    }

    /// As pastas recentes, mais recente primeiro, no máximo
    /// [`RECENT_FOLDERS_SHOWN`]. Pasta que sumiu do disco sai da lista mas
    /// fica no banco: um volume desmontado volta a aparecer quando remontar.
    ///
    /// Volume que pode não estar montado ([`super::cwd::may_hang_shared_thread`])
    /// entra sem `stat` — num mount morto o `stat` pendura sem timeout.
    pub fn list_recent_folders(&self) -> Result<Vec<RecentFolder>, StoreError> {
        let rows = {
            let conn = self.conn.lock();
            // Sem a coluna (o degrau 18 falhou), tudo abre como shell: a lista
            // não pode sumir por isso.
            let kind = if has_column(&conn, "recent_folder", "kind")? {
                "kind"
            } else {
                "''"
            };
            let mut stmt = conn.prepare(&format!(
                "SELECT path, last_opened_at_ms, {kind} FROM recent_folder
                 ORDER BY last_opened_at_ms DESC, path ASC",
            ))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(RecentFolder {
                        path: row.get(0)?,
                        last_opened_at_ms: row.get(1)?,
                        // Tipo que este binário não conhece abre como shell:
                        // não pode derrubar a lista inteira.
                        kind: serde_json::from_str(&row.get::<_, String>(2)?)
                            .unwrap_or(SessionKind::Shell),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        Ok(rows
            .into_iter()
            .filter(|f| {
                let path = Path::new(&f.path);
                super::cwd::may_hang_shared_thread(path) || path.is_dir()
            })
            .take(RECENT_FOLDERS_SHOWN)
            .collect())
    }

    pub fn list_orbit_graphs(&self) -> Result<Vec<crate::orbit::Graph>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT body_json FROM orbit_graph ORDER BY updated_at_ms DESC")?;
        let bodies = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<Result<_, _>>()?)
    }

    pub fn get_orbit_graph(
        &self,
        id: &str,
    ) -> Result<Option<crate::orbit::Stored<crate::orbit::Graph>>, StoreError> {
        self.get_orbit_row("orbit_graph", id)
    }

    /// Grava (ou substitui) o grafo. `imported_hash = None` mantém o que já
    /// estava: edição do dono depois de importar não apaga a origem.
    pub fn save_orbit_graph(
        &self,
        graph: &crate::orbit::Graph,
        consented: bool,
        imported_hash: Option<&str>,
    ) -> Result<(), StoreError> {
        // A barreira: valor de variável secreta nunca chega ao banco, venha
        // o grafo de onde vier (front, run, import).
        let mut graph = graph.clone();
        crate::orbit::secret::strip(&mut graph);
        let graph = &graph;
        let body = serde_json::to_string(graph)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_graph
                 (id, name, dir, body_json, updated_at_ms, imported_hash, consented)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 name = ?2, dir = ?3, body_json = ?4, updated_at_ms = ?5,
                 imported_hash = COALESCE(?6, imported_hash), consented = ?7",
            params![
                graph.id,
                graph.name,
                graph.dir,
                body,
                crate::approvals::now_ms() as i64,
                imported_hash,
                consented,
            ],
        )?;
        Ok(())
    }

    pub fn delete_orbit_graph(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM orbit_graph WHERE id = ?1", params![id])?;
        // O `.md` fica no disco (é do dono); só o vínculo sai.
        conn.execute(
            "DELETE FROM orbit_note_file WHERE graph_id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Os vínculos nota → `.md` do grafo (B5, [`crate::orbit::note_file`]).
    pub fn orbit_note_files(
        &self,
        graph_id: &str,
    ) -> Result<Vec<crate::orbit::note_file::Link>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT node_id, dir, file, hash, conflict_disk, conflict_mine, cache_hash
             FROM orbit_note_file WHERE graph_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![graph_id], |row| {
                let disk: Option<String> = row.get(4)?;
                let mine: Option<String> = row.get(5)?;
                Ok(crate::orbit::note_file::Link {
                    node_id: row.get(0)?,
                    dir: row.get(1)?,
                    file: row.get(2)?,
                    hash: row.get(3)?,
                    cache_hash: row.get(6)?,
                    // A versão do dono só fica no banco enquanto o conflito
                    // está pendente (decisão do dono, B5).
                    conflict: disk
                        .zip(mine)
                        .map(|(disk, mine)| crate::orbit::note_file::Pending { disk, mine }),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_orbit_note_file(
        &self,
        graph_id: &str,
        link: &crate::orbit::note_file::Link,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_note_file
                 (graph_id, node_id, dir, file, hash, conflict_disk, conflict_mine, cache_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(graph_id, node_id) DO UPDATE SET
                 dir = ?3, file = ?4, hash = ?5, conflict_disk = ?6, conflict_mine = ?7,
                 cache_hash = ?8",
            params![
                graph_id,
                link.node_id,
                link.dir,
                link.file,
                link.hash,
                link.conflict.as_ref().map(|p| &p.disk),
                link.conflict.as_ref().map(|p| &p.mine),
                link.cache_hash,
            ],
        )?;
        Ok(())
    }

    pub fn delete_orbit_note_file(&self, graph_id: &str, node_id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM orbit_note_file WHERE graph_id = ?1 AND node_id = ?2",
            params![graph_id, node_id],
        )?;
        Ok(())
    }

    pub fn list_orbit_integrations(&self) -> Result<Vec<crate::orbit::Integration>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT body_json FROM orbit_integration ORDER BY name")?;
        let bodies = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<Result<_, _>>()?)
    }

    pub fn get_orbit_integration(
        &self,
        id: &str,
    ) -> Result<Option<crate::orbit::Stored<crate::orbit::Integration>>, StoreError> {
        self.get_orbit_row("orbit_integration", id)
    }

    /// Mesma regra de `save_orbit_graph` para `imported_hash`.
    pub fn save_orbit_integration(
        &self,
        integration: &crate::orbit::Integration,
        consented: bool,
        imported_hash: Option<&str>,
    ) -> Result<(), StoreError> {
        let body = serde_json::to_string(integration)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_integration
                 (id, name, body_json, updated_at_ms, imported_hash, consented)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 name = ?2, body_json = ?3, updated_at_ms = ?4,
                 imported_hash = COALESCE(?5, imported_hash), consented = ?6",
            params![
                integration.id,
                integration.name,
                body,
                crate::approvals::now_ms() as i64,
                imported_hash,
                consented,
            ],
        )?;
        Ok(())
    }

    pub fn delete_orbit_integration(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM orbit_integration WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// A biblioteca de papéis desta máquina, por nome (sem diferenciar caixa).
    pub fn list_orbit_roles(&self) -> Result<Vec<crate::orbit::Role>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT body_json FROM orbit_role ORDER BY name COLLATE NOCASE")?;
        let bodies = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<Result<_, _>>()?)
    }

    pub fn get_orbit_role(&self, name: &str) -> Result<Option<crate::orbit::Role>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let body = conn
            .query_row(
                "SELECT body_json FROM orbit_role WHERE name = ?1",
                params![name],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Grava (ou substitui) o papel. `imported_hash = None` mantém o que já
    /// estava, como no grafo.
    pub fn save_orbit_role(
        &self,
        role: &crate::orbit::Role,
        imported_hash: Option<&str>,
    ) -> Result<(), StoreError> {
        let body = serde_json::to_string(role)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_role (name, body_json, updated_at_ms, imported_hash)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET
                 body_json = ?2, updated_at_ms = ?3,
                 imported_hash = COALESCE(?4, imported_hash)",
            params![
                role.name,
                body,
                crate::approvals::now_ms() as i64,
                imported_hash,
            ],
        )?;
        Ok(())
    }

    pub fn delete_orbit_role(&self, name: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM orbit_role WHERE name = ?1", params![name])?;
        Ok(())
    }

    /// Troca a chave do papel numa transação: a linha nova nasce com o corpo
    /// renomeado e a antiga sai. Quem chama já conferiu que `to` não existe.
    pub fn rename_orbit_role(&self, from: &str, to: &str) -> Result<(), StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let body = conn
            .query_row(
                "SELECT body_json FROM orbit_role WHERE name = ?1",
                params![from],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(body) = body else { return Ok(()) };
        let mut role: crate::orbit::Role = serde_json::from_str(&body)?;
        role.name = to.to_string();
        let body = serde_json::to_string(&role)?;
        conn.execute_batch("BEGIN")?;
        let done = conn
            .execute(
                "INSERT INTO orbit_role (name, body_json, updated_at_ms, imported_hash)
                 SELECT ?2, ?3, ?4, imported_hash FROM orbit_role WHERE name = ?1",
                params![from, to, body, crate::approvals::now_ms() as i64],
            )
            .and_then(|_| conn.execute("DELETE FROM orbit_role WHERE name = ?1", params![from]));
        match done {
            Ok(_) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// Os moldes desta máquina, por nome (sem diferenciar caixa).
    pub fn list_orbit_templates(
        &self,
    ) -> Result<Vec<crate::orbit::template::Template>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, body_json FROM orbit_template ORDER BY name COLLATE NOCASE")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        // Um molde ilegível não derruba a lista inteira: sai do log só o id
        // (o corpo pode ter prompt e comando).
        Ok(rows
            .iter()
            .filter_map(|(id, body)| match serde_json::from_str(body) {
                Ok(t) => Some(t),
                Err(e) => {
                    eprintln!("[tyba] molde {id} ilegível, fora da lista: {e}");
                    None
                }
            })
            .collect())
    }

    pub fn get_orbit_template(
        &self,
        id: &str,
    ) -> Result<Option<crate::orbit::template::Template>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let body = conn
            .query_row(
                "SELECT body_json FROM orbit_template WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Grava (ou substitui) o molde.
    pub fn save_orbit_template(
        &self,
        template: &crate::orbit::template::Template,
    ) -> Result<(), StoreError> {
        // A barreira: valor de variável secreta nunca chega ao banco.
        let mut template = template.clone();
        template.strip_secrets();
        let template = &template;
        let body = serde_json::to_string(template)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_template (id, name, body_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                 name = ?2, body_json = ?3, updated_at_ms = ?4",
            params![
                template.id,
                template.name,
                body,
                crate::approvals::now_ms() as i64,
            ],
        )?;
        Ok(())
    }

    pub fn delete_orbit_template(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM orbit_template WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Grava (ou substitui) o estado de uma execução do Orbit. Retrato com
    /// versão menor que a gravada é velho (chegou fora de ordem) e é ignorado.
    pub fn save_orbit_run(&self, run: &crate::orbit::run::Run) -> Result<(), StoreError> {
        let body = serde_json::to_string(run)?;
        let status = serde_json::to_value(run.status)?
            .as_str()
            .unwrap_or_default()
            .to_string();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO orbit_run
                 (id, graph_id, started_at_ms, finished_at_ms, status, body_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 finished_at_ms = ?4, status = ?5, body_json = ?6
             WHERE ?7 >= COALESCE(json_extract(orbit_run.body_json, '$.version'), 0)",
            params![
                run.id,
                run.graph_id,
                run.started_at as i64,
                run.finished_at.map(|t| t as i64),
                status,
                body,
                run.version as i64,
            ],
        )?;
        Ok(())
    }

    /// Testes: grava o corpo de um run como veio, para simular o formato de
    /// uma versão anterior (campo que a de agora não grava mais).
    #[cfg(test)]
    pub(crate) fn put_orbit_run_body(&self, id: &str, body: &str) -> Result<(), StoreError> {
        self.conn.lock().execute(
            "UPDATE orbit_run SET body_json = ?2 WHERE id = ?1",
            params![id, body],
        )?;
        Ok(())
    }

    pub fn get_orbit_run(&self, id: &str) -> Result<Option<crate::orbit::run::Run>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let body = conn
            .query_row(
                "SELECT body_json FROM orbit_run WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(body.map(|b| serde_json::from_str(&b)).transpose()?)
    }

    /// Execuções gravadas como `running`, de qualquer grafo. No boot nenhuma
    /// está viva: são as que o app deixou abertas ao fechar.
    pub fn list_running_orbit_runs(&self) -> Result<Vec<crate::orbit::run::Run>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT body_json FROM orbit_run WHERE status = 'running'")?;
        let bodies = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<Result<_, _>>()?)
    }

    /// As `limit` execuções mais recentes do grafo, da mais nova para a mais velha.
    pub fn list_orbit_runs(
        &self,
        graph_id: &str,
        limit: usize,
    ) -> Result<Vec<crate::orbit::run::Run>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT body_json FROM orbit_run WHERE graph_id = ?1
             ORDER BY started_at_ms DESC, rowid DESC LIMIT ?2",
        )?;
        let bodies = stmt
            .query_map(params![graph_id, limit as i64], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(bodies
            .iter()
            .map(|b| serde_json::from_str(b))
            .collect::<Result<_, _>>()?)
    }

    /// Apaga as execuções além das `keep` mais recentes do grafo e devolve os
    /// ids apagados — a pasta de cada uma sai junto, por quem chamou. Runs de
    /// teste ("Testar com a última entrada") têm janela própria e não tiram
    /// vaga dos runs de verdade; ids em `protect` (rodando, agente vivo) ficam.
    pub fn prune_orbit_runs(
        &self,
        graph_id: &str,
        keep: usize,
        protect: &std::collections::HashSet<String>,
    ) -> Result<Vec<String>, StoreError> {
        #[derive(serde::Deserialize)]
        struct Flags {
            #[serde(default)]
            test: bool,
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let ids = {
            let mut stmt = tx.prepare(
                "SELECT id, body_json FROM orbit_run WHERE graph_id = ?1
                 ORDER BY started_at_ms DESC, rowid DESC",
            )?;
            let rows = stmt
                .query_map(params![graph_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            // [runs de verdade, runs de teste]
            let mut kept = [0usize; 2];
            let mut ids = Vec::new();
            for (id, body) in rows {
                let flags: Flags = serde_json::from_str(&body)?;
                let slot = &mut kept[usize::from(flags.test)];
                if *slot < keep {
                    *slot += 1;
                } else if !protect.contains(&id) {
                    ids.push(id);
                }
            }
            ids
        };
        for id in &ids {
            tx.execute("DELETE FROM orbit_run WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// `table` é sempre uma das duas tabelas do Orbit, nunca entrada externa.
    fn get_orbit_row<T: serde::de::DeserializeOwned>(
        &self,
        table: &'static str,
        id: &str,
    ) -> Result<Option<crate::orbit::Stored<T>>, StoreError> {
        use rusqlite::OptionalExtension;
        let conn = self.conn.lock();
        let row = conn
            .query_row(
                &format!("SELECT body_json, consented, imported_hash FROM {table} WHERE id = ?1"),
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((body, consented, imported_hash)) = row else {
            return Ok(None);
        };
        Ok(Some(crate::orbit::Stored {
            value: serde_json::from_str(&body)?,
            consented,
            imported_hash,
        }))
    }

    pub fn save_layout(&self, rows: &LayoutRows) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM panes", [])?;
        tx.execute("DELETE FROM tabs", [])?;
        tx.execute("DELETE FROM workspaces", [])?;
        for w in &rows.workspaces {
            tx.execute(
                "INSERT INTO workspaces
                     (id, name, name_locked, repo_root, color, group_name, kind, position,
                      active_tab, side_view, side_ratio, side_expanded, created_at,
                      launch_config_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    w.id,
                    w.name,
                    w.name_locked,
                    w.repo_root,
                    w.color,
                    w.group_name,
                    w.kind,
                    w.position,
                    w.active_tab,
                    w.side_view,
                    w.side_ratio,
                    w.side_expanded,
                    w.created_at,
                    w.launch_config_id
                ],
            )?;
        }
        for t in &rows.tabs {
            tx.execute(
                "INSERT INTO tabs (id, workspace_id, title, view, position, active_pane, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    t.id,
                    t.workspace_id,
                    t.title,
                    t.view,
                    t.position,
                    t.active_pane,
                    t.created_at
                ],
            )?;
        }
        for p in &rows.panes {
            tx.execute(
                "INSERT INTO panes (id, tab_id, parent_id, split, ratio, position, session_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    p.id,
                    p.tab_id,
                    p.parent_id,
                    p.split,
                    p.ratio,
                    p.position,
                    p.session_id
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_layout(&self) -> Result<LayoutRows, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, name_locked, repo_root, color, group_name, kind, position,
                    active_tab, side_view, side_ratio, side_expanded, created_at,
                    launch_config_id
             FROM workspaces ORDER BY position",
        )?;
        let workspaces = stmt
            .query_map([], |row| {
                Ok(WorkspaceRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    name_locked: row.get(2)?,
                    repo_root: row.get(3)?,
                    color: row.get(4)?,
                    group_name: row.get(5)?,
                    kind: row.get(6)?,
                    position: row.get(7)?,
                    active_tab: row.get(8)?,
                    side_view: row.get(9)?,
                    side_ratio: row.get(10)?,
                    side_expanded: row.get(11)?,
                    created_at: row.get(12)?,
                    launch_config_id: row.get(13)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, title, view, position, active_pane, created_at
             FROM tabs ORDER BY position",
        )?;
        let tabs = stmt
            .query_map([], |row| {
                Ok(TabRow {
                    id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    title: row.get(2)?,
                    view: row.get(3)?,
                    position: row.get(4)?,
                    active_pane: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, tab_id, parent_id, split, ratio, position, session_id FROM panes",
        )?;
        let panes = stmt
            .query_map([], |row| {
                Ok(PaneRow {
                    id: row.get(0)?,
                    tab_id: row.get(1)?,
                    parent_id: row.get(2)?,
                    split: row.get(3)?,
                    ratio: row.get(4)?,
                    position: row.get(5)?,
                    session_id: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(LayoutRows {
            workspaces,
            tabs,
            panes,
        })
    }

    pub fn upsert_launch_config(&self, rows: &LaunchConfigRows) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for cfg in &rows.configs {
            tx.execute(
                "DELETE FROM launch_config_pane WHERE config_id = ?1",
                params![cfg.id],
            )?;
            tx.execute(
                "DELETE FROM launch_config_tab WHERE config_id = ?1",
                params![cfg.id],
            )?;
            tx.execute(
                "DELETE FROM launch_config_slot WHERE config_id = ?1",
                params![cfg.id],
            )?;
            tx.execute(
                "INSERT INTO launch_config (id, name, slug, repo_root, source, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    name = ?2, slug = ?3, repo_root = ?4, source = ?5, updated_at = ?7",
                params![
                    cfg.id,
                    cfg.name,
                    cfg.slug,
                    cfg.repo_root,
                    cfg.source,
                    cfg.created_at,
                    cfg.updated_at
                ],
            )?;
        }
        for s in &rows.slots {
            tx.execute(
                "INSERT INTO launch_config_slot
                     (id, config_id, name, kind, cwd_rel, isolate, initial_prompt,
                      model, run_on_open, position)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    s.id,
                    s.config_id,
                    s.name,
                    s.kind,
                    s.cwd_rel,
                    s.isolate,
                    s.initial_prompt,
                    s.model,
                    s.run_on_open,
                    s.position
                ],
            )?;
        }
        for t in &rows.tabs {
            tx.execute(
                "INSERT INTO launch_config_tab (id, config_id, title, position)
                 VALUES (?1, ?2, ?3, ?4)",
                params![t.id, t.config_id, t.title, t.position],
            )?;
        }
        for p in &rows.panes {
            tx.execute(
                "INSERT INTO launch_config_pane
                     (id, config_id, tab_id, parent_id, split, ratio, position, slot_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    p.pane.id,
                    p.config_id,
                    p.pane.tab_id,
                    p.pane.parent_id,
                    p.pane.split,
                    p.pane.ratio,
                    p.pane.position,
                    p.pane.session_id
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_launch_configs(&self) -> Result<LaunchConfigRows, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, slug, repo_root, source, created_at, updated_at
             FROM launch_config ORDER BY name",
        )?;
        let configs = stmt
            .query_map([], |row| {
                Ok(ConfigRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    slug: row.get(2)?,
                    repo_root: row.get(3)?,
                    source: row.get(4)?,
                    created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, config_id, name, kind, cwd_rel, isolate, initial_prompt,
                    model, run_on_open, position
             FROM launch_config_slot ORDER BY position",
        )?;
        let slots = stmt
            .query_map([], |row| {
                Ok(SlotRow {
                    id: row.get(0)?,
                    config_id: row.get(1)?,
                    name: row.get(2)?,
                    kind: row.get(3)?,
                    cwd_rel: row.get(4)?,
                    isolate: row.get(5)?,
                    initial_prompt: row.get(6)?,
                    model: row.get(7)?,
                    run_on_open: row.get(8)?,
                    position: row.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, config_id, title, position FROM launch_config_tab ORDER BY position",
        )?;
        let tabs = stmt
            .query_map([], |row| {
                Ok(ConfigTabRow {
                    id: row.get(0)?,
                    config_id: row.get(1)?,
                    title: row.get(2)?,
                    position: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, config_id, tab_id, parent_id, split, ratio, position, slot_id
             FROM launch_config_pane",
        )?;
        let panes = stmt
            .query_map([], |row| {
                Ok(ConfigPaneRow {
                    config_id: row.get(1)?,
                    pane: PaneRow {
                        id: row.get(0)?,
                        tab_id: row.get(2)?,
                        parent_id: row.get(3)?,
                        split: row.get(4)?,
                        ratio: row.get(5)?,
                        position: row.get(6)?,
                        session_id: row.get(7)?,
                    },
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(LaunchConfigRows {
            configs,
            slots,
            tabs,
            panes,
        })
    }

    pub fn delete_launch_config(&self, id: &str) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM launch_config_pane WHERE config_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM launch_config_tab WHERE config_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM launch_config_slot WHERE config_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM launch_config WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_sessions(&self) -> Result<Vec<Session>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, kind, title, repo_root, worktree, status, created_at, cwd,
                    agent_conversation_id, agent_conversation_cwd, profile, login_for,
                    profile_mode, follows_cd, profile_born_in
             FROM sessions ORDER BY created_at",
        )?;
        let raw = stmt
            .query_map([], |row| {
                Ok(RawSession {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    title: row.get(2)?,
                    repo_root: row.get(3)?,
                    worktree: row.get(4)?,
                    status: row.get(5)?,
                    created_at: row.get(6)?,
                    cwd: row.get(7)?,
                    agent_conversation_id: row.get(8)?,
                    agent_conversation_cwd: row.get(9)?,
                    profile: row.get(10)?,
                    login_for: row.get(11)?,
                    profile_mode: row.get(12)?,
                    follows_cd: row.get(13)?,
                    profile_born_in: row.get(14)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        raw.into_iter().map(RawSession::into_session).collect()
    }

    /// Grava uma entrada do histórico de notificações e poda: some o que tem
    /// mais de 7 dias e o que passa das 500 mais novas. Devolve o `id`.
    ///
    /// `session_title`, `command` e `detail` passam pela redação aqui de novo
    /// (princípio #10): quem chama já mascarou e cortou, mas a garantia fica no
    /// ponto de escrita.
    /// O `id` é `AUTOINCREMENT` de propósito: depois da poda um id antigo nunca
    /// volta, e um "marcar lido" atrasado não acerta linha nova.
    pub fn insert_notification(
        &self,
        e: &crate::notifications::NotificationEntry,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        use crate::notifications::{window_str, MAX_ENTRIES, RETENTION_MS};
        let session_title = redact(&e.session_title).into_owned();
        let command = e.command.as_deref().map(|c| redact(c).into_owned());
        let detail = e.detail.as_deref().map(|d| redact(d).into_owned());
        let decision = e.decision.map(enum_text).transpose()?;
        let risk = e.risk.map(enum_text).transpose()?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO notification
                 (at_ms, session_id, session_title, agent, kind, category, approval_id,
                  pending, decision, risk, command, detail, usage_window, usage_pct,
                  usage_resets_at, read)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                e.at_ms,
                e.session_id.to_string(),
                session_title,
                e.agent,
                e.kind.as_str(),
                e.category.as_str(),
                e.approval_id.map(|id| id as i64),
                e.pending,
                decision,
                risk,
                command,
                detail,
                e.usage.map(|u| window_str(u.window)),
                e.usage.map(|u| u.pct),
                e.usage.and_then(|u| u.resets_at).map(|r| r as i64),
                e.read,
            ],
        )?;
        let id = conn.last_insert_rowid() as u64;
        if let Some(remote) = &e.remote {
            conn.execute(
                "INSERT OR REPLACE INTO notification_remote
                     (notification_id, host_id, event, tool_name)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    id as i64,
                    remote.host_id,
                    remote.event,
                    remote.tool_name.as_deref().map(|t| redact(t).into_owned()),
                ],
            )?;
        }
        conn.execute(
            "DELETE FROM notification WHERE at_ms < ?1",
            params![now_ms - RETENTION_MS],
        )?;
        conn.execute(
            "DELETE FROM notification WHERE id NOT IN (
                 SELECT id FROM notification ORDER BY at_ms DESC, id DESC LIMIT ?1)",
            params![MAX_ENTRIES],
        )?;
        // Linha podada (ou apagada com a sessão) leva as contagens junto.
        conn.execute(
            "DELETE FROM notification_turn
             WHERE notification_id NOT IN (SELECT id FROM notification)",
            [],
        )?;
        conn.execute(
            "DELETE FROM notification_remote
             WHERE notification_id NOT IN (SELECT id FROM notification)",
            [],
        )?;
        Ok(id)
    }

    /// Grava as contagens do turno na linha "terminou"/"falhou" que ele
    /// gravou: a mais nova da sessão nascida entre `since_ms` (o começo do
    /// turno) e `until_ms` (o fim dele, com folga). Linha mais nova que isso é
    /// do turno seguinte e não é tocada; linha que já tem as contagens de um
    /// turno de `seq` maior também não. Chamar de novo troca os números (o
    /// custo chega depois).
    pub fn set_last_turn_counts(
        &self,
        session_id: SessionId,
        counts: &crate::agent::turn::TurnCounts,
        since_ms: i64,
        until_ms: i64,
    ) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "INSERT OR REPLACE INTO notification_turn
                 (notification_id, seq, files, insertions, deletions, duration_ms, cost_usd)
             SELECT id, ?3, ?4, ?5, ?6, ?7, ?8 FROM (
                 SELECT id FROM notification
                 WHERE session_id = ?1 AND kind IN ('agent_finished', 'agent_failed')
                   AND at_ms >= ?2 AND at_ms <= ?9
                 ORDER BY at_ms DESC, id DESC LIMIT 1)
             WHERE NOT EXISTS (
                 SELECT 1 FROM notification_turn
                 WHERE notification_id = id AND seq > ?3)",
            params![
                session_id.to_string(),
                since_ms,
                counts.seq as i64,
                counts.files,
                counts.insertions,
                counts.deletions,
                counts.duration_ms as i64,
                counts.cost_usd,
                until_ms,
            ],
        )?)
    }

    /// Mais nova primeiro; até 500, dos últimos 7 dias. Linha que não se lê
    /// (valor de enum desconhecido) fica de fora em vez de derrubar a lista.
    pub fn list_notifications(
        &self,
        now_ms: i64,
    ) -> Result<Vec<crate::notifications::NotificationEntry>, StoreError> {
        use crate::notifications::{
            parse_window, NotificationCategory, NotificationEntry, NotificationKind, UsageInfo,
            MAX_ENTRIES, RETENTION_MS,
        };
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, session_id, session_title, agent, kind, category, approval_id,
                    pending, decision, risk, command, detail, usage_window, usage_pct,
                    usage_resets_at, read
             FROM notification WHERE at_ms >= ?1
             ORDER BY at_ms DESC, id DESC LIMIT ?2",
        )?;
        type Row = (
            i64,
            i64,
            String,
            String,
            Option<String>,
            String,
            String,
            Option<i64>,
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<f64>,
            Option<i64>,
            bool,
        );
        let rows = stmt
            .query_map(params![now_ms - RETENTION_MS, MAX_ENTRIES], |r| {
                Ok::<Row, rusqlite::Error>((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut turns: std::collections::HashMap<i64, crate::agent::turn::TurnCounts> = conn
            .prepare(
                "SELECT notification_id, seq, files, insertions, deletions, duration_ms, cost_usd
                 FROM notification_turn",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    crate::agent::turn::TurnCounts {
                        seq: r.get::<_, i64>(1)? as u64,
                        files: r.get(2)?,
                        insertions: r.get(3)?,
                        deletions: r.get(4)?,
                        duration_ms: r.get::<_, i64>(5)? as u64,
                        cost_usd: r.get(6)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut remotes: std::collections::HashMap<i64, crate::notifications::RemoteInfo> = conn
            .prepare("SELECT notification_id, host_id, event, tool_name FROM notification_remote")?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    crate::notifications::RemoteInfo {
                        host_id: r.get(1)?,
                        event: r.get(2)?,
                        tool_name: r.get(3)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        let out = rows
            .into_iter()
            .filter_map(|row| {
                let (
                    id,
                    at_ms,
                    session_id,
                    session_title,
                    agent,
                    kind,
                    category,
                    approval_id,
                    pending,
                    decision,
                    risk,
                    command,
                    detail,
                    usage_window,
                    usage_pct,
                    usage_resets_at,
                    read,
                ) = row;
                let usage = match (usage_window.as_deref().and_then(parse_window), usage_pct) {
                    (Some(window), Some(pct)) => Some(UsageInfo {
                        window,
                        pct,
                        resets_at: usage_resets_at.map(|r| r as u64),
                    }),
                    _ => None,
                };
                Some(NotificationEntry {
                    id: id as u64,
                    at_ms,
                    session_id: SessionId::parse_str(&session_id).ok()?,
                    session_title,
                    agent,
                    kind: NotificationKind::parse(&kind)?,
                    category: NotificationCategory::parse(&category)?,
                    approval_id: approval_id.map(|a| a as u64),
                    pending,
                    decision: decision.as_deref().and_then(enum_parse),
                    risk: risk.as_deref().and_then(enum_parse),
                    command,
                    detail,
                    usage,
                    turn: turns.remove(&id),
                    remote: remotes.remove(&id),
                    read,
                })
            })
            .collect();
        Ok(out)
    }

    /// `ids` = essas; `None` = todas. Devolve quantas mudaram.
    pub fn mark_notifications_read(&self, ids: Option<&[u64]>) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        match ids {
            None => Ok(conn.execute("UPDATE notification SET read = 1 WHERE read = 0", [])?),
            Some(ids) => {
                let mut stmt =
                    conn.prepare("UPDATE notification SET read = 1 WHERE id = ?1 AND read = 0")?;
                let mut changed = 0;
                for id in ids {
                    changed += stmt.execute(params![*id as i64])?;
                }
                Ok(changed)
            }
        }
    }

    /// O pedido `approval_id` foi decidido: a MESMA entrada sai de pendente.
    /// Só a pendente — o contador de pedidos recomeça a cada processo, então o
    /// mesmo `approval_id` existe em entradas antigas já resolvidas.
    pub fn resolve_notification_approval(
        &self,
        approval_id: u64,
        decision: crate::approvals::Decision,
    ) -> Result<usize, StoreError> {
        let decision = enum_text(decision)?;
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification
             SET pending = 0, decision = ?2, category = 'done', read = 1
             WHERE kind = 'approval' AND pending = 1 AND approval_id = ?1",
            params![approval_id as i64, decision],
        )?)
    }

    /// O prompt nativo do Claude da linha deduzida `inferred_id` (id em
    /// `approval_history`) foi aprovado: a entrada `native_approval` dela sai
    /// de pendente. Pega também a já fechada como negada — é o conserto da
    /// dedução, o mesmo de [`Store::resolve_inferred_by_call_key`].
    pub fn approve_native_notification(&self, inferred_id: i64) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification
             SET pending = 0, decision = 'approved', category = 'done', read = 1
             WHERE kind = 'native_approval' AND approval_id = ?1
               AND (pending = 1 OR decision = 'denied')",
            params![inferred_id],
        )?)
    }

    /// Fecha a entrada `native_approval` sem veredito (`decision` nulo): o
    /// pedido do plugin, que não tem sinal de aprovação nem de negativa.
    /// A espera remota da sessão saiu: as linhas `remote_agent` pendentes
    /// dela deixam de estar, sem decisão.
    pub fn settle_remote_waits(&self, session_id: SessionId) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification SET pending = 0
             WHERE session_id = ?1 AND kind = 'remote_agent' AND pending = 1",
            params![session_id.to_string()],
        )?)
    }

    /// Reabre a última linha `remote_agent` da sessão se ela é a espera
    /// `event`/`tool_name`/`detail` e estava aberta quando o app fechou:
    /// pendente, ou largada no arranque (`category = 'done'`; a que o agente
    /// deixou fica `request`). O `detail` (o resumo) entra porque o fio não
    /// traz id nem carimbo da espera: uma pergunta nova com o app fechado só
    /// se separa da velha por ele. Compara a forma redigida, a que o banco
    /// guarda. Devolve quantas reabriu (0 ou 1).
    pub fn reopen_remote_wait(
        &self,
        session_id: SessionId,
        event: &str,
        tool_name: Option<&str>,
        detail: Option<&str>,
    ) -> Result<usize, StoreError> {
        let tool_name = tool_name.map(|t| redact(t).into_owned());
        let detail = detail.map(|d| redact(d).into_owned());
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification SET pending = 1, category = 'request'
             WHERE id = (
                 SELECT id FROM notification
                 WHERE session_id = ?1 AND kind = 'remote_agent'
                 ORDER BY at_ms DESC, id DESC LIMIT 1)
               AND (pending = 1 OR category = 'done')
               AND detail IS ?4
               AND EXISTS (
                 SELECT 1 FROM notification_remote r
                 WHERE r.notification_id = notification.id
                   AND r.event = ?2 AND r.tool_name IS ?3)",
            params![session_id.to_string(), event, tool_name, detail],
        )?)
    }

    pub fn settle_native_notification(&self, inferred_id: i64) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification
             SET pending = 0, category = 'done', read = 1
             WHERE kind = 'native_approval' AND approval_id = ?1 AND pending = 1",
            params![inferred_id],
        )?)
    }

    /// O turno seguiu sem rodar a chamada (ou a sessão acabou): toda entrada
    /// `native_approval` pendente da sessão vira negada, como as linhas
    /// deduzidas de [`Store::deny_pending_inferred_for_session`].
    pub fn deny_native_notifications_for_session(
        &self,
        session_id: SessionId,
    ) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification
             SET pending = 0, decision = 'denied', category = 'done', read = 1
             WHERE kind = 'native_approval' AND pending = 1 AND session_id = ?1",
            params![session_id.to_string()],
        )?)
    }

    /// O settle corrigiu o resumo do turno: troca o `detail` da ÚLTIMA entrada
    /// `agent_finished` da sessão, se ela não for mais velha que `since_ms`.
    /// Devolve quantas mudaram (0 ou 1). Mascara aqui, como na inserção.
    pub fn update_last_finished_detail(
        &self,
        session_id: SessionId,
        detail: &str,
        since_ms: i64,
    ) -> Result<usize, StoreError> {
        let detail = redact(detail).into_owned();
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification SET detail = ?2
             WHERE at_ms >= ?3 AND id = (
                 SELECT id FROM notification
                 WHERE session_id = ?1 AND kind = 'agent_finished'
                 ORDER BY at_ms DESC, id DESC LIMIT 1)",
            params![session_id.to_string(), detail, since_ms],
        )?)
    }

    /// Ao subir: pedido que o banco tem como pendente é de um processo que
    /// morreu — os pedidos vivem só em memória. Sem decisão, e sem `request`,
    /// que é a categoria de quem ainda espera.
    pub fn abandon_pending_notifications(&self) -> Result<usize, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.execute(
            "UPDATE notification SET pending = 0, decision = NULL, category = 'done'
             WHERE pending = 1",
            [],
        )?)
    }

    /// Testes: a gravação da chave de configuração `key` passa a falhar (o
    /// resto do banco segue gravando).
    #[cfg(test)]
    pub(crate) fn fail_setting_writes_for_test(&self, key: &str) {
        let key = key.replace('\'', "''");
        self.conn
            .lock()
            .execute_batch(&format!(
                "CREATE TRIGGER fail_setting_insert BEFORE INSERT ON settings
                     WHEN NEW.key = '{key}' BEGIN SELECT RAISE(ABORT, 'teste'); END;
                 CREATE TRIGGER fail_setting_update BEFORE UPDATE ON settings
                     WHEN NEW.key = '{key}' BEGIN SELECT RAISE(ABORT, 'teste'); END;"
            ))
            .unwrap();
    }

    /// Grava um grafo ilegível, para o teste do banco que falha na leitura.
    #[cfg(test)]
    pub(crate) fn corrupt_orbit_graph_for_test(&self, id: &str) {
        self.conn
            .lock()
            .execute(
                "INSERT INTO orbit_graph
                     (id, name, dir, body_json, updated_at_ms, imported_hash, consented)
                 VALUES (?1, 'x', '/', '{', 0, NULL, 1)",
                params![id],
            )
            .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn count_notification_turns(&self) -> Result<i64, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.query_row("SELECT COUNT(*) FROM notification_turn", [], |r| r.get(0))?)
    }

    #[cfg(test)]
    pub(crate) fn count_notifications(&self) -> Result<i64, StoreError> {
        let conn = self.conn.lock();
        Ok(conn.query_row("SELECT COUNT(*) FROM notification", [], |r| r.get(0))?)
    }
}

/// Valor de enum serde de string (`"approved_always"`, `"red"`) como texto.
fn enum_text<T: serde::Serialize>(value: T) -> Result<String, StoreError> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Ok(other.to_string()),
    }
}

fn enum_parse<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(raw.to_string())).ok()
}

pub struct ApprovalHistoryEntry {
    pub session_id: String,
    pub command: String,
    pub cwd: Option<String>,
    pub risk: String,
    pub decision: String,
    pub requested_at_ms: u64,
    pub resolved_at_ms: u64,
}

struct RawSession {
    id: String,
    kind: String,
    title: String,
    repo_root: Option<String>,
    worktree: Option<String>,
    status: String,
    created_at: String,
    cwd: Option<String>,
    agent_conversation_id: Option<String>,
    agent_conversation_cwd: Option<String>,
    profile: Option<String>,
    login_for: Option<String>,
    profile_mode: Option<String>,
    follows_cd: bool,
    profile_born_in: Option<String>,
}

/// O modo de uma linha sem `profile_mode` (gravada antes do degrau 17, ou
/// ilegível): Automático, salvo a aba de login, que sempre nasceu fixa no
/// perfil dela — em Automático, a pasta de login não casaria com perfil
/// nenhum e a aba restaurada perderia a conta.
fn legacy_profile_mode(
    profile: Option<&crate::account_profile::ProfileRef>,
    login_for: Option<&str>,
) -> crate::session::ProfileMode {
    match (profile, login_for) {
        (Some(p), Some(_)) => crate::session::ProfileMode::Manual {
            id: Some(p.id.clone()),
        },
        _ => crate::session::ProfileMode::Auto,
    }
}

impl RawSession {
    fn into_session(self) -> Result<Session, StoreError> {
        let kind: SessionKind = serde_json::from_str(&self.kind)?;
        let status: SessionStatus = serde_json::from_str(&self.status)?;
        let worktree: Option<Worktree> = match self.worktree {
            Some(w) => Some(serde_json::from_str(&w)?),
            None => None,
        };
        let created_at: DateTime<Utc> =
            DateTime::parse_from_rfc3339(&self.created_at)?.with_timezone(&Utc);
        let agent_conversation_id = self
            .agent_conversation_id
            .filter(|id| crate::agent::conversation::is_plausible(id));
        // Sem id, a pasta não tem de quem ser.
        let conversation_cwd = agent_conversation_id
            .as_ref()
            .and(self.agent_conversation_cwd)
            .map(PathBuf::from);
        // Marca que não lê (banco editado, formato futuro) some, não
        // derruba a sessão. O mesmo vale para o modo.
        let profile: Option<crate::account_profile::ProfileRef> =
            self.profile.and_then(|p| serde_json::from_str(&p).ok());

        Ok(Session {
            id: SessionId::parse_str(&self.id)?,
            kind,
            title: self.title,
            repo_root: self.repo_root.map(PathBuf::from),
            worktree,
            status,
            observed: None,
            remote_agent: None,
            remote_install: None,
            agent_model: None,
            status_note: None,
            subagents_working: false,
            attention: false,
            created_at,
            cwd: self.cwd.map(PathBuf::from),
            connection: crate::session::ConnectionState::default(),
            connection_failure: None,
            agent_conversation_id,
            // In-memory como `attention`: o restore não sabe se a sessão
            // morta veio do gate nem se chegou a trabalhar — afirmar
            // qualquer um dos dois aqui seria palpite, não fato.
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
            agent_conversation_cwd: conversation_cwd,
            profile: profile.clone(),
            profile_mode: self
                .profile_mode
                .and_then(|m| serde_json::from_str(&m).ok())
                .unwrap_or_else(|| {
                    legacy_profile_mode(profile.as_ref(), self.login_for.as_deref())
                }),
            login_for: self.login_for,
            profile_hint: None,
            agent_profile_hint: None,
            agent_cwd: None,
            agent_runs_in: None,
            follows_cd: self.follows_cd,
            profile_born_in: self.profile_born_in,
            owner: Default::default(),
        })
    }
}

struct RawHost {
    id: String,
    alias: String,
    hostname: String,
    port: Option<i64>,
    username: Option<String>,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
    group_id: Option<String>,
    color: Option<String>,
    notes: Option<String>,
    position: i64,
    created_at: String,
    last_connected_at: Option<String>,
    tunnels: Option<String>,
    auth_method: String,
    agent_key: Option<String>,
    integration_enabled: bool,
}

impl RawHost {
    fn into_host(self) -> Result<Host, StoreError> {
        Ok(Host {
            tunnels: match self.tunnels.as_deref() {
                Some(j) => serde_json::from_str(j)?,
                None => Vec::new(),
            },
            id: self.id,
            alias: self.alias,
            hostname: self.hostname,
            port: self.port.map(|p| p as u16),
            username: self.username,
            identity_file: self.identity_file,
            proxy_jump: self.proxy_jump,
            group_id: self.group_id,
            color: self.color,
            notes: self.notes,
            position: self.position,
            // Valor desconhecido (banco de uma versão mais nova) cai em `auto`:
            // melhor um Host que ainda conecta como antes do que sumir da lista.
            auth_method: serde_json::from_value(serde_json::Value::String(self.auth_method))
                .unwrap_or_default(),
            agent_key: match self.agent_key.as_deref() {
                Some(j) => serde_json::from_str(j).ok(),
                None => None,
            },
            integration_enabled: self.integration_enabled,
            created_at: DateTime::parse_from_rfc3339(&self.created_at)?.with_timezone(&Utc),
            last_connected_at: match self.last_connected_at {
                Some(s) => Some(DateTime::parse_from_rfc3339(&s)?.with_timezone(&Utc)),
                None => None,
            },
        })
    }
}

struct RawHostGroup {
    id: String,
    name: String,
    color: Option<String>,
    notes: Option<String>,
    position: i64,
    created_at: String,
}

impl RawHostGroup {
    fn into_group(self) -> Result<HostGroup, StoreError> {
        Ok(HostGroup {
            id: self.id,
            name: self.name,
            color: self.color,
            notes: self.notes,
            position: self.position,
            created_at: DateTime::parse_from_rfc3339(&self.created_at)?.with_timezone(&Utc),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::AgentRunnerKind;

    /// D6 (gate da fatia 2): o banco de memória não conta como lido, e a
    /// sessão que não foi gravada fica marcada fora do banco até o daemon
    /// não a ter mais.
    #[test]
    fn the_unsaved_marker_lives_beside_the_disk_database() {
        assert!(!Store::open_in_memory().unwrap().is_on_disk());
        let memory = Store::open_in_memory().unwrap();
        memory.note_unsaved(uuid::Uuid::new_v4());
        assert_eq!(memory.unsaved(), Some(Default::default()));

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();
        assert!(store.is_on_disk());
        assert_eq!(store.unsaved(), Some(Default::default()));
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        store.note_unsaved(a);
        store.note_unsaved(b);
        assert_eq!(
            store.unsaved(),
            Some(std::collections::HashSet::from([a, b]))
        );
        store.keep_unsaved(&std::collections::HashSet::from([b]));
        assert_eq!(store.unsaved(), Some(std::collections::HashSet::from([b])));
        store.keep_unsaved(&Default::default());
        assert!(!dir.path().join("daemon-unsaved").exists());
    }

    fn sample(title: &str) -> Session {
        Session {
            id: SessionId::new_v4(),
            kind: SessionKind::Shell,
            title: title.to_string(),
            repo_root: Some(PathBuf::from("/repo")),
            worktree: None,
            status: SessionStatus::Running,
            attention: false,
            created_at: Utc::now(),
            cwd: Some(PathBuf::from("/repo/sub")),
            connection: crate::session::ConnectionState::default(),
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

    #[test]
    fn round_trips_a_session() {
        let store = Store::open_in_memory().unwrap();
        let s = sample("zsh");
        store.upsert_session(&s).unwrap();

        let loaded = store.load_sessions().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, s.id);
        assert_eq!(loaded[0].title, "zsh");
        assert!(matches!(loaded[0].status, SessionStatus::Running));
        assert_eq!(loaded[0].repo_root, Some(PathBuf::from("/repo")));
    }

    /// Perfis: a marca do perfil e a da aba de login voltam com a sessão.
    #[test]
    fn session_profile_and_login_for_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("zsh");
        s.profile = Some(crate::account_profile::ProfileRef {
            id: "acme".into(),
            name: "Acme".into(),
            color: crate::account_profile::ProfileColor::Violet,
        });
        s.login_for = Some("gh".into());
        store.upsert_session(&s).unwrap();
        let loaded = store.load_sessions().unwrap();
        assert_eq!(loaded[0].profile, s.profile);
        assert_eq!(loaded[0].login_for.as_deref(), Some("gh"));
    }

    /// Banco na 15 ganha as colunas do degrau 16 e chega à versão nova.
    #[test]
    fn step_16_adds_the_profile_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(
                "ALTER TABLE sessions DROP COLUMN profile;
                 ALTER TABLE sessions DROP COLUMN login_for;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 15).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(store.degraded().is_none());
        let mut s = sample("zsh");
        s.login_for = Some("claude".into());
        store.upsert_session(&s).unwrap();
        assert_eq!(
            store.load_sessions().unwrap()[0].login_for.as_deref(),
            Some("claude")
        );
    }

    /// O modo de perfil volta com a sessão, nos três formatos.
    #[test]
    fn session_profile_mode_round_trip() {
        use crate::session::ProfileMode;
        let store = Store::open_in_memory().unwrap();
        for mode in [
            ProfileMode::Auto,
            ProfileMode::Manual {
                id: Some("acme".into()),
            },
            ProfileMode::Manual { id: None },
        ] {
            let mut s = sample("zsh");
            s.profile_mode = mode.clone();
            store.upsert_session(&s).unwrap();
            let loaded = store.load_sessions().unwrap();
            let got = loaded.iter().find(|l| l.id == s.id).unwrap();
            assert_eq!(got.profile_mode, mode);
        }
        // Trocar o modo regrava a linha.
        let mut s = sample("zsh");
        store.upsert_session(&s).unwrap();
        s.profile_mode = ProfileMode::Manual { id: None };
        store.upsert_session(&s).unwrap();
        let loaded = store.load_sessions().unwrap();
        assert_eq!(
            loaded.iter().find(|l| l.id == s.id).unwrap().profile_mode,
            ProfileMode::Manual { id: None }
        );
        // O gancho e o perfil de nascimento voltam do banco.
        s.follows_cd = true;
        s.profile_born_in = Some("acme".into());
        store.upsert_session(&s).unwrap();
        let back = store.load_sessions().unwrap();
        let got = back.iter().find(|l| l.id == s.id).unwrap();
        assert!(got.follows_cd);
        assert_eq!(got.profile_born_in.as_deref(), Some("acme"));
    }

    /// Banco na 16 ganha `profile_mode` no degrau 17. As linhas que já
    /// existiam voltam Automáticas, salvo a aba de login, que era fixa.
    #[test]
    fn step_17_adds_the_profile_mode_column() {
        use crate::session::ProfileMode;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let (plain, login) = (sample("zsh"), sample("acme · gh"));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(
                "ALTER TABLE sessions DROP COLUMN profile_mode;
                 ALTER TABLE sessions DROP COLUMN follows_cd;
                 ALTER TABLE sessions DROP COLUMN profile_born_in;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 16).unwrap();
            let profile = r#"{"id":"acme","name":"Acme","color":"violet"}"#;
            for (s, login_for) in [(&plain, None), (&login, Some("gh"))] {
                conn.execute(
                    "INSERT INTO sessions (id, kind, title, status, created_at, profile, login_for)
                     VALUES (?1, '{\"type\":\"shell\"}', ?2, '{\"state\":\"running\"}', ?3, ?4, ?5)",
                    params![s.id.to_string(), s.title, s.created_at.to_rfc3339(), profile, login_for],
                )
                .unwrap();
            }
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(store.degraded().is_none());
        assert!(column_exists(&store, "sessions", "profile_mode"));
        assert!(column_exists(&store, "sessions", "follows_cd"));
        assert!(column_exists(&store, "sessions", "profile_born_in"));
        assert!(store
            .load_sessions()
            .unwrap()
            .iter()
            .all(|s| !s.follows_cd && s.profile_born_in.is_none()));
        let loaded = store.load_sessions().unwrap();
        let mode = |id| {
            loaded
                .iter()
                .find(|s| s.id == id)
                .unwrap()
                .profile_mode
                .clone()
        };
        assert_eq!(mode(plain.id), ProfileMode::Auto);
        assert_eq!(
            mode(login.id),
            ProfileMode::Manual {
                id: Some("acme".into())
            }
        );
        // Modo ilegível (banco editado à mão) vale o de antes do degrau.
        store
            .conn
            .lock()
            .execute(
                "UPDATE sessions SET profile_mode = '{\"mode\":\"x\"}' WHERE id = ?1",
                params![plain.id.to_string()],
            )
            .unwrap();
        let loaded = store.load_sessions().unwrap();
        assert_eq!(
            loaded
                .iter()
                .find(|s| s.id == plain.id)
                .unwrap()
                .profile_mode,
            ProfileMode::Auto
        );
    }

    /// Perfis voltam na ordem de criação (desempate da resolução), e
    /// atualizar não muda essa ordem.
    #[test]
    fn account_profiles_keep_creation_order() {
        use crate::account_profile::{AccountProfile, GitAccess, ProfileColor};
        let store = Store::open_in_memory().unwrap();
        let p = |id: &str| AccountProfile {
            id: id.into(),
            name: id.into(),
            color: ProfileColor::Cyan,
            folders: vec![format!("~/{id}/*")],
            git_access: GitAccess::Ssh,
            git_name: Some("Dev".into()),
            git_email: None,
            vars: vec![("GH_TOKEN".into(), "fixture-value".into())],
        };
        store.upsert_account_profile(&p("b"), 1).unwrap();
        store.upsert_account_profile(&p("a"), 2).unwrap();
        let mut edited = p("b");
        edited.name = "B".into();
        store.upsert_account_profile(&edited, 3).unwrap();
        let loaded = store.load_account_profiles().unwrap();
        assert_eq!(loaded, vec![edited, p("a")]);
        store.remove_account_profile("b").unwrap();
        assert_eq!(store.load_account_profiles().unwrap(), vec![p("a")]);
        // Id adulterado no banco não é lido (S5 do gate).
        store.upsert_account_profile(&p("../.."), 4).unwrap();
        assert_eq!(store.load_account_profiles().unwrap(), vec![p("a")]);
    }

    /// R2 bloco 6 (decisão 14): a sessão de host vai ao banco só com o tipo,
    /// o host e o id (o do daemon de lá) — sem socket, pid nem `meta` — e
    /// volta igual. O título (nome de outra máquina) vai redigido.
    #[test]
    fn a_host_session_row_holds_only_kind_host_and_id() {
        let store = Store::open_in_memory().unwrap();
        let sk = format!("sk-{}", "FAKE0".repeat(5));
        let mut s = sample(&format!("build {sk}"));
        s.kind = SessionKind::Remote {
            host_id: "h1".into(),
        };
        s.repo_root = None;
        s.cwd = None;
        store.upsert_session(&s).unwrap();

        type Row = (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let (kind, title, repo_root, worktree, cwd): Row = store
            .conn
            .lock()
            .query_row(
                "SELECT kind, title, repo_root, worktree, cwd FROM sessions WHERE id = ?1",
                params![s.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(kind, r#"{"type":"remote","host_id":"h1"}"#);
        assert_eq!(title, "build [REDACTED]");
        assert_eq!((repo_root, worktree, cwd), (None, None, None));

        let loaded = store.load_sessions().unwrap();
        assert!(matches!(
            &loaded[0].kind,
            SessionKind::Remote { host_id } if host_id == "h1"
        ));
        assert_eq!(loaded[0].id, s.id);
    }

    /// O título vem do terminal (OSC 0/2) e vai para o disco redigido.
    #[test]
    fn session_title_is_redacted_on_write() {
        let store = Store::open_in_memory().unwrap();
        let sk = format!("sk-{}", "FAKE0".repeat(5));
        store
            .upsert_session(&sample(&format!("OPENAI={sk} ./run")))
            .unwrap();
        let title = &store.load_sessions().unwrap()[0].title;
        assert_eq!(title, "OPENAI=[REDACTED] ./run");
    }

    #[test]
    fn conversation_id_survives_the_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("agente");
        s.agent_conversation_id = Some("5f2a1c40-0000-4000-8000-00000000abcd".into());
        store.upsert_session(&s).unwrap();

        assert_eq!(
            store.load_sessions().unwrap()[0].agent_conversation_id,
            s.agent_conversation_id
        );
    }

    /// A pasta da conversa anda em par com o id: sobrevive ao reload, um upsert
    /// sem id não a apaga, e um id novo sem pasta não herda a da anterior.
    #[test]
    fn conversation_cwd_travels_with_its_conversation_id() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("shell");
        s.agent_conversation_id = Some("aaaaaaaa-0000-4000-8000-000000000001".into());
        s.agent_conversation_cwd = Some(PathBuf::from("/home/u/repo"));
        store.upsert_session(&s).unwrap();
        let cwd = |store: &Store| {
            store.load_sessions().unwrap()[0]
                .agent_conversation_cwd
                .clone()
        };
        assert_eq!(cwd(&store), Some(PathBuf::from("/home/u/repo")));

        s.agent_conversation_id = None;
        s.agent_conversation_cwd = None;
        store.upsert_session(&s).unwrap();
        assert_eq!(cwd(&store), Some(PathBuf::from("/home/u/repo")));

        s.agent_conversation_id = Some("bbbbbbbb-0000-4000-8000-000000000002".into());
        store.upsert_session(&s).unwrap();
        assert_eq!(cwd(&store), None);
    }

    /// O upsert corre a cada troca de status. Um `Session` sem o id em memória
    /// não pode apagar o que o hook já gravou — seria perder a conversa entre
    /// dois eventos e o convite sumir sem motivo.
    #[test]
    fn a_status_upsert_never_erases_the_stored_conversation_id() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("agente");
        s.agent_conversation_id = Some("5f2a1c40-0000-4000-8000-00000000abcd".into());
        store.upsert_session(&s).unwrap();

        s.agent_conversation_id = None;
        s.status = SessionStatus::Exited { code: 0 };
        store.upsert_session(&s).unwrap();

        assert_eq!(
            store.load_sessions().unwrap()[0]
                .agent_conversation_id
                .as_deref(),
            Some("5f2a1c40-0000-4000-8000-00000000abcd")
        );
    }

    /// Id implausível gravado por qualquer motivo (banco editado à mão, versão
    /// futura) não volta como id: ele viraria argumento de `claude --resume`.
    #[test]
    fn an_implausible_stored_id_is_dropped_on_load() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("agente");
        s.agent_conversation_id = Some("--dangerously-skip-permissions".into());
        store.upsert_session(&s).unwrap();

        assert_eq!(
            store.load_sessions().unwrap()[0].agent_conversation_id,
            None
        );
    }

    fn sample_host(alias: &str) -> Host {
        Host {
            integration_enabled: true,
            id: uuid::Uuid::new_v4().to_string(),
            alias: alias.to_string(),
            hostname: format!("{alias}.example.com"),
            port: Some(22),
            username: Some("deploy".into()),
            identity_file: None,
            proxy_jump: None,
            group_id: None,
            color: None,
            notes: None,
            position: 0,
            tunnels: Vec::new(),
            auth_method: crate::ssh::AuthMethod::Auto,
            agent_key: None,
            created_at: Utc::now(),
            last_connected_at: None,
        }
    }

    #[test]
    fn metodo_e_chave_do_agente_sobrevivem_ao_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let mut h = sample_host("vps");
        h.auth_method = crate::ssh::AuthMethod::Agent;
        h.agent_key = Some(crate::ssh::AgentKey {
            public_key:
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeFakeFakeFakeFakeFakeFakeFakeFakeFakeFake"
                    .into(),
            name: "Chave de teste".into(),
            fingerprint: "SHA256:fake".into(),
        });
        store.upsert_host(&h).unwrap();
        let loaded = &store.load_hosts().unwrap()[0];
        assert_eq!(loaded.auth_method, crate::ssh::AuthMethod::Agent);
        assert_eq!(loaded.agent_key, h.agent_key);

        h.auth_method = crate::ssh::AuthMethod::Password;
        h.agent_key = None;
        store.upsert_host(&h).unwrap();
        let loaded = &store.load_hosts().unwrap()[0];
        assert_eq!(loaded.auth_method, crate::ssh::AuthMethod::Password);
        assert_eq!(loaded.agent_key, None, "trocar de método apaga a chave");
    }

    #[test]
    fn login_concluido_da_sessao_e_gravado_e_lido() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("ssh vps");
        s.kind = SessionKind::Ssh {
            host_id: "h".into(),
        };
        store.upsert_session(&s).unwrap();
        assert!(!store.ssh_logged_in(s.id).unwrap());
        store.mark_ssh_logged_in(s.id).unwrap();
        assert!(store.ssh_logged_in(s.id).unwrap());
        store.upsert_session(&s).unwrap();
        assert!(
            store.ssh_logged_in(s.id).unwrap(),
            "upsert de status não apaga o login concluído"
        );
        assert!(!store.ssh_logged_in(SessionId::new_v4()).unwrap());
    }

    /// O estado do shell que não cabe no anel do daemon: gravado no spawn e a
    /// cada troca de modo, lido no religar.
    #[test]
    fn a_memoria_do_shell_e_gravada_e_lida() {
        let store = Store::open_in_memory().unwrap();
        let s = sample("zsh");
        store.upsert_session(&s).unwrap();
        assert_eq!(
            store.shell_memory(s.id).unwrap(),
            crate::pty::ShellMemory::default(),
            "sessão de antes da tabela: nada guardado"
        );

        assert!(store.set_shell_spawned(s.id, true).unwrap());
        assert!(store.set_shell_prompt_mode(s.id, true).unwrap());
        store.upsert_session(&s).unwrap();
        assert_eq!(
            store.shell_memory(s.id).unwrap(),
            crate::pty::ShellMemory {
                hook_expected: Some(true),
                prompt_mode: Some(true),
            },
            "upsert de status não apaga a memória do shell"
        );

        assert!(store.set_shell_spawned(s.id, false).unwrap());
        assert_eq!(
            store.shell_memory(s.id).unwrap(),
            crate::pty::ShellMemory {
                hook_expected: Some(false),
                prompt_mode: None,
            },
            "shell novo no mesmo id: o modo prompt do anterior não vale"
        );
    }

    /// Sem linha em `sessions` nada é gravado (sessão que nunca foi ao banco,
    /// ou `633;P` que chegou depois do descarte), e o descarte leva a memória.
    #[test]
    fn a_memoria_do_shell_so_existe_com_a_sessao() {
        let store = Store::open_in_memory().unwrap();
        let fora = SessionId::new_v4();
        assert!(!store.set_shell_spawned(fora, true).unwrap());
        assert!(!store.set_shell_prompt_mode(fora, true).unwrap());
        assert_eq!(
            store.shell_memory(fora).unwrap(),
            crate::pty::ShellMemory::default()
        );

        let s = sample("zsh");
        store.upsert_session(&s).unwrap();
        assert!(
            store.set_shell_prompt_mode(s.id, false).unwrap(),
            "sem o registro do spawn, o modo cria a linha"
        );
        assert_eq!(
            store.shell_memory(s.id).unwrap(),
            crate::pty::ShellMemory {
                hook_expected: None,
                prompt_mode: Some(false),
            }
        );
        store.remove_session(s.id).unwrap();
        assert_eq!(
            store.shell_memory(s.id).unwrap(),
            crate::pty::ShellMemory::default()
        );
    }

    #[test]
    fn tuneis_do_host_sobrevivem_ao_round_trip() {
        use crate::ssh::tunnel::{Tunnel, TunnelKind};
        let store = Store::open_in_memory().unwrap();
        let mut h = sample_host("db-01");
        h.tunnels = vec![Tunnel {
            kind: TunnelKind::Local,
            listen_port: 5432,
            listen_host: None,
            target_host: Some("localhost".into()),
            target_port: Some(5432),
        }];
        store.upsert_host(&h).unwrap();
        assert_eq!(store.load_hosts().unwrap()[0].tunnels, h.tunnels);
    }

    #[test]
    fn host_de_antes_da_coluna_carrega_sem_tunel() {
        let store = Store::open_in_memory().unwrap();
        {
            let conn = store.conn.lock();
            conn.execute(
                "INSERT INTO host (id, alias, hostname, position, created_at)
                 VALUES ('x', 'legado', 'legado.host', 0, ?1)",
                params![Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        let loaded = store.load_hosts().unwrap();
        assert!(
            loaded[0].tunnels.is_empty(),
            "host gravado antes da coluna existir tem tunnels NULL: \
             carregar tem que dar lista vazia, nunca erro de JSON — \
             senão o gestor inteiro para de listar host no primeiro boot pós-update"
        );
    }

    fn sample_session_tunnel(session_id: SessionId, port: u16) -> SessionTunnel {
        SessionTunnel {
            id: Uuid::new_v4().to_string(),
            session_id,
            tunnel: Tunnel {
                kind: crate::ssh::tunnel::TunnelKind::Local,
                listen_port: port,
                listen_host: None,
                target_host: Some("localhost".into()),
                target_port: Some(5432),
            },
            state: TunnelState::Live,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn tunel_de_sessao_sobrevive_a_fechar_o_app() {
        let store = Store::open_in_memory().unwrap();
        let sid = Uuid::new_v4();
        let t = sample_session_tunnel(sid, 5432);
        store.add_session_tunnel(&t).unwrap();

        let loaded = store.load_session_tunnels(sid).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].tunnel, t.tunnel);
        assert_eq!(
            loaded[0].state,
            TunnelState::Opening,
            "estado não se persiste: ele é derivado da realidade. Voltar Live do \
             disco seria alegar que o túnel está de pé antes de alguém ter tentado \
             abrir — é a mentira silenciosa que a tech-spec §4 proíbe"
        );
    }

    #[test]
    fn tunel_de_sessao_e_privado_da_sua_sessao() {
        let store = Store::open_in_memory().unwrap();
        let minha = Uuid::new_v4();
        let outra = Uuid::new_v4();
        store
            .add_session_tunnel(&sample_session_tunnel(minha, 5432))
            .unwrap();
        store
            .add_session_tunnel(&sample_session_tunnel(outra, 6432))
            .unwrap();

        assert_eq!(store.load_session_tunnels(minha).unwrap().len(), 1);
        assert_eq!(
            store.load_session_tunnels(minha).unwrap()[0]
                .tunnel
                .listen_port,
            5432
        );
    }

    #[test]
    fn fechar_a_sessao_leva_os_tuneis_dela_e_so_os_dela() {
        let store = Store::open_in_memory().unwrap();
        let morta = Uuid::new_v4();
        let viva = Uuid::new_v4();
        store
            .add_session_tunnel(&sample_session_tunnel(morta, 5432))
            .unwrap();
        store
            .add_session_tunnel(&sample_session_tunnel(viva, 6432))
            .unwrap();

        store.remove_session_tunnels(morta).unwrap();

        assert!(store.load_session_tunnels(morta).unwrap().is_empty());
        assert_eq!(
            store.load_session_tunnels(viva).unwrap().len(),
            1,
            "o túnel pertence à SSH Session: matar uma não pode levar o da outra"
        );
    }

    #[test]
    fn round_trips_a_host() {
        let store = Store::open_in_memory().unwrap();
        let h = sample_host("web-01");
        store.upsert_host(&h).unwrap();
        let loaded = store.load_hosts().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].alias, "web-01");
        assert_eq!(loaded[0].port, Some(22));
        assert_eq!(loaded[0].username.as_deref(), Some("deploy"));
    }

    #[test]
    fn upsert_host_updates_in_place_then_remove_deletes() {
        let store = Store::open_in_memory().unwrap();
        let mut h = sample_host("db-01");
        store.upsert_host(&h).unwrap();
        h.hostname = "10.0.0.9".into();
        store.upsert_host(&h).unwrap();
        let loaded = store.load_hosts().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].hostname, "10.0.0.9");
        store.remove_host(&h.id).unwrap();
        assert!(store.load_hosts().unwrap().is_empty());
    }

    #[test]
    fn host_group_round_trips_and_fk_nulls_on_group_delete() {
        let store = Store::open_in_memory().unwrap();
        let g = HostGroup {
            id: uuid::Uuid::new_v4().to_string(),
            name: "prod".into(),
            color: Some("#f00".into()),
            notes: None,
            position: 0,
            created_at: Utc::now(),
        };
        store.upsert_host_group(&g).unwrap();
        let mut h = sample_host("web-01");
        h.group_id = Some(g.id.clone());
        store.upsert_host(&h).unwrap();
        assert_eq!(store.load_host_groups().unwrap().len(), 1);
        assert_eq!(
            store.load_hosts().unwrap()[0].group_id.as_deref(),
            Some(g.id.as_str())
        );
        store.remove_host_group(&g.id).unwrap();
        assert_eq!(store.load_hosts().unwrap()[0].group_id, None);
    }

    #[test]
    fn upsert_updates_existing_row_in_place() {
        let store = Store::open_in_memory().unwrap();
        let mut s = sample("zsh");
        store.upsert_session(&s).unwrap();

        s.status = SessionStatus::Exited { code: 0 };
        store.upsert_session(&s).unwrap();

        let loaded = store.load_sessions().unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(matches!(
            loaded[0].status,
            SessionStatus::Exited { code: 0 }
        ));
    }

    #[test]
    fn remove_deletes_the_session() {
        let store = Store::open_in_memory().unwrap();
        let s = sample("zsh");
        store.upsert_session(&s).unwrap();
        store.remove_session(s.id).unwrap();
        assert!(store.load_sessions().unwrap().is_empty());
    }

    #[test]
    fn settings_round_trip_and_overwrite() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.get_setting("theme.mode").unwrap(), None);

        store.set_setting("theme.mode", "light").unwrap();
        assert_eq!(
            store.get_setting("theme.mode").unwrap().as_deref(),
            Some("light")
        );

        store.set_setting("theme.mode", "system").unwrap();
        assert_eq!(
            store.get_setting("theme.mode").unwrap().as_deref(),
            Some("system")
        );
    }

    fn user_version(store: &Store) -> i64 {
        let conn = store.conn.lock();
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    fn column_exists(store: &Store, table: &str, column: &str) -> bool {
        let conn = store.conn.lock();
        has_column(&conn, table, column).unwrap()
    }

    /// Um banco como o que a versão anterior do app deixava no disco: schema
    /// antigo mais os catorze `ADD COLUMN` que rodavam a cada abertura. Escrito
    /// à mão de propósito — nada aqui sai de um banco real.
    fn write_legacy_database(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                repo_root TEXT,
                worktree TEXT,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                scrollback TEXT
            );
            CREATE TABLE workspaces (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                repo_root TEXT,
                position INTEGER NOT NULL,
                active_tab TEXT,
                created_at TEXT NOT NULL
            );
            CREATE TABLE tabs (
                id TEXT PRIMARY KEY,
                title TEXT,
                position INTEGER NOT NULL,
                active_pane TEXT,
                created_at TEXT NOT NULL
            );
            ALTER TABLE sessions ADD COLUMN cwd TEXT;
            ALTER TABLE workspaces ADD COLUMN color TEXT;
            ALTER TABLE workspaces ADD COLUMN group_name TEXT;
            ALTER TABLE workspaces ADD COLUMN kind TEXT;
            ALTER TABLE workspaces ADD COLUMN side_view TEXT;
            ALTER TABLE workspaces ADD COLUMN side_ratio REAL;
            ALTER TABLE workspaces ADD COLUMN side_expanded INTEGER;
            ALTER TABLE workspaces ADD COLUMN name_locked INTEGER;
            ALTER TABLE workspaces ADD COLUMN launch_config_id TEXT;
            ALTER TABLE tabs ADD COLUMN workspace_id TEXT;
            ALTER TABLE tabs ADD COLUMN view TEXT;
            INSERT INTO sessions (id, kind, title, status, created_at, scrollback)
            VALUES ('7b1f0c6e-0000-4000-8000-000000000001', '{\"type\":\"shell\"}', 'zsh',
                    '{\"state\":\"exited\",\"code\":0}', '2026-01-01T00:00:00Z',
                    'saída antiga que não deveria ter ido pro disco');",
        )
        .unwrap();
    }

    /// Um banco parado exatamente na versão 2: a forma em que este binário
    /// encontra a máquina de quem já abriu o app depois da migração anterior.
    /// Fabricado à mão porque é o estado que discrimina degrau de linha de base
    /// — a base só roda em banco na versão 0.
    fn write_v2_database(path: &Path) {
        write_legacy_database(path);
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "ALTER TABLE sessions DROP COLUMN scrollback;
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }

    /// **Este é o teste que discrimina o degrau 3.**
    ///
    /// O banco chega na versão 2, e o bloco da linha de base só roda com
    /// `from < 1`. Se `sessions.agent_conversation_id` tivesse sido acrescentada
    /// à [`BASELINE_COLUMNS`] em vez de ganhar degrau próprio, ninguém que já
    /// usa o app veria a coluna nascer — e a sessão de agente nunca guardaria a
    /// conversa. Aqui isso falha: a coluna tem de existir depois da abertura.
    /// Cada coluna que nasce de um degrau, e em qual degrau ela nasce.
    ///
    /// Existe para o teste abaixo. Acrescentar degrau sem acrescentar linha aqui
    /// deixa o degrau novo sem cobertura da combinação.
    const STEP_COLUMNS: &[(i64, &str, &str)] = &[
        (3, "command_history", "import_key"),
        (4, "sessions", "agent_conversation_id"),
        (5, "approval_history", "repo_root"),
        (8, "sessions", "ssh_logged_in"),
        (9, "command_history", "host_id"),
        (10, "approval_history", "origin"),
        (12, "sessions", "agent_conversation_cwd"),
        (14, "launch_config_slot", "model"),
        (16, "sessions", "profile"),
        (17, "sessions", "profile_mode"),
        (18, "recent_folder", "kind"),
    ];

    /// Colunas que nascem num degrau que já tem linha em [`STEP_COLUMNS`]. Lista
    /// à parte porque a guarda de colisão exige um número por linha de lá.
    const STEP_EXTRA_COLUMNS: &[(i64, &str, &str)] = &[
        (8, "host", "auth_method"),
        (8, "host", "agent_key"),
        (9, "host", "integration_enabled"),
        (9, "sessions", "ssh_integration"),
        (10, "approval_history", "call_key"),
        (10, "approval_history", "status"),
        (14, "launch_config_slot", "run_on_open"),
        (16, "sessions", "login_for"),
        (17, "sessions", "follows_cd"),
        (17, "sessions", "profile_born_in"),
    ];

    /// Degraus que nascem uma TABELA em vez de uma coluna, e em qual número.
    ///
    /// A lista de cima só conhece coluna, e o degrau 6 semeia a base de specs —
    /// uma tabela inteira. Sem esta segunda lista, a guarda de colisão exigiria
    /// que o último degrau fosse uma coluna, e o jeito de satisfazê-la seria
    /// inventar uma coluna que ninguém quer.
    const STEP_TABLES: &[(i64, &str)] = &[(6, "command_spec"), (15, "orbit_graph")];

    /// Degraus que RESEMEIAM uma tabela que já existe, e em qual número.
    ///
    /// Terceira lista porque o degrau 7 não nasce coluna nem tabela: ele roda a
    /// semente de novo, para que linha acrescentada ao artefato chegue em quem
    /// já está carimbado. A guarda de colisão precisa conhecer o número dele do
    /// mesmo jeito — um degrau fora de todas as listas passa despercebido pela
    /// guarda e é exatamente assim que dois degraus acabam com o mesmo número.
    const STEP_RESEEDS: &[(i64, &str)] = &[
        (7, "command_spec"),
        (11, "command_spec"),
        (13, "command_spec"),
    ];

    /// Dois degraus não podem dividir o mesmo número.
    ///
    /// É a guarda contra a armadilha que este merge desarmou: duas branches
    /// paralelas escolheram `SCHEMA_VERSION = 3` para colunas diferentes. Depois
    /// do merge, o banco de quem já rodou a primeira está carimbado na 3, e
    /// `migrate` corta em `from >= SCHEMA_VERSION` antes de olhar degrau
    /// nenhum — a coluna da segunda nunca apareceria.
    ///
    /// O teste discriminante de cada degrau passa isolado, porque cada um simula
    /// o banco na versão logo anterior à sua, que é justamente o caso em que ele
    /// roda. A colisão só existe na combinação, e este teste é onde ela mora.
    #[test]
    fn cada_degrau_tem_um_numero_proprio() {
        let mut versions: Vec<i64> = STEP_COLUMNS
            .iter()
            .map(|(v, _, _)| *v)
            .chain(STEP_TABLES.iter().map(|(v, _)| *v))
            .chain(STEP_RESEEDS.iter().map(|(v, _)| *v))
            .collect();
        let total = versions.len();
        versions.sort_unstable();
        versions.dedup();
        assert_eq!(
            versions.len(),
            total,
            "dois degraus com o mesmo número: o segundo a entrar nunca roda"
        );
        assert_eq!(
            versions.last().copied(),
            Some(SCHEMA_VERSION),
            "o último degrau tem de ser a versão atual, ou ele nunca é alcançado"
        );
    }

    fn conta_spec(store: &Store) -> i64 {
        store
            .conn
            .lock()
            .query_row("SELECT COUNT(*) FROM command_spec", [], |r| r.get(0))
            .unwrap()
    }

    /// A base responde o segmento seguinte, não o caminho inteiro.
    #[test]
    fn a_base_devolve_o_proximo_segmento() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();

        let achados = store.spec_completions("git", "", "com", 20).unwrap();
        let nomes: Vec<&str> = achados.iter().map(|(n, _)| n.as_str()).collect();
        assert!(nomes.contains(&"commit"), "faltou commit: {nomes:?}");
        // `commit` e não `commit --amend`: quem digita `git com` está
        // escolhendo o subcomando, e oferecer a flag junto pularia um passo.
        assert!(
            !nomes.iter().any(|n| n.contains(' ')),
            "veio caminho com espaço: {nomes:?}"
        );
    }

    /// `openssl ` sozinho responde O QUE DÁ PARA FAZER com ele.
    ///
    /// É o pedido que originou a base: digitar o comando e não saber o próximo
    /// passo. Com token vazio a consulta devolve a lista inteira, e o que
    /// importa é o TOPO dela — os comandos de verdade, com descrição, antes dos
    /// 113 nomes de algoritmo que o `openssl` também publica.
    #[test]
    fn openssl_sozinho_responde_o_que_da_para_fazer() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();

        let achados = store.spec_completions("openssl", "", "", 20).unwrap();
        let com_descricao = achados
            .iter()
            .filter(|(_, d)| d.as_deref().is_some_and(|d| !d.is_empty()))
            .count();
        assert!(
            com_descricao >= 15,
            "só {com_descricao} dos {} primeiros vieram com descrição — a lista \
             abriu cheia de nome de algoritmo em vez de comando",
            achados.len()
        );
    }

    /// Nome de algoritmo vem DEPOIS de comando de verdade.
    ///
    /// `openssl` publica 113 nomes de algoritmo (`sha3-256`, `seed-cbc`,
    /// `aria-128-ctr`) junto dos comandos. Sem ordem, digitar `openssl s`
    /// devolve trinta cifras e enterra `s_client`, `smime` e `speed` — que é
    /// exatamente o que a lista existe para mostrar. É o `kind` que separa, e a
    /// ordem é alfabética invertida: `subcommand` > `option` > `algorithm`.
    #[test]
    fn algoritmo_nao_enterra_comando_de_verdade() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();

        {
            let conn = store.conn.lock();
            conn.execute_batch(
                "INSERT INTO command_spec (command, path, kind) VALUES
                   ('demo','sha3-256','algorithm'),
                   ('demo','seed-cbc','algorithm'),
                   ('demo','s_client','subcommand');",
            )
            .unwrap();
        }

        let achados = store.spec_completions("demo", "", "s", 20).unwrap();
        let nomes: Vec<&str> = achados.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            nomes.first(),
            Some(&"s_client"),
            "algoritmo veio antes do comando: {nomes:?}"
        );
    }

    /// Dentro de um subcomando, a base responde o que vem DEPOIS dele.
    #[test]
    fn a_base_desce_para_dentro_do_subcomando() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();

        let achados = store
            .spec_completions("docker", "container", "l", 20)
            .unwrap();
        let nomes: Vec<&str> = achados.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            nomes.contains(&"ls"),
            "faltou ls em `docker container l`: {nomes:?}"
        );
    }

    /// A descrição vem junto — é metade do valor da base.
    #[test]
    fn a_base_traz_a_descricao() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();

        let achados = store.spec_completions("git", "", "commit", 5).unwrap();
        let (_, descricao) = achados
            .iter()
            .find(|(n, _)| n == "commit")
            .expect("commit não veio");
        assert!(
            descricao.as_deref().is_some_and(|d| !d.is_empty()),
            "commit veio sem descrição"
        );
    }

    /// Comando que não está na base devolve vazio, não erro.
    ///
    /// O exemplo aqui era `openssl` até ele entrar na base — e o teste virou
    /// verde por engano, afirmando que a base não cobria o que passou a cobrir.
    /// Um nome que nenhum artefato vai gerar não tem esse problema.
    #[test]
    fn comando_fora_da_base_nao_e_erro() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();
        assert!(store
            .spec_completions("nao-existe-este-binario", "", "s", 20)
            .unwrap()
            .is_empty());
    }

    /// O token filtra, e o `_` do LIKE não vira curinga.
    ///
    /// `_` casa com qualquer caractere em SQL. Sem escapar, digitar `_` traria
    /// tudo que tem uma letra ali — e nome de flag tem `_` o tempo todo.
    #[test]
    fn o_underscore_do_token_nao_e_curinga() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();
        {
            let conn = store.conn.lock();
            conn.execute(
                "INSERT INTO command_spec (command, path, kind) VALUES ('demo','a_b','subcommand')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO command_spec (command, path, kind) VALUES ('demo','axb','subcommand')",
                [],
            )
            .unwrap();
        }
        let achados = store.spec_completions("demo", "", "a_", 20).unwrap();
        let nomes: Vec<&str> = achados.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(nomes, vec!["a_b"], "o `_` casou como curinga: {nomes:?}");
    }

    /// A semente não cresce sem alguém decidir.
    ///
    /// Ela vai para o banco do usuário, e o banco dele tem 4,6 MB. Passar de 15
    /// para os 715 comandos da base do Fig é trocar um número no script de
    /// geração — trivial de fazer sem perceber o efeito. Este teto existe para
    /// que esse passo exija uma decisão explícita, não um `git push`.
    ///
    /// 1 MB de TSV é o dobro do que as 6.774 entradas de hoje ocupam: cabe
    /// crescimento normal, e não cabe a base inteira.
    #[test]
    fn a_semente_nao_cresce_sem_decisao() {
        const TETO: usize = 1024 * 1024;
        assert!(
            COMMAND_SPEC_SEED.len() <= TETO,
            "a semente tem {} KB, acima do teto de {} KB — se o crescimento é \
             desejado, o teto sobe junto, e aí é decisão de alguém",
            COMMAND_SPEC_SEED.len() / 1024,
            TETO / 1024
        );
    }

    /// A semente é DADO, e nada nela executa.
    ///
    /// O ADR recusou os `generators` do Fig porque rodam comando no shell. O
    /// extrator os descarta, mas quem garante que o artefato commitado
    /// corresponde ao extrator é este teste: TSV com quatro campos por linha,
    /// sem SQL, sem função, sem script.
    #[test]
    fn a_semente_e_dado_e_nada_nela_executa() {
        for (n, linha) in COMMAND_SPEC_SEED.lines().enumerate() {
            if linha.is_empty() {
                continue;
            }
            let campos: Vec<&str> = linha.split('\t').collect();
            assert!(
                campos.len() == 3 || campos.len() == 4,
                "linha {} tem {} campos",
                n + 1,
                campos.len()
            );
            // `algorithm` é o terceiro tipo, e não é cosmético: `openssl`
            // publica 113 nomes de ALGORITMO junto dos comandos, e é o `kind`
            // que os manda para o fim da lista. A allowlist continua fechada —
            // valor novo entra aqui de propósito, nunca de carona.
            assert!(
                matches!(campos[2], "subcommand" | "option" | "algorithm"),
                "linha {}: kind desconhecido {:?}",
                n + 1,
                campos[2]
            );
        }
    }

    /// Banco que JÁ EXISTE recebe a semente, não só banco novo.
    ///
    /// É a armadilha que a tech-spec 03 registrou. A tabela nasce no `SCHEMA`,
    /// que roda em toda abertura — então ela apareceria vazia para quem já usa
    /// o app, e a base só existiria para quem instalasse do zero. O degrau é o
    /// que conserta isso, e este teste é o que prova que ele roda.
    #[test]
    fn banco_ja_existente_ganha_a_semente() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            // Um banco de quem já usava o app: schema completo, versão anterior,
            // e a tabela vazia porque o degrau ainda não existia.
            conn.execute("DELETE FROM command_spec", []).unwrap();
            conn.pragma_update(None, "user_version", 5).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(
            conta_spec(&store) > 0,
            "banco na versão 5 abriu sem a base de specs"
        );
    }

    /// Banco já carimbado na 6 recebe o que a semente GANHOU depois.
    ///
    /// A armadilha é a mesma de antes com uma volta a mais. O degrau 6 roda uma
    /// vez e carimba; a partir daí `migrate` corta em `from >= SCHEMA_VERSION` e
    /// não olha degrau nenhum. Então acrescentar linhas ao artefato — os 171
    /// `openssl`, por exemplo — chegaria SÓ em instalação nova, e o app de quem
    /// já usa continuaria sem, sem nenhum sinal de que faltou.
    ///
    /// Reesemear inteiro é seguro porque o `INSERT OR IGNORE` bate no índice
    /// único: o que já está lá o banco recusa, e o teste abaixo é o que prova
    /// que ele recusa em vez de duplicar.
    #[test]
    fn banco_carimbado_ganha_o_que_a_semente_recebeu_depois() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");

        let antes = {
            let store = Store::open(&path).unwrap();
            let total = conta_spec(&store);
            // Um banco de quem instalou a versão anterior do artefato: base
            // cheia, `openssl` ainda não existia nela, versão já carimbada.
            store
                .conn
                .lock()
                .execute("DELETE FROM command_spec WHERE command = 'openssl'", [])
                .unwrap();
            store
                .conn
                .lock()
                .pragma_update(None, "user_version", 6)
                .unwrap();
            total
        };

        let store = Store::open(&path).unwrap();
        assert!(
            !store
                .spec_completions("openssl", "", "s_cl", 5)
                .unwrap()
                .is_empty(),
            "banco carimbado na 6 reabriu sem o que a semente ganhou depois"
        );
        assert_eq!(
            conta_spec(&store),
            antes,
            "a resemeadura duplicou o que já estava na base"
        );
    }

    /// Banco carimbado na 12 recebe os comandos de sistema do degrau 13.
    #[test]
    fn banco_na_12_ganha_comandos_de_sistema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let antes = {
            let store = Store::open(&path).unwrap();
            let total = conta_spec(&store);
            let conn = store.conn.lock();
            conn.execute(
                "DELETE FROM command_spec WHERE command IN ('tar', 'rsync')",
                [],
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 12).unwrap();
            total
        };

        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(!store
            .spec_completions("tar", "", "-x", 5)
            .unwrap()
            .is_empty());
        assert!(!store
            .spec_completions("rsync", "", "--del", 5)
            .unwrap()
            .is_empty());
        assert_eq!(conta_spec(&store), antes, "a resemeadura duplicou a base");
    }

    /// Banco carimbado na 10 recebe o que a semente ganhou no degrau 11.
    ///
    /// Mesma armadilha do 7, uma volta depois: sem o degrau, `docker compose
    /// up`, `ls -la` e `--all` só existiriam para quem instalasse do zero.
    #[test]
    fn banco_carimbado_na_10_ganha_compose_e_ls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let antes = {
            let store = Store::open(&path).unwrap();
            let total = conta_spec(&store);
            let conn = store.conn.lock();
            conn.execute(
                "DELETE FROM command_spec WHERE command = 'ls' OR path LIKE 'compose %'",
                [],
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 10).unwrap();
            total
        };

        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        let nomes = |cmd: &str, escopo: &str, token: &str| -> Vec<String> {
            store
                .spec_completions(cmd, escopo, token, 20)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect()
        };
        assert!(nomes("docker", "compose", "u").contains(&"up".to_string()));
        assert!(nomes("ls", "", "-l").contains(&"-l".to_string()));
        assert_eq!(conta_spec(&store), antes, "a resemeadura duplicou a base");
    }

    /// O nome longo da flag está na base, não só o curto.
    #[test]
    fn a_flag_tem_o_nome_longo_alem_do_curto() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();
        let achados = store.spec_completions("git", "commit", "--a", 20).unwrap();
        assert!(
            achados.iter().any(|(n, _)| n == "--all"),
            "faltou --all em `git commit --a`: {achados:?}"
        );
    }

    /// Reabrir não duplica a base.
    #[test]
    fn reabrir_nao_duplica_a_semente() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let primeira = {
            let store = Store::open(&path).unwrap();
            conta_spec(&store)
        };
        let store = Store::open(&path).unwrap();
        assert_eq!(conta_spec(&store), primeira);
    }

    /// Limpar o histórico não apaga a base.
    ///
    /// São fontes diferentes: o histórico é o que o dono fez, a base é o que os
    /// comandos oferecem. Uma consulta une as duas — mas limpar uma não pode
    /// levar a outra, senão "limpar meu histórico" viraria "perder a
    /// completação".
    #[test]
    fn limpar_o_historico_nao_apaga_a_base() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tyba.db")).unwrap();
        let antes = conta_spec(&store);
        assert!(antes > 0);
        store.clear_command_history(None).unwrap();
        assert_eq!(conta_spec(&store), antes);
    }

    /// Nenhuma versão intermediária fica sem uma coluna.
    ///
    /// Para cada versão já publicada, monta o disco como ela o deixaria — com as
    /// colunas dos degraus **anteriores** presentes e as dos seguintes ausentes —
    /// e exige que abrir com o binário atual complete o schema.
    #[test]
    fn nenhuma_versao_intermediaria_perde_uma_coluna() {
        for from in 0..SCHEMA_VERSION {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("tyba.db");
            {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch(SCHEMA).unwrap();
                // Só as colunas que aquela versão ainda não tinha. Remover uma
                // que ela já tinha inventaria um disco que nunca existiu.
                for (at, table, column) in STEP_COLUMNS.iter().chain(STEP_EXTRA_COLUMNS) {
                    if *at <= from {
                        continue;
                    }
                    if (*table, *column) == ("command_history", "import_key") {
                        conn.execute_batch("DROP INDEX IF EXISTS command_history_import_key;")
                            .unwrap();
                    }
                    if (*table, *column) == ("command_history", "host_id") {
                        conn.execute_batch("DROP INDEX IF EXISTS command_history_by_host;")
                            .unwrap();
                    }
                    conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column};"))
                        .unwrap();
                }
                conn.pragma_update(None, "user_version", from).unwrap();
            }

            let store = Store::open(&path).unwrap();

            assert_eq!(
                user_version(&store),
                SCHEMA_VERSION,
                "banco vindo da versão {from} não chegou na atual"
            );
            for (_, table, column) in STEP_COLUMNS.iter().chain(STEP_EXTRA_COLUMNS) {
                assert!(
                    column_exists(&store, table, column),
                    "banco vindo da versão {from} ficou sem {table}.{column}"
                );
            }
            assert_eq!(
                store.degraded(),
                None,
                "versão {from} reportou degrau pulado"
            );
        }
    }

    /// Degrau 8 a partir de um banco na 7, com o formato real de `kind`.
    #[test]
    fn banco_na_7_ganha_metodo_auto_e_login_concluido_nas_sessoes_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let ssh = {
            let mut s = sample("ssh vps");
            s.kind = SessionKind::Ssh {
                host_id: "h1".into(),
            };
            s
        };
        let shell = sample("zsh");
        {
            let store = Store::open(&path).unwrap();
            store.upsert_session(&ssh).unwrap();
            store.upsert_session(&shell).unwrap();
            let mut h = sample_host("legado");
            h.identity_file = Some("/home/u/.ssh/legado".into());
            store.upsert_host(&h).unwrap();
            let conn = store.conn.lock();
            conn.execute_batch(
                "ALTER TABLE host DROP COLUMN auth_method;
                 ALTER TABLE host DROP COLUMN agent_key;
                 ALTER TABLE sessions DROP COLUMN ssh_logged_in;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 7).unwrap();
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        let host = &store.load_hosts().unwrap()[0];
        assert_eq!(host.auth_method, crate::ssh::AuthMethod::Auto);
        assert_eq!(host.identity_file.as_deref(), Some("/home/u/.ssh/legado"));
        assert!(
            store.ssh_logged_in(ssh.id).unwrap(),
            "sessão SSH de antes da entrega estava viva: sem o backfill o boot a esqueceria"
        );
        assert!(!store.ssh_logged_in(shell.id).unwrap());
    }

    /// Degrau 14 a partir de um banco na 13: o slot que já existia ganha as
    /// duas colunas sem perder nada, e nasce sem modelo e sem rodar ao abrir —
    /// a configuração antiga abre igual a antes.
    #[test]
    fn banco_na_13_ganha_modelo_e_rodar_ao_abrir_nos_slots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let store = Store::open(&path).unwrap();
            let conn = store.conn.lock();
            conn.execute_batch(
                r#"INSERT INTO launch_config_slot
                     (id, config_id, name, kind, cwd_rel, isolate, initial_prompt, position)
                 VALUES ('s1', 'c1', 'core', '{"type":"shell"}', NULL, 0, 'ls', 0);
                 ALTER TABLE launch_config_slot DROP COLUMN model;
                 ALTER TABLE launch_config_slot DROP COLUMN run_on_open;"#,
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 13).unwrap();
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        assert!(column_exists(&store, "launch_config_slot", "model"));
        assert!(column_exists(&store, "launch_config_slot", "run_on_open"));
        let slots = store.load_launch_configs().unwrap().slots;
        assert_eq!(
            slots.len(),
            1,
            "o degrau não pode perder o slot que já existia"
        );
        assert_eq!(slots[0].initial_prompt.as_deref(), Some("ls"));
        assert_eq!(slots[0].model, None);
        assert_eq!(slots[0].run_on_open, 0);
    }

    /// Degrau 15 a partir de um banco na 14: os grafos, integrações e runs
    /// gravados quando o recurso se chamava Maestro passam para as tabelas
    /// `orbit_*` sem perder nada, e as antigas saem.
    #[test]
    fn banco_na_14_leva_as_tabelas_do_maestro_para_o_orbit() {
        use crate::orbit::run::{NodeRun, NodeStatus, Run, RunStatus};
        use crate::orbit::{EdgeKind, Graph, Integration, OutputKind, Trigger};
        let dir = tempfile::tempdir().unwrap();
        let node = |out: &str| NodeRun {
            status: NodeStatus::Done,
            session_id: None,
            started_at: Some(7),
            finished_at: Some(8),
            exit_code: Some(0),
            outputs: [(EdgeKind::Log, out.to_string())].into(),
            reason: None,
            url: None,
            orchestrating: false,
            opened: None,
            inbox: 0,
            sent: None,
            written: None,
            wrote_note: None,
            undelivered: None,
            inbox_from: Default::default(),
            attempt: 0,
            stale: false,
            stale_reason: None,
            hosted_agent: None,
            events: Vec::new(),
            waiting_you: None,
            resume: None,
            released: false,
            stale_vars: Vec::new(),
        };
        let path = dir.path().join("tyba.db");
        let graph = Graph {
            groups: Vec::new(),
            id: "g-1".into(),
            name: "revisão".into(),
            dir: "/tmp/repo".into(),
            nodes: Vec::new(),
            edges: Vec::new(),
            variables: Default::default(),
            secrets: Default::default(),
        };
        let integration = Integration {
            id: "i-1".into(),
            name: "resumir log".into(),
            script: "tail -n 20 log.txt".into(),
            trigger: Trigger::OnInput {
                kind: EdgeKind::Log,
            },
            output: OutputKind::Log,
            file: None,
        };
        let run = Run {
            id: "r-1".into(),
            graph_id: "g-1".into(),
            started_at: 7,
            finished_at: Some(9),
            status: RunStatus::Done,
            nodes: [
                (
                    "p".to_string(),
                    node("/home/u/.tyba/maestro/runs/r-1/p/log.txt"),
                ),
                (
                    "w".to_string(),
                    node(r"C:\Users\u\.tyba\maestro\runs\r-1\w\log.txt"),
                ),
            ]
            .into(),
            version: 3,
            test: false,
            live_agents: Vec::new(),
            settled: false,
            paused_ms: 0,
            created: Vec::new(),
            plans: Vec::new(),
            number: 0,
            terminals: Vec::new(),
            legacy_stale_vars: Vec::new(),
            waiting_you: Vec::new(),
            resumed: false,
        };
        {
            // Grava pelo caminho normal e devolve as tabelas ao nome antigo:
            // é o banco de quem usou o Maestro, com as colunas de então.
            let store = Store::open(&path).unwrap();
            store
                .save_orbit_graph(&graph, false, Some("hash-importado"))
                .unwrap();
            store
                .save_orbit_integration(&integration, true, None)
                .unwrap();
            store.save_orbit_run(&run).unwrap();
            let conn = store.conn.lock();
            conn.execute_batch(
                "DROP INDEX orbit_run_by_graph;
                 ALTER TABLE orbit_graph RENAME TO maestro_graph;
                 ALTER TABLE orbit_integration RENAME TO maestro_integration;
                 ALTER TABLE orbit_run RENAME TO maestro_run;
                 CREATE INDEX maestro_run_by_graph ON maestro_run (graph_id, started_at_ms);",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 14).unwrap();
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        let got = store.get_orbit_graph("g-1").unwrap().unwrap();
        assert_eq!(got.value, graph);
        assert!(!got.consented);
        assert_eq!(got.imported_hash.as_deref(), Some("hash-importado"));
        let got = store.get_orbit_integration("i-1").unwrap().unwrap();
        assert_eq!(got.value, integration);
        assert!(got.consented);
        let got = store.get_orbit_run("r-1").unwrap().unwrap();
        assert_eq!(
            got.nodes["p"].outputs[&EdgeKind::Log],
            "/home/u/.tyba/orbit/runs/r-1/p/log.txt",
            "a saída aponta para a pasta que mudou para orbit/runs"
        );
        assert_eq!(
            got.nodes["w"].outputs[&EdgeKind::Log],
            r"C:\Users\u\.tyba\orbit\runs\r-1\w\log.txt"
        );
        let mut expected = run.clone();
        for n in expected.nodes.values_mut() {
            let out = n.outputs.get_mut(&EdgeKind::Log).unwrap();
            *out = out.replace("maestro", "orbit");
        }
        assert_eq!(got, expected);
        assert_eq!(store.list_orbit_runs("g-1", 20).unwrap().len(), 1);
        let legacy: i64 = store
            .conn
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'maestro%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 0, "as tabelas e o índice antigos saem");
        let has_index: bool = store
            .conn
            .lock()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master
                 WHERE type = 'index' AND name = 'orbit_run_by_graph')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has_index);
    }

    /// Degrau 9 a partir de um banco na 8: a chave de integração nasce ligada e
    /// o histórico ganha a dimensão de Host sem perder o que já estava lá.
    #[test]
    fn banco_na_8_ganha_a_chave_de_integracao_e_o_host_no_historico() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let store = Store::open(&path).unwrap();
            store.upsert_host(&sample_host("vps")).unwrap();
            store
                .insert_command(&crate::history::CommandRecord {
                    session_id: "s1".into(),
                    cwd: Some("/repo".into()),
                    command: "cargo test".into(),
                    exit_code: Some(0),
                    started_at_ms: 1,
                    duration_ms: Some(2),
                    host_id: None,
                })
                .unwrap();
            let conn = store.conn.lock();
            conn.execute_batch(
                "DROP INDEX IF EXISTS command_history_by_host;
                 ALTER TABLE command_history DROP COLUMN host_id;
                 ALTER TABLE host DROP COLUMN integration_enabled;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 8).unwrap();
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        let host = &store.load_hosts().unwrap()[0];
        assert!(
            host.integration_enabled,
            "a chave nasce LIGADA: o Host de antes desta entrega passa a integrar \
             sem ninguém precisar abrir o formulário"
        );
        assert_eq!(
            store.history_candidates(None, None, None).unwrap().len(),
            1,
            "o degrau não pode perder o histórico que já existia"
        );
    }

    #[test]
    fn a_v2_database_gains_the_conversation_column_from_its_own_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_v2_database(&path);

        // Pré-condição do teste: sem isto ele passaria por acidente.
        {
            let before = Connection::open(&path).unwrap();
            assert!(!has_column(&before, "sessions", "agent_conversation_id").unwrap());
            let version: i64 = before
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, 2, "o banco tem de chegar exatamente na versão 2");
        }

        let store = Store::open(&path).unwrap();

        assert!(
            column_exists(&store, "sessions", "agent_conversation_id"),
            "a coluna nasceu de um degrau, não da linha de base — e a linha de \
             base não roda em banco que já está na versão 2"
        );
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        assert_eq!(store.load_sessions().unwrap().len(), 1);
    }

    /// O contrapeso do discriminador: a coluna nova NÃO pode estar na linha de
    /// base. Se estiver, o teste acima passa por acidente num banco versão 0 e a
    /// regressão só aparece na máquina do usuário.
    #[test]
    fn the_conversation_column_is_not_a_baseline_column() {
        assert!(
            !BASELINE_COLUMNS.iter().any(
                |(table, column, _)| *table == "sessions" && *column == "agent_conversation_id"
            ),
            "linha de base só roda em banco na versão 0"
        );
    }

    #[test]
    fn fresh_database_lands_on_the_current_schema_version() {
        let store = Store::open_in_memory().unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(!column_exists(&store, "sessions", "scrollback"));
        assert!(column_exists(&store, "sessions", "agent_conversation_id"));
        for (table, column, _) in BASELINE_COLUMNS {
            assert!(
                column_exists(&store, table, column),
                "{table}.{column} deveria vir do SCHEMA"
            );
        }
    }

    #[test]
    fn legacy_database_migrates_without_reapplying_the_baseline_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_legacy_database(&path);

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(!column_exists(&store, "sessions", "scrollback"));
        for (table, column, _) in BASELINE_COLUMNS {
            assert!(column_exists(&store, table, column));
        }
        // A sessão herdada sobrevive à queda da coluna: o que sai é o output,
        // não a linha.
        let sessions = store.load_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "zsh");
    }

    /// Um banco legado com um índice sobre a coluna que a versão 2 derruba.
    /// SQLite recusa o `DROP COLUMN` enquanto o índice existir — é o estado
    /// mais barato de fabricar entre os que a review lista (índice, view ou
    /// trigger sobrando, banco editado à mão, backup restaurado pela metade).
    fn write_database_that_refuses_the_drop(path: &Path) {
        write_legacy_database(path);
        Connection::open(path)
            .unwrap()
            .execute_batch("CREATE INDEX sessions_by_scrollback ON sessions(scrollback);")
            .unwrap();
    }

    /// **Atualizar o app não pode deixar alguém sem app.** Este degrau roda na
    /// primeira abertura de todo usuário depois de atualizar; se ele derrubasse
    /// o `Store::open`, o `open_store` cairia para um banco em memória e a
    /// abertura inteira — sessões, layout, histórico — sumiria em silêncio.
    #[test]
    fn a_migration_step_that_cannot_apply_keeps_the_database_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_database_that_refuses_the_drop(&path);

        let store = Store::open(&path).expect("banco com degrau pendente ainda tem de abrir");

        // O banco continua sendo o do disco: a sessão herdada está lá.
        assert_eq!(store.load_sessions().unwrap().len(), 1);
        // O que não pegou continua não tendo pegado — nada de fingir sucesso.
        assert!(column_exists(&store, "sessions", "scrollback"));
    }

    /// E a falha não pode ser silenciosa: é ela que o `open_store` transforma
    /// em `app://boot-failed`, para o vazio na tela ler como falha e não como
    /// ausência de dado.
    #[test]
    fn a_skipped_migration_step_is_reported_by_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_database_that_refuses_the_drop(&path);

        let store = Store::open(&path).unwrap();

        let degraded = store
            .degraded()
            .expect("o degrau que falhou tem de aparecer");
        assert!(
            degraded.contains("sessions.scrollback"),
            "a mensagem tem de dizer qual degrau ficou para trás: {degraded}"
        );
    }

    /// O contrapeso: banco saudável não pode reportar degradação, senão o
    /// banner de falha apareceria em toda abertura e deixaria de significar
    /// alguma coisa.
    #[test]
    fn a_healthy_database_reports_no_degradation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_legacy_database(&path);

        assert_eq!(Store::open(&path).unwrap().degraded(), None);
        assert_eq!(Store::open_in_memory().unwrap().degraded(), None);
    }

    /// Carimbar `SCHEMA_VERSION` com degrau pendente marcaria como concluída
    /// uma migração que não aconteceu — e ela nunca mais seria tentada. A
    /// versão anda até o degrau contíguo que pegou, e o resto é retentado.
    #[test]
    fn a_pending_step_holds_the_schema_version_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_database_that_refuses_the_drop(&path);

        // A linha de base pegou; o `DROP COLUMN` não. Versão 1, não 2.
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), 1);
        for (table, column, _) in BASELINE_COLUMNS {
            assert!(column_exists(&store, table, column));
        }
        drop(store);

        // Some o obstáculo e a próxima abertura completa a migração sozinha.
        Connection::open(&path)
            .unwrap()
            .execute_batch("DROP INDEX sessions_by_scrollback;")
            .unwrap();
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        assert!(!column_exists(&store, "sessions", "scrollback"));
        assert_eq!(store.load_sessions().unwrap().len(), 1);
    }

    /// A outra metade da distinção: banco **ilegível** continua sendo `Err`.
    /// Aqui não há o que degradar — o arquivo não é um banco —, e é o único
    /// caso em que cair para memória é a saída que ainda entrega um app.
    #[test]
    fn an_unreadable_file_is_still_a_hard_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        std::fs::write(&path, b"isto nao e um banco sqlite").unwrap();

        assert!(Store::open(&path).is_err());
    }

    #[test]
    fn reopening_a_migrated_database_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        write_legacy_database(&path);

        drop(Store::open(&path).unwrap());
        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.load_sessions().unwrap().len(), 1);
    }

    fn index_exists(store: &Store, name: &str) -> bool {
        let conn = store.conn.lock();
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// Banco que a versão **anterior** do app já migrou: está carimbado na
    /// versão 2, e por isso não roda mais o degrau 1. É o caso que proíbe
    /// `import_key` de ser coluna de baseline — ali ele nunca chegaria a este
    /// banco, e o import passaria a consultar uma coluna inexistente.
    #[test]
    fn a_database_already_on_version_two_still_gains_the_import_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            // Desfaz o que só o binário novo cria, para simular o disco de quem
            // parou na versão 2.
            conn.execute_batch(
                "DROP INDEX IF EXISTS command_history_import_key;
                 ALTER TABLE command_history DROP COLUMN import_key;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(column_exists(&store, "command_history", "import_key"));
        assert!(index_exists(&store, "command_history_import_key"));
        assert_eq!(store.degraded(), None);
    }

    #[test]
    fn setup_consent_is_scoped_to_repo_and_hash() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.setup_consent("/repo", "abc").unwrap(), None);

        store.set_setup_consent("/repo", "abc", true).unwrap();
        assert_eq!(store.setup_consent("/repo", "abc").unwrap(), Some(true));
        assert_eq!(
            store.setup_consent("/repo", "novo-hash").unwrap(),
            None,
            "script mudou: consent antigo não vale"
        );
        assert_eq!(store.setup_consent("/outro", "abc").unwrap(), None);

        store.set_setup_consent("/repo", "abc", false).unwrap();
        assert_eq!(store.setup_consent("/repo", "abc").unwrap(), Some(false));
    }

    #[test]
    fn approved_configs_lists_the_latest_allowed_decision_per_repo() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.approved_configs().unwrap().is_empty());
        store.set_config_consent("/a", "h1", true).unwrap();
        store.set_config_consent("/b", "h1", true).unwrap();
        // /b aprovou um config e recusou o seguinte: não está aprovado.
        store.set_config_consent("/b", "h2", false).unwrap();
        // /c recusou e depois aprovou o config novo: está.
        store.set_config_consent("/c", "h1", false).unwrap();
        store.set_config_consent("/c", "h2", true).unwrap();

        let mut got: Vec<_> = store
            .approved_configs()
            .unwrap()
            .into_iter()
            .map(|c| (c.repo_root, c.config_hash))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("/a".to_string(), "h1".to_string()),
                ("/c".to_string(), "h2".to_string())
            ]
        );
    }

    #[test]
    fn config_consent_is_scoped_to_repo_and_hash() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.config_consent("/repo", "abc").unwrap(), None);

        store.set_config_consent("/repo", "abc", true).unwrap();
        assert_eq!(store.config_consent("/repo", "abc").unwrap(), Some(true));
        assert_eq!(
            store.config_consent("/repo", "novo-hash").unwrap(),
            None,
            "config mudou: consent antigo não vale"
        );
        assert_eq!(store.config_consent("/outro", "abc").unwrap(), None);

        store.set_config_consent("/repo", "abc", false).unwrap();
        assert_eq!(store.config_consent("/repo", "abc").unwrap(), Some(false));
    }

    #[test]
    fn lsp_managed_consent_persists_per_server_and_survives_a_version_bump() {
        let store = Store::open_in_memory().unwrap();
        assert!(!store.lsp_managed_consent("rust-analyzer").unwrap());

        store
            .set_lsp_managed_consent("rust-analyzer", "2026-07-20")
            .unwrap();
        assert!(store.lsp_managed_consent("rust-analyzer").unwrap());
        assert!(
            !store.lsp_managed_consent("taplo").unwrap(),
            "consent é por server"
        );

        // Bump de versão numa release nova do TYBA não reperguntar: o lookup é por
        // server, não por versão.
        store
            .set_lsp_managed_consent("rust-analyzer", "2026-09-01")
            .unwrap();
        assert!(store.lsp_managed_consent("rust-analyzer").unwrap());
    }

    fn approval(session_id: &str, command: &str, requested_at_ms: u64) -> ApprovalHistoryEntry {
        ApprovalHistoryEntry {
            session_id: session_id.to_string(),
            command: command.to_string(),
            cwd: Some("/repo".to_string()),
            risk: "red".to_string(),
            decision: "approved".to_string(),
            requested_at_ms,
            resolved_at_ms: requested_at_ms + 10,
        }
    }

    #[test]
    fn approval_history_round_trips() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_approval_history(&approval("s1", "git push", 100))
            .unwrap();

        let list = store.list_approval_history(None, 10).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, "s1");
        assert_eq!(list[0].command, "git push");
        assert_eq!(list[0].cwd, Some("/repo".to_string()));
        assert_eq!(list[0].risk, "red");
        assert_eq!(list[0].decision, "approved");
        assert_eq!(list[0].requested_at_ms, 100);
        assert_eq!(list[0].resolved_at_ms, 110);
    }

    #[test]
    fn approval_history_is_filtered_by_session() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_approval_history(&approval("s1", "cmd a", 100))
            .unwrap();
        store
            .insert_approval_history(&approval("s2", "cmd b", 101))
            .unwrap();

        let only_s1 = store.list_approval_history(Some("s1"), 10).unwrap();
        assert_eq!(only_s1.len(), 1);
        assert_eq!(only_s1[0].session_id, "s1");
        assert_eq!(only_s1[0].command, "cmd a");
    }

    #[test]
    fn approval_history_respects_limit_and_most_recent_first() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_approval_history(&approval("s1", "first", 100))
            .unwrap();
        store
            .insert_approval_history(&approval("s1", "second", 200))
            .unwrap();
        store
            .insert_approval_history(&approval("s1", "third", 300))
            .unwrap();

        let list = store.list_approval_history(None, 2).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].command, "third");
        assert_eq!(list[1].command, "second");
    }

    #[test]
    fn approval_history_redacts_secrets_before_persisting() {
        let store = Store::open_in_memory().unwrap();
        let mut entry = approval(
            "s1",
            "deploy --key sk-abcdef1234567890ABCDEFghijkl now",
            100,
        );
        entry.cwd = Some("/repo AKIAIOSFODNN7EXAMPLE dir".to_string());
        store.insert_approval_history(&entry).unwrap();

        let conn = store.conn.lock();
        let (command, cwd): (String, Option<String>) = conn
            .query_row(
                "SELECT command, cwd FROM approval_history WHERE session_id = ?1",
                params!["s1"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!command.contains("sk-abcdef1234567890ABCDEFghijkl"));
        assert!(command.contains("[REDACTED]"));
        assert!(!cwd.as_deref().unwrap().contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(cwd.as_deref().unwrap().contains("[REDACTED]"));
    }

    /// Uma linha de `approval_history` como a tabela a guarda, com as colunas
    /// do degrau 10.
    fn approval_row(store: &Store, id_desc: usize) -> (String, String, Option<String>, String) {
        let conn = store.conn.lock();
        conn.query_row(
            "SELECT decision, origin, call_key, status FROM approval_history
             ORDER BY id DESC LIMIT 1 OFFSET ?1",
            params![id_desc as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
    }

    /// Degrau 10 a partir de um banco na 9 com aprovações: nenhuma linha se
    /// perde, e todas ficam `tyba`/`resolved` — é o que elas eram (CA-14).
    #[test]
    fn banco_na_9_ganha_origem_e_status_sem_perder_as_aprovacoes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        {
            let store = Store::open(&path).unwrap();
            store
                .insert_approval_history(&approval("s1", "git push", 100))
                .unwrap();
            let mut negada = approval("s1", "rm -rf build", 200);
            negada.decision = "denied".into();
            store.insert_approval_history(&negada).unwrap();
            let conn = store.conn.lock();
            conn.execute_batch(
                "DROP INDEX IF EXISTS approval_history_by_session_status;
                 ALTER TABLE approval_history DROP COLUMN origin;
                 ALTER TABLE approval_history DROP COLUMN call_key;
                 ALTER TABLE approval_history DROP COLUMN status;",
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 9).unwrap();
        }
        // Pré-condição: o disco está de fato na forma da 9.
        {
            let before = Connection::open(&path).unwrap();
            for column in ["origin", "call_key", "status"] {
                assert!(!has_column(&before, "approval_history", column).unwrap());
            }
        }

        let store = Store::open(&path).unwrap();

        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert_eq!(store.degraded(), None);
        assert!(index_exists(&store, "approval_history_by_session_status"));
        let list = store.list_approval_history(None, 10).unwrap();
        assert_eq!(list.len(), 2, "o degrau não pode perder aprovação");
        assert_eq!(list[0].command, "rm -rf build");
        assert_eq!(list[0].decision, "denied");
        for offset in 0..2 {
            let (_, origin, call_key, status) = approval_row(&store, offset);
            assert_eq!(origin, "tyba");
            assert_eq!(call_key, None);
            assert_eq!(status, "resolved");
        }
        // E continuam contando: `status = 'resolved'` no escopo das estatísticas
        // não pode esconder o histórico de antes do degrau.
        assert_eq!(store.agent_stats(0, None).unwrap().totals.requested, 2);
    }

    #[test]
    fn banco_novo_nasce_com_origem_status_e_indice() {
        let store = Store::open_in_memory().unwrap();

        for column in ["origin", "call_key", "status"] {
            assert!(
                column_exists(&store, "approval_history", column),
                "{column}"
            );
        }
        assert!(index_exists(&store, "approval_history_by_session_status"));
        // A linha do gate do TYBA nasce `tyba`/`resolved` pelo default.
        store
            .insert_approval_history(&approval("s1", "git push", 100))
            .unwrap();
        let (decision, origin, call_key, status) = approval_row(&store, 0);
        assert_eq!(
            (decision.as_str(), origin.as_str(), status.as_str()),
            ("approved", "tyba", "resolved")
        );
        assert_eq!(call_key, None);
    }

    /// As colunas do degrau 10 não podem estar na linha de base: ela só roda
    /// em banco na versão 0, e quem está na 9 nunca as ganharia.
    #[test]
    fn as_colunas_do_degrau_10_nao_sao_linha_de_base() {
        for column in ["origin", "call_key", "status"] {
            assert!(
                !BASELINE_COLUMNS
                    .iter()
                    .any(|(t, c, _)| *t == "approval_history" && *c == column),
                "{column}"
            );
        }
    }

    #[test]
    fn pendente_deduzida_vira_aprovada_pela_call_key() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_pending_inferred("s1", "cargo test", Some("/wt"), "yellow", "k1", 1_000)
            .unwrap();
        let (decision, origin, call_key, status) = approval_row(&store, 0);
        assert_eq!(decision, "pending");
        assert_eq!(origin, "claude_native_inferred");
        assert_eq!(call_key.as_deref(), Some("k1"));
        assert_eq!(status, "pending");

        // Chave de outra chamada, ou da mesma chave em outra sessão: nada.
        assert!(store
            .resolve_inferred_by_call_key("s1", "outra", "approved", 2_000)
            .unwrap()
            .is_none());
        assert!(store
            .resolve_inferred_by_call_key("s2", "k1", "approved", 2_000)
            .unwrap()
            .is_none());

        assert!(store
            .resolve_inferred_by_call_key("s1", "k1", "approved", 2_500)
            .unwrap()
            .is_some());
        let (decision, _, _, status) = approval_row(&store, 0);
        assert_eq!(
            (decision.as_str(), status.as_str()),
            ("approved", "resolved")
        );
        let resolved_at: i64 = store
            .conn
            .lock()
            .query_row("SELECT resolved_at_ms FROM approval_history", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(resolved_at, 2_500);
    }

    #[test]
    fn fechamento_nega_so_as_pendentes_deduzidas_da_sessao() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_approval_history(&approval("s1", "git push", 100))
            .unwrap();
        store
            .insert_pending_inferred("s1", "cargo test", None, "yellow", "k1", 1_000)
            .unwrap();
        store
            .insert_pending_inferred("s1", "npm i", None, "yellow", "k2", 1_100)
            .unwrap();
        store
            .insert_pending_inferred("s2", "make", None, "yellow", "k3", 1_200)
            .unwrap();

        assert_eq!(
            store
                .deny_pending_inferred_for_session("s1", 5_000)
                .unwrap(),
            2
        );

        let conn = store.conn.lock();
        let rows: Vec<(String, String, String)> = conn
            .prepare("SELECT session_id, decision, status FROM approval_history ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("s1".into(), "approved".into(), "resolved".into()),
                ("s1".into(), "denied".into(), "resolved".into()),
                ("s1".into(), "denied".into(), "resolved".into()),
                ("s2".into(), "pending".into(), "pending".into()),
            ]
        );
    }

    /// O `PostToolUse` é prova de que a chamada rodou: se um `PreToolUse` de
    /// outra chamada fechou a pendente como negada antes dele, a dedução estava
    /// errada e é consertada.
    #[test]
    fn post_tool_use_conserta_a_negacao_deduzida_da_mesma_chamada() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_pending_inferred("s1", "cargo test", None, "yellow", "k1", 1_000)
            .unwrap();
        store
            .deny_pending_inferred_for_session("s1", 1_100)
            .unwrap();

        assert!(store
            .resolve_inferred_by_call_key("s1", "k1", "approved", 1_200)
            .unwrap()
            .is_some());
        assert_eq!(approval_row(&store, 0).0, "approved");
    }

    /// A linha do gate do TYBA nunca é alcançada pelo fechamento deduzido,
    /// mesmo com decisão `denied`.
    #[test]
    fn resolucao_deduzida_nunca_mexe_em_linha_do_tyba() {
        let store = Store::open_in_memory().unwrap();
        let mut negada = approval("s1", "rm -rf /", 100);
        negada.decision = "denied".into();
        store.insert_approval_history(&negada).unwrap();

        assert!(store
            .resolve_inferred_by_call_key("s1", "k1", "approved", 200)
            .unwrap()
            .is_none());
        assert_eq!(
            store.deny_pending_inferred_for_session("s1", 300).unwrap(),
            0
        );
        assert_eq!(approval_row(&store, 0).0, "denied");
    }

    /// CA-16: vermelhos por sessão, sem os de outra e sem os que não são
    /// vermelhos.
    #[test]
    fn red_count_by_session_conta_so_os_vermelhos_da_sessao() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.red_count_by_session("s1").unwrap(), 0);
        store
            .insert_approval_history(&approval("s1", "git push", 100))
            .unwrap();
        let mut negada = approval("s1", "rm -rf /", 200);
        negada.decision = "denied".into();
        store.insert_approval_history(&negada).unwrap();
        let mut amarelo = approval("s1", "cargo test", 300);
        amarelo.risk = "yellow".into();
        store.insert_approval_history(&amarelo).unwrap();
        store
            .insert_approval_history(&approval("s2", "sudo ls", 400))
            .unwrap();
        store
            .insert_pending_inferred("s1", "npm i", None, "yellow", "k1", 500)
            .unwrap();

        assert_eq!(store.red_count_by_session("s1").unwrap(), 2);
        assert_eq!(store.red_count_by_session("s2").unwrap(), 1);
        assert_eq!(store.red_count_by_session("s3").unwrap(), 0);
    }

    /// A linha deduzida passa pela mesma redação da do gate (princípio nº 10).
    #[test]
    fn pendente_deduzida_redige_secrets_antes_de_gravar() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_pending_inferred(
                "s1",
                "deploy --key sk-abcdef1234567890ABCDEFghijkl now",
                Some("/repo AKIAIOSFODNN7EXAMPLE dir"),
                "yellow",
                "k1",
                100,
            )
            .unwrap();

        let conn = store.conn.lock();
        let (command, cwd): (String, Option<String>) = conn
            .query_row("SELECT command, cwd FROM approval_history", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(!command.contains("sk-abcdef1234567890ABCDEFghijkl"));
        assert!(command.contains("[REDACTED]"));
        assert!(!cwd.as_deref().unwrap().contains("AKIAIOSFODNN7EXAMPLE"));
    }

    fn command(cmd: &str, cwd: Option<&str>, at: i64) -> crate::history::CommandRecord {
        crate::history::CommandRecord {
            session_id: "s1".into(),
            cwd: cwd.map(str::to_string),
            command: cmd.into(),
            exit_code: Some(0),
            started_at_ms: at,
            duration_ms: Some(10),
            host_id: None,
        }
    }

    #[test]
    fn history_runs_lists_each_run_newest_first_within_scope() {
        let store = Store::open_in_memory().unwrap();
        let mut failed = command("cargo test", Some("/repo/a_b"), 30);
        failed.exit_code = Some(101);
        failed.duration_ms = Some(4200);
        store
            .insert_command(&command("ls", Some("/repo/a_b"), 10))
            .unwrap();
        store.insert_command(&failed).unwrap();
        store
            .insert_command(&command("ls", Some("/repo/a_b/src"), 20))
            .unwrap();
        let mut other = command("make", Some("/repo/axb"), 40);
        other.session_id = "s2".into();
        store.insert_command(&other).unwrap();
        let mut remote = command("htop", Some("/repo/a_b"), 50);
        remote.host_id = Some("h1".into());
        store.insert_command(&remote).unwrap();

        let repo = store
            .history_runs(None, None, Some("/repo/a_b"), None, 50)
            .unwrap();
        assert_eq!(
            repo.iter().map(|r| r.command.as_str()).collect::<Vec<_>>(),
            ["cargo test", "ls", "ls"],
            "uma linha por execução; `_` do caminho não é curinga; remoto fica fora"
        );
        assert_eq!(repo[0].exit_code, Some(101));
        assert_eq!(repo[0].duration_ms, Some(4200));

        let session = store
            .history_runs(None, Some("s2"), None, None, 50)
            .unwrap();
        assert_eq!(session.len(), 1);
        assert_eq!(session[0].command, "make");

        let search = store
            .history_runs(Some("cargo"), None, None, None, 50)
            .unwrap();
        assert_eq!(search.len(), 1);

        let host = store
            .history_runs(Some("htop"), None, None, Some("h1"), 50)
            .unwrap();
        assert_eq!(host.len(), 1, "na sessão do Host, o comando dele aparece");
    }

    /// Regra 12: a sessão que já estava viva quando esta versão chegou não tem
    /// integração gravada — e é exatamente isso que a identifica. Adivinhar pela
    /// versão do binário seria palpite; a ausência da linha é fato.
    #[test]
    fn sessao_de_antes_da_versao_nao_tem_integracao_gravada() {
        let store = Store::open_in_memory().unwrap();
        let antiga = sample("ssh vps");
        store.upsert_session(&antiga).unwrap();

        assert_eq!(
            store.session_integration(antiga.id).unwrap(),
            None,
            "sem linha gravada, a sessão veio de antes"
        );

        let nova = sample("ssh vps 2");
        store.upsert_session(&nova).unwrap();
        let decidido = crate::ssh::IntegrationPlan::decide(
            false,
            crate::ssh::remote_rc::RemoteShell::Bash,
            crate::ssh::Persistence::Persistent,
        );
        store.set_session_integration(nova.id, &decidido).unwrap();

        assert_eq!(
            store.session_integration(nova.id).unwrap(),
            Some(decidido.clone()),
            "sessão comum POR ESCOLHA é distinta de sessão comum por ser antiga"
        );

        let fantasma = SessionId::new_v4();
        assert!(
            store.set_session_integration(fantasma, &decidido).is_err(),
            "gravar decisão de sessão que ainda não existe some em silêncio no \
             SQLite; aqui isso tem de doer"
        );
    }

    /// Linha gravada ANTES da persistência entrar no plano: o JSON não tem o
    /// campo. Tem de continuar legível — cair em `None` aqui faria a sessão ser
    /// reportada como "de antes da versão" (regra 12) sem nunca ter sido, e o
    /// `.ok()` da leitura engoliria o erro em silêncio.
    #[test]
    fn plano_gravado_antes_da_persistencia_continua_legivel() {
        let store = Store::open_in_memory().unwrap();
        let sessao = sample("ssh vps");
        store.upsert_session(&sessao).unwrap();
        store
            .conn
            .lock()
            .execute(
                "UPDATE sessions SET ssh_integration = ?2 WHERE id = ?1",
                params![
                    sessao.id.to_string(),
                    r#"{"integration":{"state":"integrated","reason":"ok"},"shell":"bash"}"#
                ],
            )
            .unwrap();

        let plano = store
            .session_integration(sessao.id)
            .unwrap()
            .expect("a decisão gravada antes da correção continua sendo uma decisão");

        assert!(plano.integration.is_integrated());
        assert_eq!(
            plano.integration.persistence,
            crate::ssh::Persistence::Unknown,
            "ninguém apurou o tmux naquela sessão: o pane não pode afirmar que ela persiste"
        );
    }

    fn remote_command_row(cmd: &str, host: &str, at: i64) -> crate::history::CommandRecord {
        crate::history::CommandRecord {
            host_id: Some(host.into()),
            ..command(cmd, Some("/srv"), at)
        }
    }

    /// Regra 19, primeira metade: o que só existe no servidor não é sugerido na
    /// máquina local. Rodar ali seria rodar outra coisa — ou coisa nenhuma.
    #[test]
    fn sessao_local_nunca_sugere_comando_que_so_existe_no_remoto() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("cargo test", None, 1))
            .unwrap();
        store
            .insert_command(&remote_command_row("systemctl restart nginx", "h1", 2))
            .unwrap();

        let local: Vec<String> = store
            .history_candidates(None, None, None)
            .unwrap()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert_eq!(local, vec!["cargo test"]);

        let no_host: Vec<String> = store
            .history_candidates_of_host(None, None, None, Some("h1"))
            .unwrap()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert!(
            no_host.contains(&"systemctl restart nginx".to_string())
                && no_host.contains(&"cargo test".to_string()),
            "na sessão do Host valem os dois mundos; got {no_host:?}"
        );
    }

    /// Regra 19, segunda metade: na sessão daquele Host, o histórico DELE vem
    /// primeiro — mesmo contra um comando local muito mais usado.
    #[test]
    fn na_sessao_do_host_o_historico_dele_vem_primeiro() {
        let store = Store::open_in_memory().unwrap();
        // O local roda muito mais vezes: sem o peso de Host, a frecência o
        // colocaria na frente e o teste passaria sem provar nada.
        for at in 1..=40 {
            store
                .insert_command(&command("ls -la", None, at * 10))
                .unwrap();
            store
                .insert_command(&command("outro", None, at * 10 + 1))
                .unwrap();
        }
        store
            .insert_command(&remote_command_row("journalctl -f", "h1", 500))
            .unwrap();

        let mut candidatos = store
            .history_candidates_of_host(None, None, None, Some("h1"))
            .unwrap();
        crate::history::ordenar(&mut candidatos, crate::history::Ordem::Frecencia, 600);

        assert_eq!(
            candidatos[0].command,
            "journalctl -f",
            "o histórico do Host tem de vir primeiro na sessão dele; got {:?}",
            candidatos.iter().map(|c| &c.command).collect::<Vec<_>>()
        );
        assert!(candidatos.iter().any(|c| c.command == "ls -la"));
    }

    /// A completação de primeiro token obedece à mesma fronteira.
    #[test]
    fn o_prefixo_tambem_respeita_a_fronteira_entre_local_e_remoto() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&remote_command_row("systemctl status", "h1", 1))
            .unwrap();

        assert!(store
            .history_with_prefix("systemctl", 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .history_with_prefix_of_host("systemctl", 10, Some("h1"))
                .unwrap(),
            vec!["systemctl status"]
        );
    }

    /// Entrada de histórico com tudo escolhido — o `command` acima fixa sessão,
    /// código e duração, que é justamente o que os testes de filtro variam.
    fn entry(
        cmd: &str,
        cwd: Option<&str>,
        at: i64,
        session: &str,
        exit_code: Option<i32>,
        duration_ms: Option<i64>,
    ) -> crate::history::CommandRecord {
        crate::history::CommandRecord {
            session_id: session.into(),
            cwd: cwd.map(str::to_string),
            command: cmd.into(),
            exit_code,
            started_at_ms: at,
            duration_ms,
            host_id: None,
        }
    }

    fn filtered(
        store: &Store,
        cwd: Option<&str>,
        repo: Option<&str>,
        session: Option<&str>,
        filter: &crate::history::HistoryFilter,
    ) -> Vec<String> {
        let mut found: Vec<String> = store
            .history_candidates_filtered(None, cwd, repo, session, filter)
            .unwrap()
            .into_iter()
            .map(|c| c.command)
            .collect();
        found.sort();
        found
    }

    fn com_escopo(scope: crate::history::HistoryScope) -> crate::history::HistoryFilter {
        crate::history::HistoryFilter {
            scope,
            ..Default::default()
        }
    }

    /// Corpus dos testes de filtro: dois repositórios, duas sessões, um comando
    /// que falhou, um sem código conhecido e um demorado.
    fn corpus() -> Store {
        use crate::history::CommandRecord;
        let store = Store::open_in_memory().unwrap();
        let rows: Vec<CommandRecord> = vec![
            entry("aqui", Some("/repo/src"), 1_000, "s1", Some(0), Some(10)),
            entry("no-repo", Some("/repo"), 2_000, "s1", Some(0), Some(10)),
            entry(
                "worktree",
                Some("/repo/wt/a"),
                3_000,
                "s1",
                Some(0),
                Some(10),
            ),
            entry("de-fora", Some("/outro"), 4_000, "s2", Some(0), Some(10)),
            entry("falhou", Some("/repo"), 5_000, "s2", Some(1), Some(10)),
            entry("sem-codigo", Some("/repo"), 6_000, "s2", None, Some(10)),
            entry(
                "demorado",
                Some("/repo"),
                7_000,
                "s1",
                Some(0),
                Some(30_000),
            ),
        ];
        for row in &rows {
            store.insert_command(row).unwrap();
        }
        store
    }

    #[test]
    fn escopo_global_nao_filtra_nada() {
        use crate::history::HistoryScope;
        let store = corpus();
        let tudo = filtered(
            &store,
            Some("/repo/src"),
            Some("/repo"),
            Some("s1"),
            &com_escopo(HistoryScope::Global),
        );
        assert_eq!(
            tudo.len(),
            7,
            "o escopo global recebeu cwd, repo e sessão \
             e mesmo assim não pode filtrar por nenhum deles"
        );
    }

    #[test]
    fn escopo_cwd_pega_o_diretorio_exato_e_nao_os_filhos() {
        use crate::history::HistoryScope;
        let store = corpus();
        assert_eq!(
            filtered(
                &store,
                Some("/repo"),
                Some("/repo"),
                None,
                &com_escopo(HistoryScope::Cwd)
            ),
            vec!["demorado", "falhou", "no-repo", "sem-codigo"]
        );
    }

    #[test]
    fn escopo_repo_alcanca_worktree_e_para_no_repo_vizinho() {
        use crate::history::HistoryScope;
        let store = corpus();
        let found = filtered(
            &store,
            Some("/repo/src"),
            Some("/repo"),
            None,
            &com_escopo(HistoryScope::Repo),
        );
        // O worktree entra — é o caso que dá sentido ao escopo num terminal de
        // agentes, onde o mesmo repo vive em várias pastas.
        assert!(found.contains(&"worktree".to_string()));
        assert!(found.contains(&"aqui".to_string()));
        assert!(!found.contains(&"de-fora".to_string()));
    }

    #[test]
    fn escopo_sessao_fica_na_sessao() {
        use crate::history::HistoryScope;
        let store = corpus();
        assert_eq!(
            filtered(
                &store,
                None,
                None,
                Some("s2"),
                &com_escopo(HistoryScope::Session)
            ),
            vec!["de-fora", "falhou", "sem-codigo"]
        );
    }

    #[test]
    fn escopo_pedido_sem_o_dado_vira_no_op_em_vez_de_lista_vazia() {
        use crate::history::HistoryScope;
        let store = corpus();
        // Fora de repositório, "só este repo" não tem o que comparar. Devolver
        // vazio puniria o usuário por um estado que não é escolha dele.
        assert_eq!(
            filtered(&store, None, None, None, &com_escopo(HistoryScope::Repo)).len(),
            7
        );
    }

    #[test]
    fn so_o_que_falhou_ignora_quem_nao_tem_codigo_conhecido() {
        use crate::history::{HistoryFilter, HistoryOutcome};
        let store = corpus();
        let filtro = HistoryFilter {
            outcome: Some(HistoryOutcome::Failed),
            ..Default::default()
        };
        // `sem-codigo` NÃO entra: bash e fish não gravam exit code, e tratar
        // desconhecido como falha encheria a lista de comando que ninguém sabe
        // se falhou.
        assert_eq!(filtered(&store, None, None, None, &filtro), vec!["falhou"]);
    }

    #[test]
    fn so_o_que_deu_certo_tambem_exige_codigo_conhecido() {
        use crate::history::{HistoryFilter, HistoryOutcome};
        let store = corpus();
        let filtro = HistoryFilter {
            outcome: Some(HistoryOutcome::Succeeded),
            ..Default::default()
        };
        let found = filtered(&store, None, None, None, &filtro);
        assert!(!found.contains(&"sem-codigo".to_string()));
        assert!(!found.contains(&"falhou".to_string()));
        assert_eq!(found.len(), 5);
    }

    #[test]
    fn duracao_minima_responde_o_que_me_faz_esperar() {
        use crate::history::HistoryFilter;
        let store = corpus();
        let filtro = HistoryFilter {
            min_duration_ms: Some(1_000),
            ..Default::default()
        };
        assert_eq!(
            filtered(&store, None, None, None, &filtro),
            vec!["demorado"]
        );
    }

    #[test]
    fn periodo_corta_pelo_inicio_da_janela() {
        use crate::history::HistoryFilter;
        let store = corpus();
        let filtro = HistoryFilter {
            since_ms: Some(5_000),
            ..Default::default()
        };
        assert_eq!(
            filtered(&store, None, None, None, &filtro),
            vec!["demorado", "falhou", "sem-codigo"]
        );
    }

    #[test]
    fn os_filtros_se_combinam_em_vez_de_o_ultimo_vencer() {
        use crate::history::{HistoryFilter, HistoryOutcome, HistoryScope};
        let store = corpus();
        let filtro = HistoryFilter {
            scope: HistoryScope::Session,
            outcome: Some(HistoryOutcome::Failed),
            since_ms: Some(4_500),
            min_duration_ms: None,
        };
        // Só `falhou` casa com os três ao mesmo tempo: sessão s2, código != 0 e
        // depois de 4 500.
        assert_eq!(
            filtered(&store, None, None, Some("s2"), &filtro),
            vec!["falhou"]
        );
    }

    fn history_count(store: &Store) -> i64 {
        let conn = store.conn.lock();
        conn.query_row("SELECT COUNT(*) FROM command_history", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn command_history_redacts_secrets_before_persisting() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command(
                "export TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
                Some("/repo"),
                1,
            ))
            .unwrap();

        let stored: String = {
            let conn = store.conn.lock();
            conn.query_row("SELECT command FROM command_history", [], |row| row.get(0))
                .unwrap()
        };
        assert!(!stored.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
        assert!(stored.contains("[REDACTED]"));
    }

    /// Um segredo digitado numa sessão INTEGRADA não chega ao disco.
    ///
    /// O que este teste acrescenta ao de cima não é a redação — é o caminho.
    /// Numa sessão integrada os bytes do shell remoto não chegam crus: vêm
    /// embrulhados em `%output`, com escape octal, e só existem depois do
    /// decodificador do transporte de controle. Se um dia o transporte passar a
    /// entregar a linha de comando por fora do `OscParser`/`Tracker`, a redação
    /// continua de pé no `insert_command` e não protege mais nada — é esse
    /// desvio que o teste pega.
    #[test]
    fn segredo_que_vem_pelo_transporte_de_controle_nao_chega_ao_historico() {
        use base64::Engine as _;
        const SEGREDO: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let digitado = format!("export TOKEN={SEGREDO}");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&digitado);

        // O fluxo como o tmux entrega: uma notificação por linha, ESC e BEL em
        // escape octal.
        let fluxo = format!(
            "%output %1 \\033]133;A\\007\\033]633;E;{b64}\\007\\033]133;C\\007\n\
             %output %1 TOKEN={SEGREDO}\\015\\012\n\
             %output %1 \\033]133;D;0\\007\n"
        );
        let mut decoder = crate::pty::tmux_control::ControlDecoder::new();
        let mut bytes = Vec::new();
        for evento in decoder.feed(fluxo.as_bytes()) {
            if let crate::pty::tmux_control::ControlEvent::Output(saida) = evento {
                bytes.extend_from_slice(&saida);
            }
        }
        assert!(
            String::from_utf8_lossy(&bytes).contains(SEGREDO),
            "o transporte tem de entregar os bytes originais: sem isto o teste \
             mediria o decodificador, não a redação"
        );

        let mut tracker = crate::history::Tracker::new("s1".into());
        let mut registro = None;
        for evento in crate::status::OscParser::new().feed(&bytes) {
            match evento {
                crate::status::ShellEvent::CommandLine(raw) => tracker.on_command_line(raw),
                crate::status::ShellEvent::CommandStart => tracker.on_start(1_000),
                crate::status::ShellEvent::CommandEnd(code) => {
                    registro = tracker.on_end(Some(code), 2_000, Some(std::path::Path::new("/srv")))
                }
                _ => {}
            }
        }
        let registro = registro.expect("o comando digitado no servidor vira registro");
        assert!(
            registro.command.contains(SEGREDO),
            "é o que o shell remoto reportou; a redação é do outro lado"
        );

        let store = Store::open_in_memory().unwrap();
        store.insert_command(&registro).unwrap();

        let gravado: String = {
            let conn = store.conn.lock();
            conn.query_row("SELECT command FROM command_history", [], |row| row.get(0))
                .unwrap()
        };
        assert!(
            !gravado.contains(SEGREDO),
            "o segredo atravessou o transporte e foi parar no disco: {gravado}"
        );
        assert!(gravado.contains("[REDACTED]"));
    }

    #[test]
    fn repeated_command_is_not_stored_twice_in_a_row() {
        let store = Store::open_in_memory().unwrap();
        store.insert_command(&command("ls", Some("/a"), 1)).unwrap();
        store.insert_command(&command("ls", Some("/a"), 2)).unwrap();
        store
            .insert_command(&command("pwd", Some("/a"), 3))
            .unwrap();
        store.insert_command(&command("ls", Some("/a"), 4)).unwrap();
        assert_eq!(history_count(&store), 3);
    }

    #[test]
    fn history_candidates_flag_directory_and_repo_scope() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("cargo test", Some("/repo/src"), 1))
            .unwrap();
        store
            .insert_command(&command("bun test", Some("/repo"), 2))
            .unwrap();
        store
            .insert_command(&command("brew upgrade", Some("/elsewhere"), 3))
            .unwrap();

        let found = store
            .history_candidates(None, Some("/repo/src"), Some("/repo"))
            .unwrap();
        let by = |cmd: &str| {
            found
                .iter()
                .find(|c| c.command == cmd)
                .unwrap_or_else(|| panic!("{cmd} ausente"))
                .clone()
        };
        assert!(by("cargo test").in_cwd);
        assert!(by("cargo test").in_repo);
        assert!(!by("bun test").in_cwd);
        assert!(by("bun test").in_repo, "cwd igual à raiz conta como repo");
        assert!(!by("brew upgrade").in_repo);
    }

    #[test]
    fn history_candidates_aggregate_uses_and_successes() {
        let store = Store::open_in_memory().unwrap();
        for at in 1..=3 {
            store
                .insert_command(&command("cargo test", Some("/repo"), at))
                .unwrap();
            store
                .insert_command(&command("pwd", Some("/repo"), at))
                .unwrap();
        }
        let mut failed = command("cargo test", Some("/repo"), 9);
        failed.exit_code = Some(101);
        store.insert_command(&failed).unwrap();

        let found = store.history_candidates(None, Some("/repo"), None).unwrap();
        let cargo = found.iter().find(|c| c.command == "cargo test").unwrap();
        assert_eq!(cargo.uses, 4);
        assert_eq!(cargo.successes, 3);
        assert_eq!(cargo.last_used_at_ms, 9);
    }

    /// Entrada sem exit code conta em `uses`, não em `known_exit_codes` — é o
    /// que separa "só falhou" de "não se sabe" na frecência.
    #[test]
    fn history_candidates_count_known_exit_codes() {
        let store = Store::open_in_memory().unwrap();
        // Alternando com outro comando: entradas iguais e consecutivas são
        // deduplicadas na escrita.
        store
            .insert_command(&command("deploy", Some("/repo"), 1))
            .unwrap();
        store
            .insert_command(&command("pwd", Some("/repo"), 2))
            .unwrap();
        let mut failed = command("deploy", Some("/repo"), 3);
        failed.exit_code = Some(101);
        store.insert_command(&failed).unwrap();
        store
            .insert_command(&command("pwd", Some("/repo"), 4))
            .unwrap();
        let mut unknown = command("deploy", Some("/repo"), 5);
        unknown.exit_code = None;
        store.insert_command(&unknown).unwrap();

        let found = store.history_candidates(None, Some("/repo"), None).unwrap();
        let deploy = found.iter().find(|c| c.command == "deploy").unwrap();
        assert_eq!(deploy.uses, 3);
        assert_eq!(deploy.successes, 1);
        assert_eq!(deploy.known_exit_codes, 2);
    }

    fn remaining_commands(store: &Store) -> Vec<String> {
        let conn = store.conn.lock();
        let mut stmt = conn
            .prepare("SELECT command FROM command_history ORDER BY started_at_ms")
            .unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows
    }

    #[test]
    fn eviction_keeps_the_newest_by_time() {
        let store = Store::open_in_memory().unwrap();
        for at in 1..=4 {
            store
                .insert_command(&command(&format!("cmd{at}"), None, at))
                .unwrap();
        }
        evict_command_history(&store.conn.lock(), 2).unwrap();
        assert_eq!(remaining_commands(&store), vec!["cmd3", "cmd4"]);
    }

    /// O caso do import: entrada com data velha entra por último, logo com `id`
    /// maior. Cortar por `id` apagaria o comando vivo e guardaria o importado.
    #[test]
    fn eviction_drops_the_late_inserted_old_entry_not_the_live_one() {
        let store = Store::open_in_memory().unwrap();
        store.insert_command(&command("vivo", None, 100)).unwrap();
        store
            .insert_command(&command("importado", None, 1))
            .unwrap();
        evict_command_history(&store.conn.lock(), 1).unwrap();
        assert_eq!(remaining_commands(&store), vec!["vivo"]);
    }

    #[test]
    fn command_history_cap_fits_an_imported_history() {
        assert_eq!(COMMAND_HISTORY_CAP, 100_000);
    }

    /// Sem o filtro em SQL, o corte de `HISTORY_CANDIDATES` é por recência e o
    /// comando importado — data velha — nunca chega ao fuzzy.
    #[test]
    fn query_reaches_a_command_older_than_the_recent_window() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("deploy-legacy", None, 1))
            .unwrap();
        for at in 0..HISTORY_CANDIDATES {
            store
                .insert_command(&command(&format!("recente{at}"), None, 1_000 + at))
                .unwrap();
        }

        let sem_query = store.history_candidates(None, None, None).unwrap();
        assert!(!sem_query.iter().any(|c| c.command == "deploy-legacy"));

        let com_query = store
            .history_candidates(Some("deploy-legacy"), None, None)
            .unwrap();
        assert!(com_query.iter().any(|c| c.command == "deploy-legacy"));
    }

    fn imported(command: &str, at: i64) -> crate::history::import::ImportRow {
        use crate::history::import::{import_key, source::ImportSource, ImportRow};
        ImportRow {
            command: command.into(),
            started_at_ms: at,
            duration_ms: None,
            import_key: import_key(ImportSource::Zsh, command, at),
        }
    }

    #[test]
    fn an_imported_batch_lands_with_command_date_and_key() {
        let store = Store::open_in_memory().unwrap();
        let inserted = store
            .insert_imported_batch(&[imported("cargo test", 7_000)])
            .unwrap();
        assert_eq!(inserted, 1);

        let found = store
            .history_candidates(Some("cargo test"), None, None)
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].last_used_at_ms, 7_000);
        // Sem exit code: é o que a frecência trata como desconhecido.
        assert_eq!(found[0].known_exit_codes, 0);
    }

    /// Reimportar é o caso normal, não a exceção: o usuário roda de novo semanas
    /// depois para pegar o que digitou fora do TYBA nesse meio-tempo.
    #[test]
    fn importing_the_same_batch_twice_does_not_duplicate() {
        let store = Store::open_in_memory().unwrap();
        let batch = [imported("cargo test", 7_000), imported("pwd", 8_000)];
        assert_eq!(store.insert_imported_batch(&batch).unwrap(), 2);
        assert_eq!(store.insert_imported_batch(&batch).unwrap(), 0);
        assert_eq!(history_count(&store), 2);
    }

    /// O índice é UNIQUE e a linha viva tem chave nula. No SQLite NULL não
    /// colide com NULL, então a captura ao vivo não é afetada.
    #[test]
    fn live_rows_have_no_key_and_never_collide() {
        let store = Store::open_in_memory().unwrap();
        store.insert_command(&command("ls", None, 1)).unwrap();
        store.insert_command(&command("pwd", None, 2)).unwrap();
        store.insert_command(&command("ls", None, 3)).unwrap();
        assert_eq!(history_count(&store), 3);
    }

    /// Entrada importada não tem `cwd`, então não pertence a repo nenhum:
    /// limpar o histórico de um repositório não pode levá-la junto.
    #[test]
    fn clearing_a_repo_keeps_imported_entries_that_have_no_cwd() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("dentro do repo", Some("/repo/src"), 1))
            .unwrap();
        store
            .insert_imported_batch(&[imported("importado", 2)])
            .unwrap();

        store.clear_command_history(Some("/repo")).unwrap();
        assert_eq!(remaining_commands(&store), vec!["importado"]);

        store.clear_command_history(None).unwrap();
        assert_eq!(history_count(&store), 0);
    }

    #[test]
    fn the_migration_runs_twice_without_failing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.sqlite");
        let first = Store::open(&path).unwrap();
        first
            .insert_imported_batch(&[imported("cargo test", 7_000)])
            .unwrap();
        drop(first);

        let second = Store::open(&path).unwrap();
        assert_eq!(history_count(&second), 1);
        assert_eq!(
            second
                .insert_imported_batch(&[imported("cargo test", 7_000)])
                .unwrap(),
            0
        );
    }

    /// A lista sem busca agrega só a janela recente; a busca com query, não.
    #[test]
    fn the_recent_window_bounds_the_list_without_a_query() {
        let store = Store::open_in_memory().unwrap();
        for at in 1..=3 {
            store
                .insert_command(&command(&format!("cmd{at}"), None, at))
                .unwrap();
        }
        let conn = store.conn.lock();

        let recentes =
            history_candidates_in(&conn, None, None, None, None, None, &Default::default(), 2)
                .unwrap();
        let nomes: Vec<&str> = recentes.iter().map(|c| c.command.as_str()).collect();
        assert_eq!(nomes, vec!["cmd3", "cmd2"]);

        let buscado = history_candidates_in(
            &conn,
            Some("cmd1"),
            None,
            None,
            None,
            None,
            &Default::default(),
            2,
        )
        .unwrap();
        assert_eq!(buscado.len(), 1);
        assert_eq!(buscado[0].command, "cmd1");
    }

    /// O filtro roda antes do fuzzy, então precisa aceitar o que o fuzzy aceita:
    /// os caracteres em ordem, não a substring.
    #[test]
    fn query_matches_the_same_subsequence_the_fuzzy_would() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("cargo test", None, 1))
            .unwrap();

        let found = store.history_candidates(Some("cgt"), None, None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "cargo test");
    }

    #[test]
    fn query_wildcards_are_escaped() {
        let store = Store::open_in_memory().unwrap();
        store.insert_command(&command("axb", None, 1)).unwrap();

        let found = store.history_candidates(Some("a_b"), None, None).unwrap();
        assert!(found.is_empty());
    }

    #[test]
    fn repo_scope_does_not_leak_through_like_wildcards() {
        // `_` é curinga no LIKE: sem escapar, `/tmp/a_b` casaria com `/tmp/axb`.
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("intruso", Some("/tmp/axb/sub"), 1))
            .unwrap();
        let found = store
            .history_candidates(None, None, Some("/tmp/a_b"))
            .unwrap();
        assert!(!found.iter().any(|c| c.in_repo));
    }

    #[test]
    fn clear_by_repo_keeps_the_rest() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_command(&command("dentro", Some("/repo/src"), 1))
            .unwrap();
        store
            .insert_command(&command("fora", Some("/outro"), 2))
            .unwrap();
        store.clear_command_history(Some("/repo")).unwrap();

        let found = store.history_candidates(None, None, None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "fora");

        store.clear_command_history(None).unwrap();
        assert_eq!(history_count(&store), 0);
    }

    fn block(session: &str, command: &str, lines: usize) -> crate::blocks::Block {
        crate::blocks::Block {
            id: 0,
            session_id: session.into(),
            command: command.into(),
            exit_code: Some(0),
            alt_screen: false,
            cwd: None,
            started_at_ms: 1,
            finished_at_ms: 2,
            lines: (0..lines)
                .map(|i| crate::blocks::LogicalLine {
                    text: format!("linha {i}"),
                    runs: Vec::new(),
                })
                .collect(),
            truncated: 0,
        }
    }

    #[test]
    fn block_id_seed_skips_ids_of_dropped_blocks() {
        // Sessão fechada apaga os blocos dela, mas o AUTOINCREMENT não reusa
        // os ids: o próximo rowid é 4, não 2. Semear o id vivo pelo MAX(id)
        // dava 2, e a recarga desenhava o bloco duas vezes.
        let store = Store::open_in_memory().unwrap();
        store.insert_block(&block("s1", "fica", 1)).unwrap();
        store.insert_block(&block("s2", "some", 1)).unwrap();
        store.insert_block(&block("s2", "some", 1)).unwrap();
        store.drop_blocks("s2").unwrap();
        assert_eq!(store.max_block_id().unwrap(), 3);
        store.insert_block(&block("s1", "novo", 1)).unwrap();
        let ids: Vec<u64> = store
            .list_blocks("s1", 10)
            .unwrap()
            .iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(ids, vec![1, 4]);
    }

    #[test]
    fn block_round_trip_keeps_reading_order() {
        let store = Store::open_in_memory().unwrap();
        store.insert_block(&block("s1", "primeiro", 1)).unwrap();
        store.insert_block(&block("s1", "segundo", 2)).unwrap();
        store.insert_block(&block("s2", "outra sessão", 1)).unwrap();

        let found = store.list_blocks("s1", 100).unwrap();
        assert_eq!(
            found.iter().map(|b| b.command.as_str()).collect::<Vec<_>>(),
            vec!["primeiro", "segundo"],
            "do mais antigo para o mais novo, como se lê"
        );
        assert_eq!(found[1].lines.len(), 2);
        assert_eq!(store.list_blocks("s2", 100).unwrap().len(), 1);
    }

    #[test]
    fn block_retention_prunes_the_oldest_by_count() {
        let store = Store::open_in_memory().unwrap();
        for i in 0..(BLOCK_CAP_COUNT + 5) {
            store
                .insert_block(&block("s1", &format!("cmd{i}"), 1))
                .unwrap();
        }
        let found = store.list_blocks("s1", 5_000).unwrap();
        assert_eq!(found.len() as i64, BLOCK_CAP_COUNT);
        assert_eq!(found[0].command, "cmd5", "os mais antigos é que saem");
    }

    #[test]
    fn block_of_unknown_version_is_ignored_not_fatal() {
        // Bloco gravado por uma versão futura do TYBA não pode derrubar a
        // sessão de quem voltou para uma versão antiga.
        let store = Store::open_in_memory().unwrap();
        store.insert_block(&block("s1", "atual", 1)).unwrap();
        {
            let conn = store.conn.lock();
            conn.execute(
                "INSERT INTO block (session_id, version, command, exit_code,
                     started_at_ms, finished_at_ms, truncated, bytes, lines)
                 VALUES ('s1', 999, 'do futuro', 0, 1, 2, 0, 10, 'formato-que-nao-existe')",
                [],
            )
            .unwrap();
        }
        let found = store.list_blocks("s1", 100).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "atual");
    }

    #[test]
    fn a_full_screen_app_still_leaves_a_block_behind() {
        // `bat`, `vim`, `htop`: a saída é a tela de um programa e não se guarda,
        // mas o comando foi executado — sumir com ele apaga do registro algo que
        // a pessoa fez.
        let store = Store::open_in_memory().unwrap();
        let mut tui = block("s1", "bat README.md", 0);
        tui.alt_screen = true;
        store.insert_block(&tui).unwrap();

        let found = store.list_blocks("s1", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "bat README.md");
        assert!(
            found[0].alt_screen,
            "o bloco precisa dizer por que está vazio"
        );
        assert!(found[0].lines.is_empty());
    }

    #[test]
    fn discarding_a_session_takes_its_blocks_and_checkpoint_along() {
        // Descartar a sessão é o gesto de fazer a saída dela sumir. Bloco e
        // checkpoint não têm FK; sem isto ficariam no disco até a retenção.
        let store = Store::open_in_memory().unwrap();
        let doomed = Uuid::new_v4();
        let other = Uuid::new_v4();
        store
            .insert_block(&block(&doomed.to_string(), "a", 1))
            .unwrap();
        store
            .insert_block(&block(&other.to_string(), "b", 1))
            .unwrap();
        store
            .save_checkpoint(
                &doomed.to_string(),
                "cargo build",
                10,
                80,
                24,
                &text(&["x"]),
                0,
            )
            .unwrap();
        store
            .save_checkpoint(
                &other.to_string(),
                "cargo test",
                10,
                80,
                24,
                &text(&["y"]),
                0,
            )
            .unwrap();

        store.remove_session(doomed).unwrap();

        assert!(store
            .list_blocks(&doomed.to_string(), 10)
            .unwrap()
            .is_empty());
        assert_eq!(store.list_blocks(&other.to_string(), 10).unwrap().len(), 1);
        // O checkpoint da descartada some; o da outra ainda vira bloco no boot.
        assert_eq!(store.drain_checkpoints().unwrap(), 1);
        assert_eq!(
            store.list_blocks(&other.to_string(), 10).unwrap().len(),
            2,
            "o checkpoint sobrevivente é o da sessão que ficou"
        );
    }

    #[test]
    fn orphan_checkpoint_becomes_an_unfinished_block_on_boot() {
        // O app morreu no meio de um comando longo: a saída não pode sumir.
        let store = Store::open_in_memory().unwrap();
        store
            .save_checkpoint(
                "s1",
                "cargo build",
                10,
                80,
                24,
                &text(&["Compiling tyba"]),
                0,
            )
            .unwrap();

        assert_eq!(store.drain_checkpoints().unwrap(), 1);
        let found = store.list_blocks("s1", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].command, "cargo build");
        assert_eq!(found[0].exit_code, None, "não terminou, e o bloco diz isso");
        assert_eq!(found[0].lines[0].text, "Compiling tyba");

        // Consumido: reabrir de novo não duplica o bloco.
        assert_eq!(store.drain_checkpoints().unwrap(), 0);
        assert_eq!(store.list_blocks("s1", 10).unwrap().len(), 1);
    }

    /// D4: o checkpoint de uma sessão que ainda vive no daemon fica fora do
    /// dreno do boot — a hora dele é a do bloco que o replay refaz.
    #[test]
    fn the_boot_drain_can_leave_a_session_checkpoint_for_later() {
        let store = Store::open_in_memory().unwrap();
        for (id, started) in [("morta", 10), ("viva", 20)] {
            store
                .save_checkpoint(id, "sleep 60", started, 80, 24, &text(&["x"]), 0)
                .unwrap();
        }

        assert_eq!(store.drain_checkpoints_where(|id| id != "viva").unwrap(), 1);
        assert_eq!(store.list_blocks("morta", 10).unwrap().len(), 1);
        assert!(store.list_blocks("viva", 10).unwrap().is_empty());
        assert_eq!(store.checkpoint_started_at("morta").unwrap(), None);
        assert_eq!(store.checkpoint_started_at("viva").unwrap(), Some(20));

        // O religar falhou: o dreno dela é o de sempre, bloco "sem fim".
        assert_eq!(store.drain_checkpoints_where(|id| id == "viva").unwrap(), 1);
        assert_eq!(store.list_blocks("viva", 10).unwrap()[0].exit_code, None);
    }

    fn text(lines: &[&str]) -> Vec<crate::blocks::LogicalLine> {
        lines
            .iter()
            .map(|t| crate::blocks::LogicalLine {
                text: t.to_string(),
                runs: Vec::new(),
            })
            .collect()
    }

    /// `cat id_rsa` sintético: o corpo da chave chega em linhas próprias, e
    /// nenhum dos dois formatos do dreno pode devolvê-lo ao bloco.
    #[test]
    fn drained_checkpoint_never_keeps_a_pem_body() {
        let body = "Zm9vYmFy".repeat(8);
        let begin = format!("-----BEGIN {}-----", "RSA PRIVATE KEY");
        let raw = format!("{begin}\r\n{body}\r\n{body}\r\n");
        let store = Store::open_in_memory().unwrap();
        // Legado: byte cru do PTY.
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO block_checkpoint
                     (session_id, command, started_at_ms, cols, rows, bytes)
                 VALUES ('s1', 'cat id_rsa', 10, 80, 24, ?1)",
                params![raw.as_bytes()],
            )
            .unwrap();
        // JSON novo com linhas que (por hipótese) chegaram sem redação.
        store
            .save_checkpoint(
                "s2",
                "cat id_rsa",
                10,
                80,
                24,
                &text(&[&begin, &body, &body]),
                0,
            )
            .unwrap();

        assert_eq!(store.drain_checkpoints().unwrap(), 2);
        for session in ["s1", "s2"] {
            let found = store.list_blocks(session, 10).unwrap();
            assert_eq!(found.len(), 1, "{session}");
            for line in &found[0].lines {
                assert!(!line.text.contains(&body), "{session}: {}", line.text);
            }
        }
    }

    #[test]
    fn legacy_raw_checkpoint_is_redacted_on_drain() {
        // Checkpoint gravado antes da correção: o byte cru do PTY, com o
        // segredo dentro. O dreno monta o bloco sem passar pelo `build`, e era
        // por aí que o segredo chegava em claro à tabela `block`. Sintético: só
        // tem a forma de uma chave.
        let secret = format!("sk-{}", "FAKE0".repeat(5));
        let command = format!("OPENAI_KEY={secret} ./deploy.sh");
        let bytes = format!("token: \x1b[31m{secret}\x1b[0m\r\nok\r\n");
        let store = Store::open_in_memory().unwrap();
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO block_checkpoint
                     (session_id, command, started_at_ms, cols, rows, bytes)
                 VALUES ('s1', ?1, 10, 80, 24, ?2)",
                params![command, bytes.as_bytes()],
            )
            .unwrap();

        assert_eq!(store.drain_checkpoints().unwrap(), 1);
        let found = store.list_blocks("s1", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert!(!found[0].command.contains(&secret), "{}", found[0].command);
        for line in &found[0].lines {
            assert!(!line.text.contains(&secret), "{}", line.text);
        }
        assert_eq!(found[0].lines[1].text, "ok", "o resto da saída fica");
    }

    #[test]
    fn checkpoint_keeps_color_and_cut_count_through_the_drain() {
        // "N linhas cortadas" é contrato do bloco (ficaram + cortadas ==
        // entraram), e o dreno já não tem os bytes para recontar.
        let colored = vec![crate::blocks::LogicalLine {
            text: "Compiling".into(),
            runs: vec![crate::blocks::StyleRun {
                start_utf16: 0,
                end_utf16: 9,
                fg: crate::blocks::Color::Idx(2),
                bg: crate::blocks::Color::Default,
                bold: true,
                italic: false,
                underline: false,
            }],
        }];
        let store = Store::open_in_memory().unwrap();
        store
            .save_checkpoint("s1", "cargo build", 10, 80, 24, &colored, 42)
            .unwrap();
        store.drain_checkpoints().unwrap();
        let found = store.list_blocks("s1", 10).unwrap();
        assert_eq!(found[0].lines, colored);
        assert_eq!(found[0].truncated, 42);
    }

    #[test]
    fn deleted_rows_are_zeroed_on_disk() {
        // Sem `secure_delete`, o `DELETE` do checkpoint só marca a página como
        // livre e os bytes seguem legíveis no arquivo.
        let store = Store::open_in_memory().unwrap();
        let on: i64 = store
            .conn
            .lock()
            .query_row("PRAGMA secure_delete", [], |row| row.get(0))
            .unwrap();
        assert_eq!(on, 1);
    }

    /// Algum arquivo do diretório (banco, WAL, SHM) contém `needle`?
    fn dir_contains(dir: &Path, needle: &str) -> bool {
        std::fs::read_dir(dir).unwrap().any(|entry| {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap_or_default();
            bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
        })
    }

    /// Banco gravado por uma versão antiga: bloco com segredo em claro no
    /// comando e nas linhas (chave PEM linha a linha), histórico idem, e o byte
    /// cru de um checkpoint apagado antes do `secure_delete`. Tudo sintético,
    /// montado em runtime.
    #[test]
    fn legacy_redaction_scrubs_rows_and_file_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let sk = format!("sk-{}", "FAKE0".repeat(5));
        let akia = format!("AKIA{}", "FAKE".repeat(4));
        let ghp = format!("ghp_{}", "FAKE0".repeat(5));
        let body = "TYBAfakeKEYbody0".repeat(4);
        let begin = format!("-----BEGIN {}-----", "RSA PRIVATE KEY");
        let end = format!("-----END {}-----", "RSA PRIVATE KEY");
        let colored = crate::blocks::LogicalLine {
            text: "Compiling".into(),
            runs: vec![crate::blocks::StyleRun {
                start_utf16: 0,
                end_utf16: 9,
                fg: crate::blocks::Color::Idx(2),
                bg: crate::blocks::Color::Default,
                bold: true,
                italic: false,
                underline: false,
            }],
        };
        let mut lines = vec![colored.clone()];
        lines.extend(text(&[
            &format!("token: {akia}"),
            &begin,
            &body,
            &body,
            &end,
            "ok",
        ]));

        {
            let store = Store::open(&path).unwrap();
            {
                let conn = store.conn.lock();
                // O que versões antigas faziam: DELETE sem zerar.
                conn.pragma_update(None, "secure_delete", "OFF").unwrap();
                conn.execute(
                    "INSERT INTO block_checkpoint
                         (session_id, command, started_at_ms, cols, rows, bytes)
                     VALUES ('s0', 'env', 10, 80, 24, ?1)",
                    params![format!("GH={ghp}\r\n").as_bytes()],
                )
                .unwrap();
                conn.execute("DELETE FROM block_checkpoint", []).unwrap();
                conn.pragma_update(None, "secure_delete", "ON").unwrap();
                conn.execute(
                    "INSERT INTO command_history (command, started_at_ms)
                     VALUES (?1, 1)",
                    params![format!("export OPENAI={sk}")],
                )
                .unwrap();
            }
            // `insert_block` não redige (quem redige é o `build`): é o
            // formato exato que o dreno antigo gravava.
            store
                .insert_block(&crate::blocks::Block {
                    id: 0,
                    session_id: "s1".into(),
                    command: format!("OPENAI={sk} ./deploy.sh"),
                    exit_code: None,
                    cwd: None,
                    started_at_ms: 10,
                    finished_at_ms: 10,
                    lines: lines.clone(),
                    truncated: 0,
                    alt_screen: false,
                })
                .unwrap();
            store.checkpoint_truncate();
            for secret in [&sk, &akia, &ghp, &body] {
                assert!(dir_contains(dir.path(), secret), "pré-condição: {secret}");
            }

            assert_eq!(store.redact_legacy_once().unwrap(), Some(3));
            store.checkpoint_truncate();

            let found = store.list_blocks("s1", 10).unwrap();
            assert_eq!(found.len(), 1, "o bloco continua legível");
            assert!(!found[0].command.contains(&sk), "{}", found[0].command);
            assert_eq!(found[0].lines.len(), lines.len());
            assert_eq!(found[0].lines[0], colored, "linha limpa mantém a cor");
            assert_eq!(found[0].lines[6].text, "ok");
            for line in &found[0].lines {
                assert!(!line.text.contains(&akia), "{}", line.text);
                assert!(!line.text.contains(&body), "{}", line.text);
            }
            for secret in [&sk, &akia, &ghp, &body] {
                assert!(!dir_contains(dir.path(), secret), "ficou no arquivo");
            }
            assert!(dir_contains(dir.path(), "Compiling"));

            assert_eq!(store.redact_legacy_once().unwrap(), None);
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.redact_legacy_once().unwrap(),
            None,
            "uma vez por banco"
        );
    }

    fn legacy_history_row(store: &Store, command: &str, at: i64, key: Option<&str>) {
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO command_history (command, started_at_ms, import_key)
                 VALUES (?1, ?2, ?3)",
                params![command, at, key],
            )
            .unwrap();
    }

    fn history_rows(store: &Store) -> Vec<(String, i64, Option<String>)> {
        let conn = store.conn.lock();
        let mut stmt = conn
            .prepare("SELECT command, started_at_ms, import_key FROM command_history ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows
    }

    /// A chave de import era hash do comando COM a senha: recalculada sobre o
    /// comando redigido, e a linha que passa a colidir é a mesma entrada
    /// importada duas vezes — sai.
    #[test]
    fn legacy_redaction_rekeys_imported_history() {
        use crate::history::import::{import_key, source::ImportSource};
        let store = Store::open_in_memory().unwrap();
        let raw = format!("export K=sk-{}", "FAKE0".repeat(5));
        let clean = "export K=[REDACTED]";
        let raw_key_1 = import_key(ImportSource::Zsh, &raw, 1);
        let raw_key_2 = import_key(ImportSource::Zsh, &raw, 2);
        // Importada antes do padrão existir, e reimportada depois.
        legacy_history_row(&store, &raw, 1, Some(&raw_key_1));
        legacy_history_row(
            &store,
            clean,
            1,
            Some(&import_key(ImportSource::Zsh, clean, 1)),
        );
        legacy_history_row(&store, &raw, 2, Some(&raw_key_2));

        assert_eq!(store.redact_legacy_once().unwrap(), Some(2));
        assert_eq!(
            history_rows(&store),
            vec![
                (
                    clean.to_string(),
                    1,
                    Some(import_key(ImportSource::Zsh, clean, 1))
                ),
                (
                    clean.to_string(),
                    2,
                    Some(import_key(ImportSource::Zsh, clean, 2))
                ),
            ]
        );
    }

    #[test]
    fn legacy_redaction_covers_the_session_title() {
        let store = Store::open_in_memory().unwrap();
        let s = sample("zsh");
        store.upsert_session(&s).unwrap();
        let sk = format!("sk-{}", "FAKE0".repeat(5));
        store
            .conn
            .lock()
            .execute("UPDATE sessions SET title = ?1", params![format!("K={sk}")])
            .unwrap();
        assert_eq!(store.redact_legacy_once().unwrap(), Some(1));
        assert_eq!(store.load_sessions().unwrap()[0].title, "K=[REDACTED]");
    }

    /// `VACUUM` que falhou não refaz a varredura: só ele é retentado.
    #[test]
    fn a_pending_vacuum_is_retried_alone() {
        let store = Store::open_in_memory().unwrap();
        store.set_setting(LEGACY_REDACTION_KEY, "1").unwrap();
        // Linha que a varredura mudaria: se ela rodasse de novo, mudaria.
        let raw = format!("K=sk-{}", "FAKE0".repeat(5));
        legacy_history_row(&store, &raw, 1, None);

        assert_eq!(store.redact_legacy_once().unwrap(), Some(0));
        assert_eq!(history_rows(&store)[0].0, raw);
        assert_eq!(
            store.get_setting(LEGACY_VACUUM_KEY).unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(store.redact_legacy_once().unwrap(), None);
    }

    /// Banco degradado sem uma das colunas: a coluna é pulada, o resto roda.
    #[test]
    fn legacy_redaction_skips_a_missing_column() {
        let store = Store::open_in_memory().unwrap();
        store
            .conn
            .lock()
            .execute_batch(
                // O índice único prende `import_key`; sai antes.
                "ALTER TABLE notification DROP COLUMN detail;
                 DROP INDEX command_history_import_key;
                 ALTER TABLE command_history DROP COLUMN import_key;",
            )
            .unwrap();
        let raw = format!("K=sk-{}", "FAKE0".repeat(5));
        legacy_history_row_without_key(&store, &raw);

        assert_eq!(store.redact_legacy_once().unwrap(), Some(1));
        assert_eq!(command_of_first_history_row(&store), "K=[REDACTED]");
    }

    fn legacy_history_row_without_key(store: &Store, command: &str) {
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO command_history (command, started_at_ms) VALUES (?1, 1)",
                params![command],
            )
            .unwrap();
    }

    fn command_of_first_history_row(store: &Store) -> String {
        store
            .conn
            .lock()
            .query_row("SELECT command FROM command_history", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn checkpoint_is_one_row_per_session_always_replaced() {
        let store = Store::open_in_memory().unwrap();
        store
            .save_checkpoint("s1", "cmd", 1, 80, 24, &text(&["antes"]), 0)
            .unwrap();
        store
            .save_checkpoint("s1", "cmd", 1, 80, 24, &text(&["depois"]), 0)
            .unwrap();
        store.drain_checkpoints().unwrap();
        let found = store.list_blocks("s1", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lines[0].text, "depois");
    }

    #[test]
    fn finished_command_leaves_no_checkpoint_behind() {
        let store = Store::open_in_memory().unwrap();
        store
            .save_checkpoint("s1", "cmd", 1, 80, 24, &text(&["parcial"]), 0)
            .unwrap();
        store.clear_checkpoint("s1").unwrap();
        assert_eq!(store.drain_checkpoints().unwrap(), 0);
    }

    #[test]
    fn snippet_round_trip_and_delete() {
        let store = Store::open_in_memory().unwrap();
        let snippet = crate::snippet::Snippet {
            id: "s-1".into(),
            name: "deploy".into(),
            command: "deploy {{env}}".into(),
            description: Some("sobe".into()),
            tags: vec!["ops".into(), "ci".into()],
            source: crate::snippet::Source::Local,
        };
        store.save_snippet(&snippet).unwrap();
        assert_eq!(store.list_snippets().unwrap(), vec![snippet.clone()]);

        let renamed = crate::snippet::Snippet {
            name: "deploy prod".into(),
            ..snippet.clone()
        };
        store.save_snippet(&renamed).unwrap();
        let listed = store.list_snippets().unwrap();
        assert_eq!(listed.len(), 1, "mesmo id não duplica");
        assert_eq!(listed[0].name, "deploy prod");
        assert_eq!(listed[0].tags, vec!["ops", "ci"]);

        store.delete_snippet("s-1").unwrap();
        assert!(store.list_snippets().unwrap().is_empty());
    }

    #[test]
    fn snippet_invite_refusal_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let sig = "GET api.exemplo.dev/v1/pedidos/:id";
        assert!(!store.snippet_invite_refused(sig).unwrap());
        store.refuse_snippet_invite(sig).unwrap();
        store.refuse_snippet_invite(sig).unwrap();
        assert!(store.snippet_invite_refused(sig).unwrap());
        assert_eq!(store.list_snippet_invite_refusals().unwrap(), vec![sig]);
        store.delete_snippet_invite_refusal(sig).unwrap();
        assert!(!store.snippet_invite_refused(sig).unwrap());
    }

    #[test]
    fn curl_history_before_skips_later_and_other_commands() {
        let store = Store::open_in_memory().unwrap();
        for (cmd, at) in [
            ("curl https://api.exemplo.dev/a", 10),
            ("ls", 20),
            ("curl https://api.exemplo.dev/b", 30),
        ] {
            store.insert_command(&command(cmd, None, at)).unwrap();
        }
        assert_eq!(
            store.curl_history_before(30, 10).unwrap(),
            vec!["curl https://api.exemplo.dev/a"]
        );
    }

    #[test]
    fn orbit_graph_round_trip_keeps_consent_and_hash() {
        use crate::orbit::{
            Edge, EdgeKind, Graph, Node, NodeKind, OutputKind, Position, Runner, Size,
        };
        let store = Store::open_in_memory().unwrap();
        let graph = Graph {
            groups: Vec::new(),
            id: "g-1".into(),
            name: "revisão".into(),
            dir: "/tmp/repo".into(),
            nodes: vec![
                Node {
                    id: "a".into(),
                    title: "Claude".into(),
                    kind: NodeKind::Agent {
                        runner: Runner::Claude,
                        role: "autor".into(),
                        prompt: "corrija {{alvo}}".into(),
                        dir: String::new(),
                        no_create: false,
                    },
                    position: Position { x: 10.0, y: 20.5 },
                    size: Size { w: 480.0, h: 320.0 },
                },
                Node {
                    id: "p".into(),
                    title: "Testes".into(),
                    kind: NodeKind::Process {
                        command: "cargo test".into(),
                        output: OutputKind::Log,
                        file: None,
                        dir: String::new(),
                    },
                    position: Position { x: 600.0, y: 20.0 },
                    size: Size { w: 480.0, h: 320.0 },
                },
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: "a".into(),
                to: "p".into(),
                kind: EdgeKind::Diff,
            }],
            variables: [("alvo".to_string(), "parser".to_string())].into(),
            secrets: Default::default(),
        };
        assert!(store.get_orbit_graph("g-1").unwrap().is_none());

        store
            .save_orbit_graph(&graph, false, Some("hash-importado"))
            .unwrap();
        let got = store.get_orbit_graph("g-1").unwrap().unwrap();
        assert_eq!(got.value, graph);
        assert!(!got.consented);
        assert_eq!(got.imported_hash.as_deref(), Some("hash-importado"));

        // O dono edita e salva: consente, mas a origem importada fica.
        let edited = Graph {
            name: "revisão 2".into(),
            ..graph.clone()
        };
        store.save_orbit_graph(&edited, true, None).unwrap();
        let got = store.get_orbit_graph("g-1").unwrap().unwrap();
        assert_eq!(got.value, edited);
        assert!(got.consented);
        assert_eq!(got.imported_hash.as_deref(), Some("hash-importado"));
        assert_eq!(store.list_orbit_graphs().unwrap(), vec![edited]);

        store.delete_orbit_graph("g-1").unwrap();
        assert!(store.list_orbit_graphs().unwrap().is_empty());
    }

    /// Valor de variável secreta nunca chega ao banco, nem por um grafo que
    /// o traga preenchido: só o nome em `secrets`.
    #[test]
    fn orbit_graph_secret_value_never_reaches_sqlite() {
        let store = Store::open_in_memory().unwrap();
        // Fixture sintética.
        let fake = "fixture-db-secret-Rr51Pq";
        let mut graph: crate::orbit::Graph = serde_json::from_value(serde_json::json!({
            "id": "g-s", "name": "s", "dir": "/tmp",
            "variables": {"TOKEN": fake, "PORT": "3000"},
            "secrets": ["TOKEN"]
        }))
        .unwrap();
        store.save_orbit_graph(&graph, true, None).unwrap();
        let body: String = store
            .conn
            .lock()
            .query_row(
                "SELECT body_json FROM orbit_graph WHERE id = 'g-s'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!body.contains(fake), "{body}");
        let saved = store.get_orbit_graph("g-s").unwrap().unwrap().value;
        assert_eq!(saved.variables["TOKEN"], "");
        assert_eq!(saved.variables["PORT"], "3000");
        assert!(saved.secrets.contains("TOKEN"));
        // Quem chamou fica com o grafo dele intacto (a cópia é que é limpa).
        graph.variables.remove("PORT");
        assert_eq!(graph.variables["TOKEN"], fake);
    }

    #[test]
    fn orbit_runs_keep_the_newest_and_prune_the_rest() {
        use crate::orbit::run::{Run, RunStatus};
        let store = Store::open_in_memory().unwrap();
        let run = |id: &str, graph: &str, at: u64| Run {
            id: id.into(),
            graph_id: graph.into(),
            started_at: at,
            finished_at: None,
            status: RunStatus::Running,
            nodes: Default::default(),
            version: 1,
            test: false,
            live_agents: Vec::new(),
            settled: false,
            paused_ms: 0,
            created: Vec::new(),
            plans: Vec::new(),
            number: 0,
            terminals: Vec::new(),
            legacy_stale_vars: Vec::new(),
            waiting_you: Vec::new(),
            resumed: false,
        };
        for i in 0..5u64 {
            store
                .save_orbit_run(&run(&format!("r{i}"), "g-1", i))
                .unwrap();
        }
        store.save_orbit_run(&run("outro", "g-2", 0)).unwrap();

        let mut done = run("r4", "g-1", 4);
        done.status = RunStatus::Done;
        done.finished_at = Some(9);
        done.version = 2;
        store.save_orbit_run(&done).unwrap();
        assert_eq!(store.get_orbit_run("r4").unwrap(), Some(done));

        let mut pruned = store
            .prune_orbit_runs("g-1", 3, &Default::default())
            .unwrap();
        pruned.sort();
        assert_eq!(pruned, vec!["r0".to_string(), "r1".to_string()]);
        let left: Vec<String> = store
            .list_orbit_runs("g-1", 20)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(left, vec!["r4", "r3", "r2"]);
        assert!(store.get_orbit_run("outro").unwrap().is_some());
    }

    #[test]
    fn orbit_run_older_snapshot_does_not_overwrite_newer() {
        use crate::orbit::run::{Run, RunStatus};
        let store = Store::open_in_memory().unwrap();
        let snap = |version: u64, status: RunStatus| Run {
            id: "r".into(),
            graph_id: "g".into(),
            started_at: 1,
            finished_at: (status != RunStatus::Running).then_some(2),
            status,
            nodes: Default::default(),
            version,
            test: false,
            live_agents: Vec::new(),
            settled: false,
            paused_ms: 0,
            created: Vec::new(),
            plans: Vec::new(),
            number: 0,
            terminals: Vec::new(),
            legacy_stale_vars: Vec::new(),
            waiting_you: Vec::new(),
            resumed: false,
        };
        store.save_orbit_run(&snap(1, RunStatus::Running)).unwrap();
        store.save_orbit_run(&snap(3, RunStatus::Done)).unwrap();
        // O retrato 2 foi publicado depois do 3 (fora do lock): fica o 3.
        store.save_orbit_run(&snap(2, RunStatus::Running)).unwrap();
        let got = store.get_orbit_run("r").unwrap().unwrap();
        assert_eq!(got.status, RunStatus::Done);
        assert_eq!(got.version, 3);
    }

    #[test]
    fn orbit_prune_keeps_protected_runs_and_ignores_test_runs() {
        use crate::orbit::run::{Run, RunStatus};
        let store = Store::open_in_memory().unwrap();
        let run = |id: &str, at: u64, test: bool| Run {
            id: id.into(),
            graph_id: "g".into(),
            started_at: at,
            finished_at: Some(at),
            status: RunStatus::Done,
            nodes: Default::default(),
            version: 1,
            test,
            live_agents: Vec::new(),
            settled: false,
            paused_ms: 0,
            created: Vec::new(),
            plans: Vec::new(),
            number: 0,
            terminals: Vec::new(),
            legacy_stale_vars: Vec::new(),
            waiting_you: Vec::new(),
            resumed: false,
        };
        // r0 é o mais velho e está ativo; depois dele, 3 testes e 2 runs.
        store.save_orbit_run(&run("r0", 0, false)).unwrap();
        for i in 1..=3u64 {
            store
                .save_orbit_run(&run(&format!("t{i}"), i, true))
                .unwrap();
        }
        store.save_orbit_run(&run("r1", 4, false)).unwrap();
        store.save_orbit_run(&run("r2", 5, false)).unwrap();

        let protect = std::collections::HashSet::from(["r0".to_string()]);
        let mut pruned = store.prune_orbit_runs("g", 2, &protect).unwrap();
        pruned.sort();
        // Testes não tiram vaga dos runs (r1, r2 ficam na janela de 2); o r0
        // passou da janela mas está protegido; dos testes, sai o mais velho.
        assert_eq!(pruned, vec!["t1".to_string()]);
        assert!(store.get_orbit_run("r0").unwrap().is_some());

        let pruned = store.prune_orbit_runs("g", 2, &Default::default()).unwrap();
        assert_eq!(pruned, vec!["r0".to_string()]);
    }

    #[test]
    fn orbit_integration_round_trip_and_delete() {
        use crate::orbit::{EdgeKind, Integration, OutputKind, Trigger};
        let store = Store::open_in_memory().unwrap();
        let integration = Integration {
            id: "i-1".into(),
            name: "resumir log".into(),
            script: "tail -n 20 \"$TYBA_IN/log.txt\" > \"$TYBA_OUT/log.txt\"".into(),
            trigger: Trigger::OnInput {
                kind: EdgeKind::Log,
            },
            output: OutputKind::Log,
            file: None,
        };
        store
            .save_orbit_integration(&integration, true, None)
            .unwrap();
        let got = store.get_orbit_integration("i-1").unwrap().unwrap();
        assert_eq!(got.value, integration);
        assert!(got.consented);
        assert_eq!(got.imported_hash, None);
        assert_eq!(store.list_orbit_integrations().unwrap(), vec![integration]);

        store.delete_orbit_integration("i-1").unwrap();
        assert!(store.list_orbit_integrations().unwrap().is_empty());
        assert!(store.get_orbit_integration("i-1").unwrap().is_none());
    }

    /// Biblioteca de papéis (quadro OrbitPapeis B): o nome é a chave, a
    /// lista sai por nome sem diferenciar caixa, renomear troca a chave e o
    /// corpo numa transação, apagar some.
    #[test]
    fn orbit_role_round_trip_rename_and_delete() {
        use crate::orbit::Role;
        let store = Store::open_in_memory().unwrap();
        let revisor = Role {
            name: "Revisor".into(),
            instructions: "lê o diff".into(),
        };
        let qa = Role {
            name: "qa".into(),
            instructions: "reproduz o bug".into(),
        };
        store.save_orbit_role(&revisor, None).unwrap();
        store.save_orbit_role(&qa, Some("h1")).unwrap();
        assert_eq!(
            store.list_orbit_roles().unwrap(),
            vec![qa.clone(), revisor.clone()]
        );
        assert_eq!(
            store.get_orbit_role("Revisor").unwrap(),
            Some(revisor.clone())
        );
        assert_eq!(store.get_orbit_role("revisor").unwrap(), None);

        let revisor2 = Role {
            instructions: "lê o diff e aponta risco".into(),
            ..revisor.clone()
        };
        store.save_orbit_role(&revisor2, None).unwrap();
        assert_eq!(
            store.get_orbit_role("Revisor").unwrap(),
            Some(revisor2.clone())
        );

        store.rename_orbit_role("Revisor", "Revisora").unwrap();
        assert_eq!(store.get_orbit_role("Revisor").unwrap(), None);
        assert_eq!(
            store.get_orbit_role("Revisora").unwrap(),
            Some(Role {
                name: "Revisora".into(),
                instructions: revisor2.instructions.clone(),
            })
        );
        // Renomear o que não existe não faz nada.
        store.rename_orbit_role("não existe", "x").unwrap();
        assert_eq!(store.list_orbit_roles().unwrap().len(), 2);

        store.delete_orbit_role("qa").unwrap();
        assert_eq!(store.list_orbit_roles().unwrap().len(), 1);
        assert_eq!(store.get_orbit_role("qa").unwrap(), None);
    }

    /// Moldes (B4): a chave é o id, a lista sai por nome, regravar com outro
    /// nome renomeia, apagar some.
    #[test]
    fn orbit_template_round_trip_rename_and_delete() {
        use crate::orbit::template::Template;
        let store = Store::open_in_memory().unwrap();
        let t = |id: &str, name: &str| Template {
            id: id.into(),
            name: name.into(),
            nodes: Vec::new(),
            edges: Vec::new(),
            groups: Vec::new(),
            variables: Default::default(),
            secrets: Default::default(),
        };
        store.save_orbit_template(&t("t-1", "revisão")).unwrap();
        store.save_orbit_template(&t("t-2", "Deploy")).unwrap();
        assert_eq!(
            store.list_orbit_templates().unwrap(),
            vec![t("t-2", "Deploy"), t("t-1", "revisão")]
        );
        store.save_orbit_template(&t("t-1", "auditoria")).unwrap();
        assert_eq!(
            store.get_orbit_template("t-1").unwrap(),
            Some(t("t-1", "auditoria"))
        );
        assert_eq!(store.list_orbit_templates().unwrap().len(), 2);
        store.delete_orbit_template("t-1").unwrap();
        assert_eq!(store.get_orbit_template("t-1").unwrap(), None);
        assert_eq!(store.list_orbit_templates().unwrap().len(), 1);
        // Secreta com valor nunca chega ao banco.
        let mut secret = t("t-3", "com secreta");
        secret
            .variables
            .insert("token".into(), "valor-secreto-sintetico".into());
        secret.variables.insert("alvo".into(), "main".into());
        secret.secrets.insert("token".into());
        store.save_orbit_template(&secret).unwrap();
        let got = store.get_orbit_template("t-3").unwrap().unwrap();
        assert_eq!(got.variables["token"], "");
        assert_eq!(got.variables["alvo"], "main");

        // Um molde ilegível no banco não derruba a lista.
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO orbit_template (id, name, body_json, updated_at_ms)
                 VALUES ('t-ruim', 'ruim', '{\"id\":', 1)",
                [],
            )
            .unwrap();
        let ids: Vec<String> = store
            .list_orbit_templates()
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, ["t-3", "t-2"]);
    }

    #[test]
    fn recent_folder_upsert_moves_to_top() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
        let store = Store::open_in_memory().unwrap();

        let claude = SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        };
        let codex = SessionKind::Agent {
            runner: AgentRunnerKind::Codex,
        };
        store
            .touch_recent_folder(&a, 1, Some(&SessionKind::Shell))
            .unwrap();
        store.touch_recent_folder(&b, 2, Some(&codex)).unwrap();
        store.touch_recent_folder(&a, 3, Some(&claude)).unwrap();

        let list = store.list_recent_folders().unwrap();
        assert_eq!(
            list,
            vec![
                RecentFolder {
                    path: a.to_string(),
                    last_opened_at_ms: 3,
                    kind: claude,
                },
                RecentFolder {
                    path: b.to_string(),
                    last_opened_at_ms: 2,
                    kind: codex,
                },
            ]
        );
    }

    /// Banco na 17 ganha `recent_folder.kind`: a linha que já existia abre
    /// shell, e a próxima abertura grava o modo.
    #[test]
    fn step_18_adds_the_recent_folder_kind_as_shell() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let folder = dir.path().join("tyba-service");
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.to_string_lossy();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch("ALTER TABLE recent_folder DROP COLUMN kind;")
                .unwrap();
            conn.execute(
                "INSERT INTO recent_folder (path, last_opened_at_ms) VALUES (?1, 1)",
                params![folder],
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 17).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store), SCHEMA_VERSION);
        assert!(store.degraded().is_none());
        assert_eq!(
            store.list_recent_folders().unwrap(),
            vec![RecentFolder {
                path: folder.to_string(),
                last_opened_at_ms: 1,
                kind: SessionKind::Shell,
            }]
        );

        let claude = SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        };
        store
            .touch_recent_folder(&folder, 2, Some(&claude))
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.list_recent_folders().unwrap()[0].kind, claude);
    }

    #[test]
    fn recent_folders_read_as_shell_without_the_kind_column() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        {
            let conn = store.conn.lock();
            conn.execute_batch("ALTER TABLE recent_folder DROP COLUMN kind;")
                .unwrap();
            conn.execute(
                "INSERT INTO recent_folder (path, last_opened_at_ms) VALUES (?1, 1)",
                params![dir.path().to_string_lossy()],
            )
            .unwrap();
        }
        let list = store.list_recent_folders().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, SessionKind::Shell);
    }

    #[test]
    fn recent_folder_with_unknown_kind_reads_as_shell() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        store
            .conn
            .lock()
            .execute(
                "INSERT INTO recent_folder (path, last_opened_at_ms, kind)
                 VALUES (?1, 1, '{\"type\":\"from_the_future\"}')",
                params![dir.path().to_string_lossy()],
            )
            .unwrap();
        assert_eq!(
            store.list_recent_folders().unwrap()[0].kind,
            SessionKind::Shell
        );
    }

    #[test]
    fn recent_folders_read_caps_at_shown_and_prunes_at_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        for i in 0..25 {
            let p = dir.path().join(format!("p{i:02}"));
            std::fs::create_dir(&p).unwrap();
            store
                .touch_recent_folder(&p.to_string_lossy(), i, Some(&SessionKind::Shell))
                .unwrap();
        }

        let list = store.list_recent_folders().unwrap();
        assert_eq!(list.len(), RECENT_FOLDERS_SHOWN);
        assert_eq!(list[0].last_opened_at_ms, 24);
        assert_eq!(list[7].last_opened_at_ms, 17);

        let conn = store.conn.lock();
        let (count, oldest): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MIN(last_opened_at_ms) FROM recent_folder",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, RECENT_FOLDERS_KEPT);
        assert_eq!(oldest, 5);
    }

    #[test]
    fn recent_folder_missing_on_disk_is_filtered_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let alive = dir.path().join("viva");
        std::fs::create_dir(&alive).unwrap();
        let gone = dir.path().join("sumiu");
        let store = Store::open_in_memory().unwrap();
        store
            .touch_recent_folder(&alive.to_string_lossy(), 1, Some(&SessionKind::Shell))
            .unwrap();
        store
            .touch_recent_folder(&gone.to_string_lossy(), 2, Some(&SessionKind::Shell))
            .unwrap();

        let list = store.list_recent_folders().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, alive.to_string_lossy());

        // Voltou ao disco: volta à lista, porque a linha ficou.
        std::fs::create_dir(&gone).unwrap();
        assert_eq!(store.list_recent_folders().unwrap().len(), 2);
    }
}
