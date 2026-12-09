//! Spike da proposta 13: o Codex que o TYBA abre rodando sobre o
//! `codex app-server`, com o core do TYBA como **segundo cliente, só de
//! leitura**.
//!
//! Atrás da flag `[experimental] codex_app_server` do `~/.tyba/config.toml`,
//! **desligada por padrão**. Desligada, nada deste módulo roda: o argv, o env e
//! os processos do Codex ficam exatamente como antes.
//!
//! Ligada, para um Codex livre aberto pelo TYBA:
//! 1. sobe `codex [--config …] app-server --listen unix://<runtime>/codex-app.sock`
//!    com o MESMO env final do TUI (inclusive o do spawn do pane, aplicado
//!    antes por `SessionManager::apply_spawn_env`), cwd e `--config` do
//!    agente (o `pre-push` do TYBA por
//!    `core.hooksPath` e o `shell_environment_policy.set` chegam aos comandos
//!    que o app-server roda), pela trait `Sandbox` (passthrough, princípio 2);
//! 2. conecta como cliente (WebSocket sobre o socket Unix, como o app-server
//!    fala nesse transporte) e faz o `initialize`;
//! 3. o TUI sobe no pane como antes, só com `--remote unix://…` a mais: quem
//!    pede permissão continua sendo o próprio Codex (princípio 4).
//!
//! O cliente só **lê**: as únicas mensagens que ele sabe escrever são as de
//! [`Outgoing`] (`initialize`, `initialized`, `thread/loaded/list`,
//! `thread/resume` sem override nenhum). Ele nunca manda `turn/start`, nunca
//! mexe em `sandbox`/`approvalPolicy`, e request do servidor (aprovação de
//! comando, de arquivo, qualquer outra) é contado e **ignorado, sem
//! resposta** — quem responde é o TUI.
//!
//! A resposta do `thread/resume` traz a `sandbox` e a `approvalPolicy` que a
//! thread tem de fato. Mais frouxa que o `--sandbox`/`--ask-for-approval` do
//! argv do TUI (ou ausente/desconhecida), o cliente derruba o app-server na
//! hora e avisa no stderr. O TUI já subiu com `--remote`: ele perde a conexão
//! e a sessão termina. É o mínimo aceitável — sessão morta, nunca uma thread
//! sem a sandbox e a aprovação que o TYBA pediu.
//!
//! Qualquer falha antes do TUI subir (Codex sem app-server, socket que não
//! aparece, WebSocket recusado, `initialize` com forma inesperada) derruba o
//! app-server e devolve o argv original: a sessão sobe no fluxo de hoje e o
//! motivo vai para o log.
//!
//! O app-server vive e morre com o TYBA: o ⌘Q ([`stop_all`]) e o fim da
//! sessão o derrubam, e o `start` nunca conecta a um socket que já tinha
//! listener (um órfão de queda) — cai no fluxo normal. **Limitação aceita da
//! flag:** com o daemon de PTY, o TUI sobrevive ao ⌘Q, mas o app-server não;
//! o TUI remoto perde a conexão e aquela sessão do Codex termina. Ver
//! `docs/SECURITY.md`.
//!
//! Nomes de flags e métodos conferidos no código do `openai/codex`
//! (`codex-rs/cli/src/main.rs`, `codex-rs/app-server-transport`,
//! `codex-rs/app-server-protocol/src/protocol/common.rs`) em 2026-12-09.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use portable_pty::CommandBuilder;
use serde::Serialize;
use serde_json::{json, Value};

use crate::session::SessionId;

/// Nome do socket dentro da pasta privada da sessão.
pub const SOCKET_FILE: &str = "codex-app.sock";
/// Folga para o `sun_path` (104 no macOS, 108 no Linux).
const MAX_SOCKET_PATH: usize = 100;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// De quanto em quanto tempo o cliente pergunta que threads estão carregadas
/// (`thread/loaded/list`): é como ele acha a thread que o TUI abriu.
const POLL_EVERY: Duration = Duration::from_secs(2);
/// Teto de uma mensagem do WebSocket: diff grande cabe, lixo não.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// A flag, a partir do valor de [`crate::config::schema::KEY_EXPERIMENTAL_CODEX_APP_SERVER`].
/// Só `"true"` liga: ausente, inválida ou `"false"` é desligada.
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("true")
}

// ---------------------------------------------------------------------------
// Estado exposto
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub thread_id: String,
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub last_total_tokens: i64,
    pub model_context_window: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateWindow {
    pub used_percent: i64,
    pub window_duration_mins: Option<i64>,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimits {
    pub limit_id: Option<String>,
    pub primary: Option<RateWindow>,
    pub secondary: Option<RateWindow>,
}

/// O que o observador sabe da sessão. Só memória: nada daqui vai ao SQLite, e
/// o diff nunca vai ao log.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserverState {
    pub user_agent: Option<String>,
    pub threads: Vec<String>,
    pub model: Option<String>,
    pub token_usage: Option<TokenUsage>,
    pub rate_limits: Option<RateLimits>,
    pub diff_turn_id: Option<String>,
    #[serde(skip)]
    pub diff: Option<String>,
    pub diff_bytes: usize,
    pub token_usage_events: u64,
    pub rate_limit_events: u64,
    pub diff_events: u64,
    /// Requests do servidor (aprovação e outros) que o cliente viu e deixou
    /// sem resposta, por método.
    pub ignored_server_requests: HashMap<String, u64>,
    /// Eventos conhecidos cujo corpo não tinha a forma esperada.
    pub schema_mismatches: u64,
    pub messages_in: u64,
    pub bytes_in: u64,
    pub messages_out: u64,
    /// A política do argv do TUI: a da thread não pode ser mais frouxa.
    #[serde(skip)]
    pub expected: Policy,
}

/// Postura de permissão em postos: menor = mais estrito. O padrão é o mais
/// estrito (`read-only` + `untrusted`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Policy {
    pub sandbox: u8,
    pub approval: u8,
}

fn sandbox_rank_argv(v: &str) -> Option<u8> {
    match v {
        "read-only" => Some(0),
        "workspace-write" => Some(1),
        "danger-full-access" => Some(2),
        _ => None,
    }
}

fn approval_rank_argv(v: &str) -> Option<u8> {
    match v {
        "untrusted" => Some(0),
        "on-request" => Some(1),
        "on-failure" => Some(2),
        "never" => Some(3),
        _ => None,
    }
}

/// `--sandbox` e `--ask-for-approval` do argv do TUI (a última ocorrência).
/// Sem os dois, ou com valor desconhecido, `None`: o spike não sobe.
pub fn policy_from_argv(argv: &[OsString]) -> Option<Policy> {
    let value = |flag: &str| {
        argv.windows(2)
            .rev()
            .find(|w| w[0] == flag)
            .and_then(|w| w[1].to_str())
    };
    Some(Policy {
        sandbox: sandbox_rank_argv(value("--sandbox")?)?,
        approval: approval_rank_argv(value("--ask-for-approval")?)?,
    })
}

/// A política que a thread tem de fato, da resposta do `thread/resume`
/// (`sandbox.type` em camelCase, `approvalPolicy` em kebab-case). `Some` com
/// o motivo quando é mais frouxa que `expected`, ausente ou desconhecida.
fn looser_policy(expected: &Policy, result: &Value) -> Option<String> {
    let sandbox_raw = result
        .get("sandbox")
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str);
    let approval_raw = result.get("approvalPolicy").and_then(Value::as_str);
    let sandbox = sandbox_raw.and_then(|v| match v {
        "readOnly" => Some(0),
        "workspaceWrite" => Some(1),
        "dangerFullAccess" => Some(2),
        _ => None,
    });
    let approval = approval_raw.and_then(|v| match v {
        "untrusted" => Some(0),
        "on-request" => Some(1),
        "on-failure" => Some(2),
        "never" => Some(3),
        _ => None,
    });
    let describe = || {
        format!(
            "sandbox {} / approvalPolicy {}",
            sandbox_raw.unwrap_or("ausente/desconhecido"),
            approval_raw.unwrap_or("ausente/desconhecido")
        )
    };
    match (sandbox, approval) {
        (Some(s), Some(a)) if s <= expected.sandbox && a <= expected.approval => None,
        (Some(_), Some(_)) => Some(format!(
            "a thread tem política mais frouxa que a do TUI ({})",
            describe()
        )),
        _ => Some(format!(
            "a thread não informou política reconhecível ({})",
            describe()
        )),
    }
}

// ---------------------------------------------------------------------------
// O que o cliente sabe escrever — e nada mais
// ---------------------------------------------------------------------------

/// Toda mensagem que o cliente do TYBA manda ao app-server. Não existe outro
/// caminho de escrita ([`Conn::send`] só aceita isto), então `turn/start`,
/// resposta a aprovação e mudança de `sandbox`/`approvalPolicy` não são
/// possíveis por construção.
#[derive(Debug, Clone, PartialEq)]
enum Outgoing {
    Initialize,
    Initialized,
    LoadedList,
    /// Assina a thread que já está rodando. Sem override: só o id (e
    /// `excludeTurns`, para não trazer o histórico inteiro).
    Resume {
        thread_id: String,
    },
}

/// Os métodos de [`Outgoing`], na ordem. Os testes conferem o que o stub
/// recebe contra esta lista.
pub const SENT_METHODS: &[&str] = &[
    "initialize",
    "initialized",
    "thread/loaded/list",
    "thread/resume",
];

impl Outgoing {
    fn method(&self) -> &'static str {
        match self {
            Outgoing::Initialize => SENT_METHODS[0],
            Outgoing::Initialized => SENT_METHODS[1],
            Outgoing::LoadedList => SENT_METHODS[2],
            Outgoing::Resume { .. } => SENT_METHODS[3],
        }
    }

    fn params(&self) -> Option<Value> {
        match self {
            Outgoing::Initialize => Some(json!({
                "clientInfo": {
                    "name": "tyba_observer",
                    "title": "TYBA",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                // Sem `experimentalApi` e sem `requiredHumanApproval`: o
                // cliente não se oferece para responder aprovação nenhuma.
                "capabilities": { "experimentalApi": false },
            })),
            Outgoing::Initialized => None,
            Outgoing::LoadedList => Some(json!({})),
            Outgoing::Resume { thread_id } => Some(json!({
                "threadId": thread_id,
                "excludeTurns": true,
            })),
        }
    }

    /// `id` só para request; `initialized` é notificação. Sem `"jsonrpc"`: o
    /// app-server não manda nem espera o campo.
    fn to_json(&self, id: Option<i64>) -> Value {
        let mut msg = json!({ "method": self.method() });
        if let Some(id) = id {
            msg["id"] = json!(id);
        }
        if let Some(params) = self.params() {
            msg["params"] = params;
        }
        msg
    }
}

// ---------------------------------------------------------------------------
// WebSocket mínimo (RFC 6455), cliente sobre socket Unix
// ---------------------------------------------------------------------------

mod ws {
    use super::*;

    pub const OP_CONT: u8 = 0x0;
    pub const OP_TEXT: u8 = 0x1;
    pub const OP_BINARY: u8 = 0x2;
    pub const OP_CLOSE: u8 = 0x8;
    pub const OP_PING: u8 = 0x9;
    pub const OP_PONG: u8 = 0xA;

    pub fn random4() -> [u8; 4] {
        let b = *uuid::Uuid::new_v4().as_bytes();
        [b[0], b[1], b[2], b[3]]
    }

    /// Handshake de cliente. Lê a resposta byte a byte até o fim dos
    /// cabeçalhos, para não engolir o primeiro frame.
    pub fn client_handshake(stream: &mut UnixStream) -> io::Result<()> {
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
        let req = format!(
            "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes())?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 {
                return Err(io::Error::other("resposta do handshake grande demais"));
            }
            stream.read_exact(&mut byte)?;
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head);
        let status = head.lines().next().unwrap_or_default();
        if status.split_whitespace().nth(1) != Some("101") {
            return Err(io::Error::other(format!(
                "WebSocket recusado: {}",
                status.chars().take(80).collect::<String>()
            )));
        }
        Ok(())
    }

    pub fn write_frame(
        w: &mut impl Write,
        opcode: u8,
        payload: &[u8],
        mask: Option<[u8; 4]>,
    ) -> io::Result<()> {
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.push(0x80 | opcode);
        let mask_bit = if mask.is_some() { 0x80 } else { 0 };
        match payload.len() {
            n if n < 126 => out.push(mask_bit | n as u8),
            n if n <= u16::MAX as usize => {
                out.push(mask_bit | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(mask_bit | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        match mask {
            Some(key) => {
                out.extend_from_slice(&key);
                out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
            }
            None => out.extend_from_slice(payload),
        }
        w.write_all(&out)?;
        w.flush()
    }

    pub struct Frame {
        pub fin: bool,
        pub opcode: u8,
        pub payload: Vec<u8>,
    }

    pub fn read_frame(r: &mut impl Read) -> io::Result<Frame> {
        let mut h = [0u8; 2];
        r.read_exact(&mut h)?;
        let fin = h[0] & 0x80 != 0;
        let opcode = h[0] & 0x0f;
        let masked = h[1] & 0x80 != 0;
        let len = match h[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                r.read_exact(&mut b)?;
                u16::from_be_bytes(b) as u64
            }
            127 => {
                let mut b = [0u8; 8];
                r.read_exact(&mut b)?;
                u64::from_be_bytes(b)
            }
            n => n as u64,
        };
        if len > MAX_MESSAGE as u64 {
            return Err(io::Error::other("frame grande demais"));
        }
        let key = if masked {
            let mut k = [0u8; 4];
            r.read_exact(&mut k)?;
            Some(k)
        } else {
            None
        };
        let mut payload = vec![0u8; len as usize];
        r.read_exact(&mut payload)?;
        if let Some(k) = key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= k[i % 4];
            }
        }
        Ok(Frame {
            fin,
            opcode,
            payload,
        })
    }
}

/// Uma mensagem inteira do WebSocket, ou o fim da conexão.
enum Incoming {
    Text(String),
    Closed,
}

/// Lado de leitura: monta mensagens fragmentadas e responde `ping` com `pong`
/// (controle do WebSocket, não do JSON-RPC).
fn read_message(r: &mut UnixStream, writer: &Mutex<UnixStream>) -> io::Result<Incoming> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let frame = ws::read_frame(r)?;
        match frame.opcode {
            ws::OP_PING => {
                ws::write_frame(
                    &mut *writer.lock(),
                    ws::OP_PONG,
                    &frame.payload,
                    Some(ws::random4()),
                )?;
                continue;
            }
            ws::OP_PONG => continue,
            ws::OP_CLOSE => return Ok(Incoming::Closed),
            ws::OP_TEXT | ws::OP_BINARY | ws::OP_CONT => {
                if buf.len() + frame.payload.len() > MAX_MESSAGE {
                    return Err(io::Error::other("mensagem grande demais"));
                }
                buf.extend_from_slice(&frame.payload);
                if frame.fin {
                    return Ok(Incoming::Text(String::from_utf8_lossy(&buf).into_owned()));
                }
            }
            other => return Err(io::Error::other(format!("opcode desconhecido {other}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// Conexão e protocolo
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Pending {
    LoadedList,
    Resume(String),
}

struct Conn {
    writer: Mutex<UnixStream>,
    next_id: Mutex<i64>,
    pending: Mutex<HashMap<i64, Pending>>,
    state: Arc<Mutex<ObserverState>>,
}

impl Conn {
    /// O único caminho de escrita do cliente.
    fn send(&self, msg: &Outgoing, pending: Option<Pending>) -> io::Result<()> {
        let id = match msg {
            Outgoing::Initialized => None,
            _ => {
                let mut next = self.next_id.lock();
                *next += 1;
                Some(*next)
            }
        };
        if let (Some(id), Some(p)) = (id, pending) {
            self.pending.lock().insert(id, p);
        }
        let body = msg.to_json(id).to_string();
        ws::write_frame(
            &mut *self.writer.lock(),
            ws::OP_TEXT,
            body.as_bytes(),
            Some(ws::random4()),
        )?;
        self.state.lock().messages_out += 1;
        Ok(())
    }
}

/// Handshake + `initialize`, síncrono e com prazo. Qualquer forma inesperada
/// vira erro (e a sessão cai para o fluxo normal).
fn connect(
    mut stream: UnixStream,
    state: Arc<Mutex<ObserverState>>,
) -> Result<(Conn, UnixStream), String> {
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .and_then(|_| stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT)))
        .map_err(|e| format!("prazo do socket: {e}"))?;
    ws::client_handshake(&mut stream).map_err(|e| format!("handshake: {e}"))?;
    let writer = stream.try_clone().map_err(|e| format!("socket: {e}"))?;
    let conn = Conn {
        writer: Mutex::new(writer),
        next_id: Mutex::new(0),
        pending: Mutex::new(HashMap::new()),
        state,
    };
    conn.send(&Outgoing::Initialize, None)
        .map_err(|e| format!("initialize: {e}"))?;
    // Até a resposta do `initialize` (id 1), nada mais é esperado; o que vier
    // antes é descartado.
    loop {
        let text = match read_message(&mut stream, &conn.writer)
            .map_err(|e| format!("resposta do initialize: {e}"))?
        {
            Incoming::Text(t) => t,
            Incoming::Closed => return Err("app-server fechou antes do initialize".into()),
        };
        let msg: Value = serde_json::from_str(&text)
            .map_err(|_| "initialize: resposta não é JSON".to_string())?;
        if msg.get("id") != Some(&json!(1)) || msg.get("method").is_some() {
            continue;
        }
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("sem mensagem");
            return Err(format!("initialize recusado: {detail}"));
        }
        let user_agent = msg
            .get("result")
            .and_then(|r| r.get("userAgent"))
            .and_then(Value::as_str)
            .ok_or("initialize: resposta sem `userAgent` (schema diferente)")?;
        conn.state.lock().user_agent = Some(user_agent.chars().take(200).collect());
        break;
    }
    conn.send(&Outgoing::Initialized, None)
        .map_err(|e| format!("initialized: {e}"))?;
    stream
        .set_read_timeout(None)
        .and_then(|_| stream.set_write_timeout(None))
        .map_err(|e| format!("prazo do socket: {e}"))?;
    Ok((conn, stream))
}

/// Id de thread que o servidor mandou e que volta para ele no `thread/resume`.
fn plausible_thread_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_graphic())
}

fn i64_at(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn token_usage(params: &Value) -> Option<TokenUsage> {
    let usage = params.get("tokenUsage")?;
    let total = usage.get("total")?;
    let last = usage.get("last")?;
    Some(TokenUsage {
        thread_id: params.get("threadId")?.as_str()?.to_string(),
        total_tokens: i64_at(total, "totalTokens")?,
        input_tokens: i64_at(total, "inputTokens")?,
        cached_input_tokens: i64_at(total, "cachedInputTokens")?,
        output_tokens: i64_at(total, "outputTokens")?,
        last_total_tokens: i64_at(last, "totalTokens")?,
        model_context_window: i64_at(usage, "modelContextWindow"),
    })
}

fn rate_window(v: Option<&Value>) -> Option<RateWindow> {
    let v = v?;
    Some(RateWindow {
        used_percent: i64_at(v, "usedPercent")?,
        window_duration_mins: i64_at(v, "windowDurationMins"),
        resets_at: i64_at(v, "resetsAt"),
    })
}

fn rate_limits(params: &Value) -> Option<RateLimits> {
    let rl = params.get("rateLimits")?.as_object()?;
    Some(RateLimits {
        limit_id: rl
            .get("limitId")
            .and_then(Value::as_str)
            .map(str::to_string),
        primary: rate_window(rl.get("primary")),
        secondary: rate_window(rl.get("secondary")),
    })
}

/// O que fazer depois de uma mensagem: assinar threads novas, ou derrubar o
/// app-server (política mais frouxa que a do TUI).
#[derive(Debug, Default, PartialEq)]
struct Followups {
    subscribe: Vec<String>,
    abort: Option<String>,
}

/// Aplica uma mensagem do servidor ao estado. Pura (sem I/O): é o que os
/// testes exercitam com cada evento.
fn apply(
    state: &mut ObserverState,
    pending: &mut HashMap<i64, Pending>,
    known: &mut HashSet<String>,
    text: &str,
    log: &mut impl FnMut(String),
) -> Followups {
    let mut out = Followups::default();
    state.messages_in += 1;
    state.bytes_in += text.len() as u64;
    let Ok(msg) = serde_json::from_str::<Value>(text) else {
        state.schema_mismatches += 1;
        return out;
    };
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id");
    match (method, id) {
        // Request do servidor: aprovação de comando, de arquivo, qualquer
        // outra. Contada e ignorada — sem resposta. Quem responde é o TUI.
        (Some(method), Some(_)) => {
            let n = state
                .ignored_server_requests
                .entry(method.chars().take(80).collect())
                .or_insert(0);
            *n += 1;
            if *n == 1 {
                log(format!(
                    "request `{method}` do servidor ignorado (sem resposta)"
                ));
            }
        }
        // Resposta a um request nosso.
        (None, Some(id)) => {
            let Some(p) = id.as_i64().and_then(|id| pending.remove(&id)) else {
                return out;
            };
            let result = msg.get("result");
            match p {
                Pending::LoadedList => {
                    let ids = result
                        .and_then(|r| r.get("data"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for t in ids.iter().filter_map(Value::as_str) {
                        if plausible_thread_id(t) && known.insert(t.to_string()) {
                            out.subscribe.push(t.to_string());
                        }
                    }
                }
                Pending::Resume(thread) => {
                    if let Some(err) = msg.get("error") {
                        // Fica em `known`: thread recusada não é pedida de novo.
                        let detail = err.get("message").and_then(Value::as_str).unwrap_or("");
                        log(format!("thread/resume recusado: {detail}"));
                    } else if let Some(reason) =
                        looser_policy(&state.expected, result.unwrap_or(&Value::Null))
                    {
                        out.abort = Some(reason);
                    } else {
                        if let Some(model) =
                            result.and_then(|r| r.get("model")).and_then(Value::as_str)
                        {
                            if state.model.as_deref() != Some(model) {
                                log(format!("modelo: {model}"));
                            }
                            state.model = Some(model.to_string());
                        }
                        if !state.threads.contains(&thread) {
                            state.threads.push(thread);
                        }
                        log(format!(
                            "thread assinada ({} no total)",
                            state.threads.len()
                        ));
                    }
                }
            }
        }
        (Some(method), None) => {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            match method {
                "thread/tokenUsage/updated" => match token_usage(&params) {
                    Some(u) => {
                        state.token_usage_events += 1;
                        if state.token_usage_events == 1 {
                            log("primeiro thread/tokenUsage/updated".into());
                        }
                        state.token_usage = Some(u);
                    }
                    None => mismatch(state, method, log),
                },
                "account/rateLimits/updated" => match rate_limits(&params) {
                    Some(r) => {
                        state.rate_limit_events += 1;
                        if state.rate_limit_events == 1 {
                            log("primeiro account/rateLimits/updated".into());
                        }
                        state.rate_limits = Some(r);
                    }
                    None => mismatch(state, method, log),
                },
                "turn/diff/updated" => {
                    let diff = params.get("diff").and_then(Value::as_str);
                    let turn = params.get("turnId").and_then(Value::as_str);
                    match (diff, turn) {
                        (Some(diff), Some(turn)) => {
                            state.diff_events += 1;
                            if state.diff_events == 1 {
                                log("primeiro turn/diff/updated".into());
                            }
                            state.diff_bytes = diff.len();
                            state.diff = Some(diff.to_string());
                            state.diff_turn_id = Some(turn.to_string());
                        }
                        _ => mismatch(state, method, log),
                    }
                }
                "model/rerouted" => {
                    if let Some(to) = params.get("toModel").and_then(Value::as_str) {
                        log(format!("modelo redirecionado para {to}"));
                        state.model = Some(to.to_string());
                    }
                }
                "thread/started" => {
                    if let Some(t) = params
                        .get("thread")
                        .and_then(|t| t.get("id"))
                        .and_then(Value::as_str)
                    {
                        if plausible_thread_id(t) && known.insert(t.to_string()) {
                            out.subscribe.push(t.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        (None, None) => state.schema_mismatches += 1,
    }
    out
}

fn mismatch(state: &mut ObserverState, method: &str, log: &mut impl FnMut(String)) {
    state.schema_mismatches += 1;
    if state.schema_mismatches == 1 {
        log(format!(
            "`{method}` com forma inesperada (schema diferente?)"
        ));
    }
}

// ---------------------------------------------------------------------------
// Processo do app-server e ciclo de vida
// ---------------------------------------------------------------------------

/// O argv do app-server a partir do argv do TUI: o mesmo programa, só as
/// `--config` (hooks do TYBA, `shell_environment_policy.set` do pre-push) e
/// `app-server --listen unix://…`. `--sandbox`/`--ask-for-approval` são do
/// TUI, que os manda no `thread/start`.
pub fn app_server_command(tui: &CommandBuilder, socket: &Path) -> CommandBuilder {
    let argv = tui.get_argv();
    let mut out: Vec<OsString> = vec![argv.first().cloned().unwrap_or_else(|| "codex".into())];
    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--config" {
            if let Some(value) = it.next() {
                out.push(arg.clone());
                out.push(value.clone());
            }
        }
    }
    out.push("app-server".into());
    out.push("--listen".into());
    out.push(format!("unix://{}", socket.display()).into());
    let mut cmd = CommandBuilder::from_argv(out);
    cmd.env_clear();
    for (k, v) in tui.iter_full_env_as_str() {
        cmd.env(k, v);
    }
    if let Some(cwd) = tui.get_cwd() {
        cmd.cwd(cwd);
    }
    cmd
}

/// O TUI como cliente remoto do app-server: o argv de hoje com `--remote`.
pub fn tui_command(mut tui: CommandBuilder, socket: &Path) -> CommandBuilder {
    tui.arg("--remote");
    tui.arg(format!("unix://{}", socket.display()));
    tui
}

fn to_std(cmd: &CommandBuilder) -> Result<Command, String> {
    let argv = cmd.get_argv();
    let program = argv.first().ok_or("comando do app-server vazio")?;
    let mut out = Command::new(program);
    out.args(&argv[1..]);
    if let Some(cwd) = cmd.get_cwd() {
        out.current_dir(cwd);
    }
    out.env_clear();
    for (k, v) in cmd.iter_full_env_as_str() {
        out.env(k, v);
    }
    out.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Grupo próprio: o stop é `killpg` (princípio 9).
    out.process_group(0);
    Ok(out)
}

fn kill_group(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    unsafe {
        libc::killpg(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

pub struct Observer {
    id: SessionId,
    child: Arc<Mutex<Option<Child>>>,
    stream: UnixStream,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<ObserverState>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl Observer {
    pub fn snapshot(&self) -> ObserverState {
        self.state.lock().clone()
    }

    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        if let Some(mut child) = self.child.lock().take() {
            kill_group(&mut child);
        }
        for w in self.workers.lock().drain(..) {
            let _ = w.join();
        }
        let s = self.state.lock();
        diag(
            self.id,
            &format!(
                "encerrado: {} msgs/{} bytes recebidos, {} enviados; tokens {}, rate limits {}, diff {}; requests ignorados {:?}; schema diferente {}",
                s.messages_in,
                s.bytes_in,
                s.messages_out,
                s.token_usage_events,
                s.rate_limit_events,
                s.diff_events,
                s.ignored_server_requests,
                s.schema_mismatches
            ),
        );
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn diag(id: SessionId, msg: &str) {
    eprintln!("tyba: codex app-server [sessão {id}]: {msg}");
}

/// Sobe e conecta. `Err` traz o motivo, e nada fica de pé (app-server morto).
fn start(
    id: SessionId,
    app_server: &CommandBuilder,
    socket: &Path,
    expected: Policy,
    startup_timeout: Duration,
) -> Result<Observer, String> {
    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err("path do socket excede o limite do sistema".into());
    }
    // O TYBA só conversa com o app-server que ele mesmo acabou de subir.
    // Socket com listener vivo (um órfão de outra vida, outro processo
    // qualquer): nem conecta além da sonda, nem sobe filho. Socket morto: sai
    // antes do spawn, então o que aparecer depois é do filho.
    if std::fs::symlink_metadata(socket).is_ok() {
        if UnixStream::connect(socket).is_ok() {
            return Err("socket em uso (há um listener vivo no caminho)".into());
        }
        std::fs::remove_file(socket).map_err(|e| format!("socket morto: {e}"))?;
    }
    let mut child = to_std(app_server)?
        .spawn()
        .map_err(|e| format!("spawn do app-server: {e}"))?;
    let state = Arc::new(Mutex::new(ObserverState {
        expected,
        ..ObserverState::default()
    }));
    let deadline = Instant::now() + startup_timeout;
    let connected = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Err(format!(
                "app-server saiu antes de escutar ({status}); versão do codex sem `app-server --listen unix://`?"
            ));
        }
        // Recusa/ausência é o app-server ainda subindo: tenta de novo.
        if let Ok(stream) = UnixStream::connect(socket) {
            break connect(stream, Arc::clone(&state));
        }
        if Instant::now() >= deadline {
            break Err("o socket do app-server não apareceu a tempo".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (conn, stream) = match connected {
        Ok(c) => c,
        Err(e) => {
            kill_group(&mut child);
            return Err(e);
        }
    };
    let observer_stream = stream.try_clone().map_err(|e| {
        kill_group(&mut child);
        format!("socket: {e}")
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let conn = Arc::new(conn);
    let child = Arc::new(Mutex::new(Some(child)));

    let reader = {
        let conn = Arc::clone(&conn);
        let stop = Arc::clone(&stop);
        let child = Arc::clone(&child);
        let mut stream = stream;
        std::thread::spawn(move || {
            let mut known: HashSet<String> = HashSet::new();
            let mut log = |m: String| diag(id, &m);
            while !stop.load(Ordering::SeqCst) {
                let text = match read_message(&mut stream, &conn.writer) {
                    Ok(Incoming::Text(t)) => t,
                    Ok(Incoming::Closed) => {
                        log("app-server fechou a conexão".into());
                        break;
                    }
                    Err(e) => {
                        if !stop.load(Ordering::SeqCst) {
                            log(format!("leitura: {e}"));
                        }
                        break;
                    }
                };
                let follow = {
                    let mut state = conn.state.lock();
                    let mut pending = conn.pending.lock();
                    apply(&mut state, &mut pending, &mut known, &text, &mut log)
                };
                // Política mais frouxa que a do TUI: o app-server morre aqui.
                // O TUI já subiu com `--remote`, então ele perde a conexão e a
                // sessão termina — preferível a deixar uma thread sem a
                // sandbox/aprovação que o TYBA pediu.
                if let Some(reason) = follow.abort {
                    log(format!(
                        "derrubando o app-server: {reason}; o TUI remoto perde a conexão"
                    ));
                    stop.store(true, Ordering::SeqCst);
                    if let Some(mut c) = child.lock().take() {
                        kill_group(&mut c);
                    }
                    break;
                }
                for thread in follow.subscribe {
                    let msg = Outgoing::Resume {
                        thread_id: thread.clone(),
                    };
                    if conn.send(&msg, Some(Pending::Resume(thread))).is_err() {
                        break;
                    }
                }
            }
            // Leitor morto: fecha o socket, e o poller para no próximo envio.
            let _ = conn.writer.lock().shutdown(std::net::Shutdown::Both);
        })
    };
    let poller = {
        let conn = Arc::clone(&conn);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if conn
                    .send(&Outgoing::LoadedList, Some(Pending::LoadedList))
                    .is_err()
                {
                    break;
                }
                let until = Instant::now() + POLL_EVERY;
                while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        })
    };
    let state = Arc::clone(&conn.state);
    diag(
        id,
        &format!(
            "conectado ({})",
            state.lock().user_agent.as_deref().unwrap_or("?")
        ),
    );
    Ok(Observer {
        id,
        child,
        stream: observer_stream,
        stop,
        state,
        workers: Mutex::new(vec![reader, poller]),
    })
}

fn registry() -> &'static Mutex<HashMap<SessionId, Arc<Observer>>> {
    static OBSERVERS: OnceLock<Mutex<HashMap<SessionId, Arc<Observer>>>> = OnceLock::new();
    OBSERVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Ponto de entrada do `spawn_prepared`. `enabled == false` devolve o comando
/// intacto sem tocar em nada (nem disco, nem processo). Ligado, tenta subir o
/// app-server; dando certo, devolve o TUI com `--remote` e registra o
/// observador da sessão; dando errado, devolve o comando intacto e loga o
/// motivo.
///
/// `wrap` é o `Sandbox::wrap` do caminho do agente (passthrough): o app-server
/// sobe pela mesma trait que o TUI (princípio 2).
pub fn attach(
    enabled: bool,
    id: SessionId,
    tui: CommandBuilder,
    runtime: &Path,
    wrap: impl Fn(CommandBuilder) -> Result<CommandBuilder, String>,
) -> CommandBuilder {
    attach_with_timeout(enabled, id, tui, runtime, wrap, STARTUP_TIMEOUT)
}

fn attach_with_timeout(
    enabled: bool,
    id: SessionId,
    tui: CommandBuilder,
    runtime: &Path,
    wrap: impl Fn(CommandBuilder) -> Result<CommandBuilder, String>,
    startup_timeout: Duration,
) -> CommandBuilder {
    if !enabled {
        return tui;
    }
    let socket: PathBuf = runtime.join(SOCKET_FILE);
    let started = policy_from_argv(tui.get_argv())
        .ok_or_else(|| "argv do TUI sem --sandbox/--ask-for-approval reconhecível".to_string())
        .and_then(|expected| {
            wrap(app_server_command(&tui, &socket))
                .and_then(|cmd| start(id, &cmd, &socket, expected, startup_timeout))
        });
    match started {
        Ok(observer) => {
            registry().lock().insert(id, Arc::new(observer));
            tui_command(tui, &socket)
        }
        Err(reason) => {
            diag(id, &format!("fluxo normal (sem app-server): {reason}"));
            tui
        }
    }
}

/// O ⌘Q (`RunEvent::Exit`): derruba todo app-server que o TYBA subiu.
pub fn stop_all() {
    let all: Vec<Arc<Observer>> = registry().lock().drain().map(|(_, o)| o).collect();
    for o in all {
        o.stop();
    }
}

/// Derruba o observador da sessão, se houver. Sem observador é no-op.
pub fn stop(id: SessionId) {
    let observer = registry().lock().remove(&id);
    if let Some(o) = observer {
        o.stop();
    }
}

/// Derruba o observador de `id` ao sair de escopo, a menos que `disarm` seja
/// chamado: todo retorno de erro do `spawn_prepared` depois do `attach` (bind
/// do socket de hooks, spawn do TUI) leva o app-server junto. Sem observador
/// registrado, é no-op.
pub struct StopGuard {
    id: SessionId,
    armed: bool,
}

impl StopGuard {
    pub fn new(id: SessionId) -> Self {
        Self { id, armed: true }
    }

    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        if self.armed {
            stop(self.id);
        }
    }
}

pub fn snapshot(id: SessionId) -> Option<ObserverState> {
    registry().lock().get(&id).map(|o| o.snapshot())
}

#[cfg(test)]
#[path = "codex_app_server_tests.rs"]
mod tests;
