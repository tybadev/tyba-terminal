use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Runtime};

use crate::agent::subagents::{
    is_plausible_subagent_id, meta_description, session_orchestrator_idle,
    session_waiting_on_children, SharedCoordinator, SharedSessions,
};
use crate::session::redact::{looks_like_key_body, redact, LineRedactor, REDACTION_MARK};
use crate::session::SessionId;
use crate::status::test_report::{self, TestReport};
use crate::status::transcript::clean_summary;

pub const EVENT_SUBAGENT_TRANSCRIPT: &str = "subagents://transcript";

pub const TAIL_ENTRIES: usize = 500;

const TOOL_SUMMARY_MAX: usize = 200;
const TOOL_RESULT_MAX: usize = 500;
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Fim de subagente async: arquivo sem crescer por estes ciclos de poll E última
/// fala sendo a resposta final assistant. Pausa entre tool calls não conta —
/// exige a resposta final, não só estabilidade.
const STABLE_CYCLES: u32 = 2;
const FINISH_SUMMARY_MAX: usize = 280;
const FINAL_TAIL_BYTES: u64 = 256 * 1024;

/// Salvaguarda para subagente parado/morto pelo Claude sem `SubagentStop` nem
/// resposta final: transcript congelado por ~120s (240 ciclos de 500ms) com o
/// orquestrador ocioso ⇒ `Done` interrompido. Longo de propósito — tool demorado
/// congela o arquivo por minutos; o gate de ocioso cobre o subagente síncrono.
const DEAD_SUBAGENT_STALL_CYCLES: u32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    AssistantText,
    ToolUse,
    ToolResult,
    UserText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct TranscriptEntry {
    pub seq: u64,
    pub kind: EntryKind,
    /// Resumo de uma linha (espaço achatado, cortado): o contrato antigo.
    pub text: String,
    pub tool_name: Option<String>,
    pub ts: Option<String>,
    /// `id` do `tool_use` (ou o `tool_use_id` do `tool_result`): casa o
    /// resultado com a chamada quando o subagente chama em paralelo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// Argumento inteiro da ferramenta (comando, caminho e padrão,
    /// descrição), com as quebras de linha; redigido.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Diff do trecho de Edit/MultiEdit/Write, montado do input; redigido.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<EntryDiff>,
    /// Cauda da saída da ferramenta (até `OUTPUT_LINES_MAX` linhas); redigida.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_lines: Option<Vec<String>>,
    /// Quantas linhas a saída tinha ao todo (antes do teto).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_total: Option<usize>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    /// A lista de testes de um Bash que rodou um executor conhecido (quadro
    /// `TestesNoSubagente.html`), lida da saída inteira já redigida.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<TestReport>,
    /// O Bash roda um executor de testes conhecido: enquanto roda, o passo
    /// avisa que a lista vem quando o comando terminar.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub runs_tests: bool,
    /// O texto é o relatório que um subagente devolveu a quem o abriu (não
    /// um prompt): de quem é.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<EntryReport>,
}

/// De quem é o relatório devolvido. `name` é a descrição do filho (do
/// `meta.json` dele) ou, sem ela, o tipo; redigido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryReport {
    pub agent_id: Option<String>,
    pub name: Option<String>,
    /// Só vem em aviso de fim com `<status>` conhecido. `"finished"`: a
    /// entrada é só o aviso, sem relatório. `"finished_report"`: o filho
    /// terminou sem `SubagentHandback` e o texto da entrada é o `<result>`
    /// do aviso, o relatório dele.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    /// O `<status>` do aviso de fim, como veio (`completed`, `failed`,
    /// `killed`, `stopped`, `blocked` ou um que o Claude Code acrescente
    /// depois).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Quanto o filho rodou, do `<usage>` do aviso de fim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Diff de uma edição. Cada linha começa com `+`, `-` ou espaço (contexto).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryDiff {
    pub lines: Vec<String>,
    /// Linhas do diff inteiro (antes do teto).
    pub total: usize,
    pub added: usize,
    pub removed: usize,
    /// Número de linha no arquivo de cada linha guardada (a antiga no `-`, a
    /// nova no `+` e no contexto). Só vem do `structuredPatch` do Claude
    /// Code; o diff montado do input não sabe onde o trecho está.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numbers: Option<Vec<u64>>,
}

impl TranscriptEntry {
    fn new(kind: EntryKind, text: String) -> Self {
        Self {
            seq: 0,
            kind,
            text,
            tool_name: None,
            ts: None,
            tool_use_id: None,
            detail: None,
            diff: None,
            output_lines: None,
            output_total: None,
            is_error: false,
            tests: None,
            runs_tests: false,
            report: None,
        }
    }
}

/// Teto de linhas guardadas por passo (saída e diff).
const OUTPUT_LINES_MAX: usize = 200;
/// Teto por linha guardada.
const OUTPUT_LINE_CHARS: usize = 400;
/// Teto do que um campo leva ao IPC, somando as linhas.
const FIELD_CHARS_MAX: usize = 16 * 1024;
const DETAIL_MAX: usize = 4 * 1024;
/// `id` de tool_use é curto (`toolu_…`); o teto só segura um JSONL estranho.
const TOOL_USE_ID_MAX: usize = 128;
/// Fala do subagente e prompt: inteiros, mas com teto para o IPC.
const TEXT_MAX: usize = 32 * 1024;

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

fn clean_text(text: &str) -> String {
    truncate_chars(&redact(text.trim()), TEXT_MAX)
}

fn input_str<'a>(input: Option<&'a Value>, key: &str) -> Option<&'a str> {
    input
        .and_then(|i| i.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// O argumento inteiro, como o Claude mostra em `Ferramenta(argumento)`:
/// Bash o comando, Grep/Glob o padrão e o caminho, Read o caminho, Task a
/// descrição. Sem achatar espaço; redigido e com teto.
fn tool_use_detail(block: &Value, name: &str) -> Option<String> {
    let input = block.get("input");
    let raw = match name {
        "Grep" | "Glob" => {
            input_str(input, "pattern").map(|pattern| match input_str(input, "path") {
                Some(path) => format!("\"{pattern}\", path: \"{path}\""),
                None => format!("\"{pattern}\""),
            })
        }
        "SubagentHandback" => input_str(input, "message").map(str::to_string),
        _ => [
            "command",
            "file_path",
            "notebook_path",
            "url",
            "query",
            "description",
        ]
        .iter()
        .find_map(|key| input_str(input, key))
        .map(str::to_string),
    }?;
    let max = if name == "SubagentHandback" {
        TEXT_MAX
    } else {
        DETAIL_MAX
    };
    Some(truncate_chars(&redact(raw.trim_end()), max))
}

/// Corta uma linha guardada no teto, sem partir caractere.
fn cap_line(line: &str) -> String {
    truncate_chars(line.trim_end_matches('\r'), OUTPUT_LINE_CHARS)
}

/// Guarda o fim das linhas: até `OUTPUT_LINES_MAX` e `FIELD_CHARS_MAX`.
fn keep_tail(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = 0usize;
    for line in lines.iter().rev().take(OUTPUT_LINES_MAX) {
        let line = cap_line(line);
        chars += line.chars().count() + 1;
        if chars > FIELD_CHARS_MAX && !out.is_empty() {
            break;
        }
        out.push(line);
    }
    out.reverse();
    out
}

/// Guarda o começo das linhas (o diff se lê de cima): mesmos tetos.
fn keep_head(lines: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = 0usize;
    for line in lines.into_iter().take(OUTPUT_LINES_MAX) {
        let line = cap_line(&line);
        chars += line.chars().count() + 1;
        if chars > FIELD_CHARS_MAX && !out.is_empty() {
            break;
        }
        out.push(line);
    }
    out
}

/// Diff de linhas entre o trecho antigo e o novo: o que é igual no começo e
/// no fim vira contexto, o miolo sai como `-` e `+`. Basta para o tamanho de
/// trecho que um Edit troca.
fn hunk_lines(old: &str, new: &str, out: &mut Vec<String>) {
    let old: Vec<&str> = if old.is_empty() {
        Vec::new()
    } else {
        old.lines().collect()
    };
    let new: Vec<&str> = if new.is_empty() {
        Vec::new()
    } else {
        new.lines().collect()
    };
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    for line in &old[..prefix] {
        out.push(format!(" {line}"));
    }
    for line in &old[prefix..old.len() - suffix] {
        out.push(format!("-{line}"));
    }
    for line in &new[prefix..new.len() - suffix] {
        out.push(format!("+{line}"));
    }
    for line in &old[old.len() - suffix..] {
        out.push(format!(" {line}"));
    }
}

/// Diff de Edit/MultiEdit/Write a partir do input. Cada trecho é redigido
/// ANTES de virar linha: segredo em várias linhas (chave PEM) não escapa.
fn tool_use_diff(block: &Value, name: &str) -> Option<EntryDiff> {
    let input = block.get("input")?;
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(|s| redact(s).into_owned())
    };
    let mut lines = Vec::new();
    match name {
        "Edit" => hunk_lines(&text("old_string")?, &text("new_string")?, &mut lines),
        "Write" => hunk_lines("", &text("content")?, &mut lines),
        "MultiEdit" => {
            for edit in input.get("edits")?.as_array()? {
                let get = |key: &str| {
                    edit.get(key)
                        .and_then(Value::as_str)
                        .map(|s| redact(s).into_owned())
                };
                if let (Some(old), Some(new)) = (get("old_string"), get("new_string")) {
                    hunk_lines(&old, &new, &mut lines);
                }
            }
        }
        _ => return None,
    }
    Some(finish_diff(lines, None))
}

fn finish_diff(lines: Vec<String>, numbers: Option<Vec<u64>>) -> EntryDiff {
    let added = lines.iter().filter(|l| l.starts_with('+')).count();
    let removed = lines.iter().filter(|l| l.starts_with('-')).count();
    let total = lines.len();
    let lines = keep_head(lines);
    let numbers = numbers.map(|mut n| {
        n.truncate(lines.len());
        n
    });
    EntryDiff {
        lines,
        total,
        added,
        removed,
        numbers,
    }
}

/// Diff com número de linha, do `toolUseResult.structuredPatch` que o Claude
/// Code grava junto do resultado de Edit/MultiEdit/Write (hunks com
/// `oldStart`/`newStart` e as linhas com `+`, `-` ou espaço). O texto das
/// linhas é redigido junto, como um bloco só, antes de cortar: chave de várias
/// linhas não escapa. Sem patch (ou vazio, como no Write de arquivo novo),
/// `None` e a tela fica com o diff montado do input.
fn structured_patch_diff(v: &Value) -> Option<EntryDiff> {
    let hunks = v.get("toolUseResult")?.get("structuredPatch")?.as_array()?;
    let mut signs = Vec::new();
    let mut bodies = Vec::new();
    let mut numbers = Vec::new();
    for hunk in hunks {
        let mut old_n = hunk.get("oldStart").and_then(Value::as_u64)?;
        let mut new_n = hunk.get("newStart").and_then(Value::as_u64)?;
        for line in hunk.get("lines")?.as_array()? {
            let line = line.as_str()?;
            let mut chars = line.chars();
            let sign = chars.next().unwrap_or(' ');
            let number = match sign {
                '-' => {
                    old_n += 1;
                    old_n - 1
                }
                '+' => {
                    new_n += 1;
                    new_n - 1
                }
                // `\ No newline at end of file` não é linha do arquivo.
                '\\' => continue,
                _ => {
                    old_n += 1;
                    new_n += 1;
                    new_n - 1
                }
            };
            signs.push(if matches!(sign, '+' | '-') { sign } else { ' ' });
            bodies.push(chars.as_str());
            numbers.push(number);
        }
    }
    if signs.is_empty() {
        return None;
    }
    // O `redact` troca um bloco de chave por uma marca e as mesmas quebras:
    // o número de linhas não muda e cada uma volta ao seu sinal e número. Se
    // mudar, redige linha a linha.
    let joined = redact(&bodies.join("\n")).into_owned();
    let redacted: Vec<String> = if joined.split('\n').count() == bodies.len() {
        joined.split('\n').map(str::to_string).collect()
    } else {
        bodies.iter().map(|b| redact(b).into_owned()).collect()
    };
    // O hunk pode pegar só o fim de uma chave (corpo e END de contexto, sem
    // o BEGIN): o corpo antes do END é redigido para trás.
    let redacted = redact_unseen_heads(redacted);
    let lines = signs
        .into_iter()
        .zip(redacted)
        .map(|(sign, body)| format!("{sign}{body}"))
        .collect();
    Some(finish_diff(lines, Some(numbers)))
}

fn tool_use_id(block: &Value, key: &str) -> Option<String> {
    block
        .get(key)
        .and_then(Value::as_str)
        .map(|id| id.chars().take(TOOL_USE_ID_MAX).collect())
}

fn tool_result_raw(block: &Value) -> String {
    match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => {
            let mut acc = String::new();
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text") {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if !acc.is_empty() && !acc.ends_with('\n') {
                            acc.push('\n');
                        }
                        acc.push_str(text);
                    }
                }
            }
            acc
        }
        _ => String::new(),
    }
}

/// A saída inteira, redigida de uma vez (segredo de várias linhas), cortada
/// nas últimas `OUTPUT_LINES_MAX` linhas. Devolve (cauda, total de linhas) e,
/// com `tests`, a lista de testes da saída inteira já redigida (antes do
/// corte da cauda).
fn tool_result_output(raw: &str, tests: bool) -> (Vec<String>, usize, Option<TestReport>) {
    let redacted = redact(raw.trim_end());
    let lines: Vec<String> = if redacted.trim().is_empty() {
        Vec::new()
    } else {
        // Um Read com `offset` começa no meio de uma chave do mesmo jeito.
        redact_unseen_heads(redacted.lines().map(str::to_string).collect())
    };
    let report = if tests {
        test_report::parse(&lines)
    } else {
        None
    };
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    (keep_tail(&refs), lines.len(), report)
}

/// Linhas já redigidas como bloco passam de novo pelo `LineRedactor`; um END
/// cujo BEGIN não está nelas (ficou fora do trecho) vira marca, e as linhas
/// com cara de corpo logo antes dele também — como o `redact_lines` dos
/// blocos.
fn redact_unseen_heads(lines: Vec<String>) -> Vec<String> {
    let mut redactor = LineRedactor::default();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        if redactor.closes_unseen(&line) {
            for prev in out.iter_mut().rev() {
                if !looks_like_key_body(prev) {
                    break;
                }
                *prev = REDACTION_MARK.to_string();
            }
            out.push(REDACTION_MARK.to_string());
            continue;
        }
        let red = redactor.line(&line).into_owned();
        out.push(red);
    }
    out
}

fn tool_use_summary(block: &Value, name: &str) -> String {
    let input = block.get("input");
    let raw = input
        .and_then(|i| i.get("command").and_then(Value::as_str))
        .or_else(|| input.and_then(|i| i.get("file_path").and_then(Value::as_str)))
        .or_else(|| input.and_then(|i| i.get("description").and_then(Value::as_str)))
        .unwrap_or(name);
    let redacted = collapse_whitespace(&redact(raw));
    truncate_chars(&redacted, TOOL_SUMMARY_MAX)
}

fn tool_result_text(raw: &str) -> String {
    let redacted = collapse_whitespace(&redact(raw));
    truncate_chars(&redacted, TOOL_RESULT_MAX)
}

/// Quantos ids de `tool_use` de teste ficam lembrados à espera do resultado.
const TEST_RUNS_MAX: usize = 256;

/// Ids dos `tool_use` de Bash que rodam teste, à espera do `tool_result`:
/// só o resultado de um deles ganha a lista. Vive entre linhas e entre
/// leituras (no alvo do watcher); leitura que começa no meio e não viu o
/// `tool_use` fica sem lista.
#[derive(Clone, Default)]
struct TestRuns(VecDeque<String>);

impl TestRuns {
    fn insert(&mut self, id: String) {
        if self.0.len() >= TEST_RUNS_MAX {
            self.0.pop_front();
        }
        self.0.push_back(id);
    }

    /// Tira o id se ele estava à espera.
    fn take(&mut self, id: &str) -> bool {
        match self.0.iter().position(|x| x == id) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }
}

fn push_entry(
    out: &mut Vec<TranscriptEntry>,
    line_offset: u64,
    local: &mut u64,
    mut entry: TranscriptEntry,
    ts: &Option<String>,
) {
    entry.seq = line_offset + *local;
    entry.ts = ts.clone();
    out.push(entry);
    *local += 1;
}

fn parse_assistant(
    v: &Value,
    out: &mut Vec<TranscriptEntry>,
    line_offset: u64,
    local: &mut u64,
    ts: &Option<String>,
    test_runs: &mut TestRuns,
) {
    let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
        return;
    };
    if let Some(text) = content.as_str() {
        let text = clean_text(text);
        if !text.is_empty() {
            push_entry(
                out,
                line_offset,
                local,
                TranscriptEntry::new(EntryKind::AssistantText, text),
                ts,
            );
        }
        return;
    }
    let Some(blocks) = content.as_array() else {
        return;
    };
    let mut combined = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                combined.push_str(text);
            }
        }
    }
    let combined = clean_text(&combined);
    if !combined.is_empty() {
        push_entry(
            out,
            line_offset,
            local,
            TranscriptEntry::new(EntryKind::AssistantText, combined),
            ts,
        );
    }
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("tool_use") {
            let name = block.get("name").and_then(Value::as_str).unwrap_or("");
            let mut entry = TranscriptEntry::new(EntryKind::ToolUse, tool_use_summary(block, name));
            entry.tool_name = (!name.is_empty()).then(|| name.to_string());
            entry.tool_use_id = tool_use_id(block, "id");
            entry.detail = tool_use_detail(block, name);
            entry.diff = tool_use_diff(block, name);
            entry.runs_tests = name == "Bash"
                && block
                    .get("input")
                    .and_then(|i| i.get("command"))
                    .and_then(Value::as_str)
                    .is_some_and(runs_tests);
            if entry.runs_tests {
                if let Some(id) = &entry.tool_use_id {
                    test_runs.insert(id.clone());
                }
            }
            push_entry(out, line_offset, local, entry, ts);
        }
    }
}

fn parse_user(
    v: &Value,
    out: &mut Vec<TranscriptEntry>,
    line_offset: u64,
    local: &mut u64,
    ts: &Option<String>,
    test_runs: &mut TestRuns,
) {
    let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
        return;
    };
    if let Some(text) = content.as_str() {
        let pieces = match handback_report(v) {
            Some((body, from)) => vec![(body.to_string(), Some(from))],
            None if is_task_notification(v, text) => task_notifications(without_preamble(text)),
            None => vec![(text.to_string(), None)],
        };
        push_user_pieces(out, line_offset, local, ts, pieces);
        return;
    }
    let Some(blocks) = content.as_array() else {
        return;
    };
    // O `toolUseResult` é da linha inteira: só vale com um resultado nela.
    let results = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        .count();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
            let raw = tool_result_raw(block);
            let text = tool_result_text(&raw);
            let id = tool_use_id(block, "tool_use_id");
            // Só o resultado de um Bash que roda teste, inclusive o que
            // falhou: teste vermelho sai com erro.
            let of_test = id.as_deref().is_some_and(|id| test_runs.take(id));
            let (lines, total, tests) = tool_result_output(&raw, of_test);
            let mut entry = TranscriptEntry::new(EntryKind::ToolResult, text);
            entry.tool_use_id = id;
            entry.output_lines = Some(lines);
            entry.output_total = Some(total);
            entry.tests = tests;
            entry.is_error = block.get("is_error").and_then(Value::as_bool) == Some(true);
            if results == 1 && !entry.is_error {
                entry.diff = structured_patch_diff(v);
            }
            push_entry(out, line_offset, local, entry, ts);
        }
    }
}

fn push_user_pieces(
    out: &mut Vec<TranscriptEntry>,
    line_offset: u64,
    local: &mut u64,
    ts: &Option<String>,
    pieces: Vec<(String, Option<EntryReport>)>,
) {
    for (text, report) in pieces {
        let text = clean_text(&text);
        if !text.is_empty() {
            let mut entry = TranscriptEntry::new(EntryKind::UserText, text);
            entry.report = report;
            push_entry(out, line_offset, local, entry, ts);
        }
    }
}

/// Aviso de fim ou relatório de handback entregue no meio do turno: o Claude
/// Code o grava como anexo `queued_command`, com o texto em `prompt` e o mesmo
/// `origin` da linha `user`, e não grava linha `user`. Anexo de outra origem
/// (prompt enfileirado por gente ou por outro agente) não é nenhum dos dois.
fn parse_queued_command(
    v: &Value,
    out: &mut Vec<TranscriptEntry>,
    line_offset: u64,
    local: &mut u64,
    ts: &Option<String>,
) {
    let Some(attachment) = v.get("attachment") else {
        return;
    };
    if attachment.get("type").and_then(Value::as_str) != Some("queued_command") {
        return;
    }
    let pieces = match handback_report(attachment) {
        Some((body, from)) => vec![(body.to_string(), Some(from))],
        None if is_task_notification(attachment, "") => {
            match attachment.get("prompt").and_then(Value::as_str) {
                Some(prompt) => task_notifications(prompt),
                None => return,
            }
        }
        None => return,
    };
    push_user_pieces(out, line_offset, local, ts, pieces);
}

/// O relatório que um subagente devolveu a quem o abriu. O Claude Code grava
/// a mensagem emoldurada para o modelo (`<agent-message>`, o aviso
/// `[Subagent hand-back]` e um parágrafo de instruções) e, no `origin` da
/// linha, o relatório cru (`handbackReportText`), quem mandou (`from`, o id
/// do filho) e o tipo dele (`name`). Na tela vai só o relatório. `v` é a
/// linha `user` ou o anexo `queued_command`: o `origin` é o mesmo nos dois.
fn handback_report(v: &Value) -> Option<(&str, EntryReport)> {
    let origin = v.get("origin")?;
    if origin.get("handback").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let body = origin.get("handbackReportText").and_then(Value::as_str)?;
    let field = |key: &str| {
        origin
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let report = EntryReport {
        agent_id: field("from")
            .filter(|id| is_plausible_subagent_id(id))
            .map(str::to_string),
        name: field("name").map(|n| truncate_chars(&redact(n), REPORT_NAME_MAX)),
        kind: None,
        status: None,
        duration_ms: None,
    };
    Some((body, report))
}

const NOTIFICATION_OPEN: &str = "<task-notification>";
const NOTIFICATION_CLOSE: &str = "</task-notification>";
/// O `<result>` de quem entregou por `SubagentHandback`: só aponta para o
/// relatório, que já está na tela.
const RESULT_POINTER: &str = "This agent's report was delivered to you";

/// A linha é o aviso de fim de um filho em background: o `origin` diz, ou o
/// texto começa pelo bloco. Bloco citado no meio de um prompt é texto.
fn is_task_notification(v: &Value, text: &str) -> bool {
    v.get("origin")
        .and_then(|o| o.get("kind"))
        .and_then(Value::as_str)
        == Some("task-notification")
        || text.trim_start().starts_with(NOTIFICATION_OPEN)
}

/// Como começa o parágrafo fixo que o Claude Code põe antes do aviso quando o
/// entrega a um subagente ("isto não é mensagem do usuário"): é para o
/// modelo, não vai para a tela.
const NOTIFICATION_PREAMBLE: &str = "[SYSTEM NOTIFICATION - NOT USER INPUT]";

fn without_preamble(text: &str) -> &str {
    let trimmed = text.trim_start();
    match trimmed.find(NOTIFICATION_OPEN) {
        Some(at) if trimmed.starts_with(NOTIFICATION_PREAMBLE) => &trimmed[at..],
        _ => text,
    }
}

fn xml_tag<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = block.find(&open)? + open.len();
    let len = block[start..].find(&format!("</{name}>"))?;
    Some(block[start..start + len].trim()).filter(|s| !s.is_empty())
}

/// Troca cada `<task-notification>` (aviso do Claude Code de que um filho em
/// background terminou; podem vir vários no mesmo texto) por uma entrada
/// marcada como vinda do filho (`<task-id>`). Bloco sem fecho ou sem
/// `<summary>` e o texto em volta seguem como texto.
///
/// O mesmo bloco avisa do fim de comando de shell em background e de evento
/// de `Monitor`; esses têm `<task-id>` que não é de subagente e seguem sem
/// `kind`. Com `<task-id>` de subagente e `<status>` de fim (os do
/// `subagent_completion` e `stopped`, o do filho que não chegou ao fim), a
/// entrada leva `kind`: `"finished"` quando é só o aviso (o `<result>` é vazio ou só
/// aponta para o relatório entregue por `SubagentHandback`), com o texto
/// curto `<summary> · <status>`; `"finished_report"` quando o `<result>` é o
/// relatório em si, e o texto é só ele. Com status desconhecido ela segue
/// sem `kind`, e a tela a mostra como relatório, com o texto inteiro
/// (`<summary> · <status>` e o `<result>`, se houver).
fn task_notifications(text: &str) -> Vec<(String, Option<EntryReport>)> {
    let mut out = Vec::new();
    let mut plain = 0;
    let mut at = 0;
    while let Some(close) = text[at..].find(NOTIFICATION_CLOSE).map(|i| at + i) {
        let end = close + NOTIFICATION_CLOSE.len();
        let found = text[at..close].rfind(NOTIFICATION_OPEN).map(|i| at + i);
        at = end;
        let Some(start) = found else { continue };
        let block = &text[start..close];
        let Some(summary) = xml_tag(block, "summary") else {
            continue;
        };
        if !text[plain..start].trim().is_empty() {
            out.push((text[plain..start].to_string(), None));
        }
        let status = xml_tag(block, "status");
        let result = xml_tag(block, "result").filter(|r| !r.starts_with(RESULT_POINTER));
        let agent_id = xml_tag(block, "task-id").filter(|id| is_plausible_subagent_id(id));
        let is_end = agent_id.is_some()
            && matches!(
                status,
                Some("completed" | "failed" | "killed" | "stopped" | "blocked")
            );
        let kind = match (is_end, result) {
            (false, _) => None,
            (true, None) => Some("finished"),
            (true, Some(_)) => Some("finished_report"),
        };
        let line = match (kind, result) {
            (Some(_), Some(result)) => result.to_string(),
            _ => {
                let mut line = summary.to_string();
                if let Some(status) = status {
                    line = format!("{line} · {status}");
                }
                if let Some(result) = result {
                    line = format!("{line}\n\n{result}");
                }
                line
            }
        };
        // O `<usage>` vem depois do `<result>`: um `<usage>` escrito dentro
        // do relatório não conta.
        let after_result = block.rfind("</result>").map_or(block, |i| &block[i..]);
        let from = EntryReport {
            agent_id: agent_id.map(str::to_string),
            name: None,
            kind,
            status: status.map(|s| truncate_chars(&redact(s), END_STATUS_MAX)),
            duration_ms: xml_tag(after_result, "usage")
                .and_then(|usage| xml_tag(usage, "duration_ms"))
                .and_then(|ms| ms.parse().ok()),
        };
        out.push((line, Some(from)));
        plain = end;
    }
    if !text[plain..].trim().is_empty() {
        out.push((text[plain..].to_string(), None));
    }
    out
}

/// Teto do `<status>` repassado; os conhecidos têm até 9 letras.
const END_STATUS_MAX: usize = 32;

/// Teto do nome mostrado em "relatório de …".
const REPORT_NAME_MAX: usize = 120;

/// Troca o tipo pela descrição do filho, lida do `meta.json` dele ao lado
/// do transcript de quem o abriu (filhos e netos moram na mesma pasta).
fn name_reports(path: &Path, entries: &mut [TranscriptEntry]) {
    for report in entries.iter_mut().filter_map(|e| e.report.as_mut()) {
        let description = report
            .agent_id
            .as_deref()
            .map(|id| path.with_file_name(format!("agent-{id}.jsonl")))
            .and_then(|sibling| meta_description(&sibling));
        if let Some(description) = description {
            report.name = Some(truncate_chars(&redact(&description), REPORT_NAME_MAX));
        }
    }
}

/// Algum trecho do comando (separado por `&&`, `||`, `;` ou quebra de
/// linha) começa, depois de `VAR=valor`, por um executor que a lista de
/// testes lê: cargo test, bun test, vitest, jest, pytest ou go test. Com
/// pipe (`| tail`, `| grep`) a saída chega cortada e a lista quase nunca
/// sai: não conta.
fn runs_tests(command: &str) -> bool {
    if command.replace("||", "").contains('|') {
        return false;
    }
    command.split(['&', '|', ';', '\n']).any(|part| {
        let mut words = part
            .split_whitespace()
            .skip_while(|w| w.contains('=') && !w.starts_with('-'));
        let first = words.next().unwrap_or("");
        let second = words.next().unwrap_or("");
        match first {
            "cargo" | "bun" | "go" => second == "test",
            "vitest" | "jest" | "pytest" => true,
            "npx" | "bunx" | "pnpx" => matches!(second, "vitest" | "jest" | "pytest"),
            "python" | "python3" => second == "-m" && words.next() == Some("pytest"),
            _ => false,
        }
    })
}

fn parse_into(
    out: &mut Vec<TranscriptEntry>,
    line: &str,
    line_offset: u64,
    test_runs: &mut TestRuns,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let ts = v
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut local = 0u64;
    match v.get("type").and_then(Value::as_str) {
        Some("assistant") => parse_assistant(&v, out, line_offset, &mut local, &ts, test_runs),
        Some("user") => parse_user(&v, out, line_offset, &mut local, &ts, test_runs),
        Some("attachment") => parse_queued_command(&v, out, line_offset, &mut local, &ts),
        _ => {}
    }
}

pub fn read_entries(
    path: &Path,
    cursor: Option<u64>,
    max_entries: usize,
) -> (Vec<TranscriptEntry>, u64, bool) {
    read_entries_with(path, cursor, max_entries, &mut TestRuns::default())
}

/// `read_entries` lembrando, entre leituras, os `tool_use` de teste.
fn read_entries_with(
    path: &Path,
    cursor: Option<u64>,
    max_entries: usize,
    test_runs: &mut TestRuns,
) -> (Vec<TranscriptEntry>, u64, bool) {
    let Ok(mut file) = File::open(path) else {
        return (Vec::new(), cursor.unwrap_or(0), true);
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return (Vec::new(), cursor.unwrap_or(0), true);
    };
    let (mut entries, cursor, complete) = match cursor {
        None => read_tail(&mut file, max_entries, test_runs),
        Some(start) if start > len => read_forward(&mut file, 0, max_entries, test_runs),
        Some(start) => read_forward(&mut file, start, max_entries, test_runs),
    };
    name_reports(path, &mut entries);
    (entries, cursor, complete)
}

fn read_forward(
    file: &mut File,
    start: u64,
    max_entries: usize,
    test_runs: &mut TestRuns,
) -> (Vec<TranscriptEntry>, u64, bool) {
    if file.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), start, true);
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return (Vec::new(), start, true);
    }
    let mut entries = Vec::new();
    let mut rel = 0usize;
    let complete;
    loop {
        match buf[rel..].iter().position(|&b| b == b'\n') {
            Some(off) => {
                let line_end = rel + off;
                if let Ok(line) = std::str::from_utf8(&buf[rel..line_end]) {
                    parse_into(&mut entries, line, start + rel as u64, test_runs);
                }
                rel = line_end + 1;
                if entries.len() >= max_entries {
                    complete = !buf[rel..].contains(&b'\n');
                    break;
                }
            }
            None => {
                complete = true;
                break;
            }
        }
    }
    (entries, start + rel as u64, complete)
}

fn read_tail(
    file: &mut File,
    max_entries: usize,
    test_runs: &mut TestRuns,
) -> (Vec<TranscriptEntry>, u64, bool) {
    if file.seek(SeekFrom::Start(0)).is_err() {
        return (Vec::new(), 0, true);
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return (Vec::new(), 0, true);
    }
    let mut window: VecDeque<TranscriptEntry> = VecDeque::new();
    let mut line = Vec::new();
    let mut rel = 0usize;
    let mut consumed = 0usize;
    while let Some(off) = buf[rel..].iter().position(|&b| b == b'\n') {
        let line_end = rel + off;
        if let Ok(text) = std::str::from_utf8(&buf[rel..line_end]) {
            line.clear();
            parse_into(&mut line, text, rel as u64, test_runs);
            for entry in line.drain(..) {
                window.push_back(entry);
                while window.len() > max_entries {
                    window.pop_front();
                }
            }
        }
        rel = line_end + 1;
        consumed = rel;
    }
    (window.into_iter().collect(), consumed as u64, true)
}

#[derive(Clone, Serialize)]
struct TranscriptPayload {
    session_id: SessionId,
    agent_id: String,
    entries: Vec<TranscriptEntry>,
    cursor: u64,
}

pub struct WatchSpec {
    pub agent_id: String,
    pub agent_type: String,
    pub description: Option<String>,
    pub parent_path: Option<PathBuf>,
    pub path: Option<PathBuf>,
    /// Tamanho do sidecar quando o subagente foi acordado; ver
    /// `SubagentRun::stale_end_len`.
    pub stale_end_len: Option<u64>,
}

#[derive(Clone)]
struct WatchTarget {
    agent_id: String,
    agent_type: String,
    description: Option<String>,
    parent_path: Option<PathBuf>,
    path: Option<PathBuf>,
    cursor: Option<u64>,
    last_len: Option<u64>,
    stable_cycles: u32,
    finished: bool,
    stale_end_len: Option<u64>,
    test_runs: TestRuns,
}

impl WatchTarget {
    fn from_spec(spec: &WatchSpec) -> Self {
        Self {
            agent_id: spec.agent_id.clone(),
            agent_type: spec.agent_type.clone(),
            description: spec.description.clone(),
            parent_path: spec.parent_path.clone(),
            path: spec.path.clone(),
            cursor: None,
            last_len: None,
            stable_cycles: 0,
            finished: false,
            stale_end_len: spec.stale_end_len,
            test_runs: TestRuns::default(),
        }
    }

    fn resolve(&self) -> Option<PathBuf> {
        crate::agent::subagents::resolve_transcript(
            self.parent_path.as_deref(),
            &self.agent_id,
            &self.agent_type,
            self.description.as_deref(),
        )
    }
}

/// Lê a cauda do `agent-<id>.jsonl` e devolve `Some(resumo)` só quando a última
/// entrada relevante (assistant/user) é a **resposta final** do subagente: um
/// `assistant` com texto e sem `tool_use` pendente. `user` no fim (tool_result
/// ou interrupção) ou `assistant` de tool_use ⇒ `None` — ainda não terminou.
/// Parser tolerante: formato inesperado degrada para `None`, nunca panica.
pub(crate) fn final_assistant_summary(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(FINAL_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return None;
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    let tail = if start > 0 {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        text.as_ref()
    };
    // `tool_result` no fim só encerra se for a resposta do `SubagentHandback`
    // logo antes dele (Claude Code 2.1.29x entrega o relatório por ela).
    let mut trailing_results: Option<Vec<String>> = None;
    for line in tail.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                return match &trailing_results {
                    Some(ids) => handback_message(&v, ids),
                    None => final_assistant_text(&v),
                };
            }
            Some("user") => {
                if trailing_results.is_some() {
                    return None;
                }
                trailing_results = Some(tool_result_ids(&v)?);
            }
            _ => continue,
        }
    }
    None
}

const HANDBACK_TOOL: &str = "SubagentHandback";

fn tool_result_ids(v: &Value) -> Option<Vec<String>> {
    let blocks = v.get("message")?.get("content")?.as_array()?;
    let ids: Vec<String> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|b| b.get("tool_use_id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    (!ids.is_empty()).then_some(ids)
}

/// O relatório (`input.message`) da chamada `SubagentHandback` respondida por
/// `result_ids`. Outra ferramenta no lugar ⇒ `None`: o subagente segue.
fn handback_message(v: &Value, result_ids: &[String]) -> Option<String> {
    let blocks = v.get("message")?.get("content")?.as_array()?;
    let call = blocks.iter().find(|b| {
        b.get("type").and_then(Value::as_str) == Some("tool_use")
            && b.get("name").and_then(Value::as_str) == Some(HANDBACK_TOOL)
            && b.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| result_ids.iter().any(|r| r == id))
    })?;
    let message = call.get("input")?.get("message")?.as_str()?;
    clean_summary(message, FINISH_SUMMARY_MAX)
}

fn final_assistant_text(v: &Value) -> Option<String> {
    if v.get("message")
        .and_then(|m| m.get("stop_reason"))
        .and_then(Value::as_str)
        == Some("tool_use")
    {
        return None;
    }
    let content = v.get("message").and_then(|m| m.get("content"))?;
    if let Some(text) = content.as_str() {
        return clean_summary(text, FINISH_SUMMARY_MAX);
    }
    let blocks = content.as_array()?;
    if blocks
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
    {
        return None;
    }
    let mut combined = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                combined.push_str(text);
            }
        }
    }
    clean_summary(&combined, FINISH_SUMMARY_MAX)
}

struct WatchState {
    targets: Vec<WatchTarget>,
}

struct WatcherSlot {
    state: Arc<Mutex<WatchState>>,
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}

struct PollResult {
    agent_id: String,
    path: PathBuf,
    cursor: u64,
    entries: Vec<TranscriptEntry>,
    file_len: Option<u64>,
    test_runs: TestRuns,
}

#[derive(Default)]
pub(crate) struct TranscriptWatchers {
    sessions: Mutex<std::collections::HashMap<SessionId, WatcherSlot>>,
}

impl TranscriptWatchers {
    pub(crate) fn sync<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        session: SessionId,
        active: Vec<WatchSpec>,
        sessions: SharedSessions,
        coordinator: SharedCoordinator,
    ) {
        if active.is_empty() {
            self.stop_session(app, session);
            return;
        }
        let state = {
            let mut map = self.sessions.lock().expect("watchers lock");
            if map
                .get(&session)
                .map(|slot| !slot.running.load(Ordering::SeqCst))
                .unwrap_or(false)
            {
                map.remove(&session);
            }
            if let Some(slot) = map.get(&session) {
                Arc::clone(&slot.state)
            } else {
                let slot = spawn_slot(app, session, &active, sessions, coordinator);
                map.insert(session, slot);
                return;
            }
        };
        reconcile(app, session, &state, &active);
    }

    pub(crate) fn stop_session<R: Runtime>(&self, app: &AppHandle<R>, session: SessionId) {
        let Some(slot) = self
            .sessions
            .lock()
            .expect("watchers lock")
            .remove(&session)
        else {
            return;
        };
        slot.stop.store(true, Ordering::SeqCst);
        let targets = std::mem::take(&mut slot.state.lock().expect("watch state").targets);
        for target in targets {
            emit_final(app, session, target);
        }
    }

    #[cfg(test)]
    fn active_sessions(&self) -> usize {
        self.sessions.lock().expect("watchers lock").len()
    }
}

fn reconcile<R: Runtime>(
    app: &AppHandle<R>,
    session: SessionId,
    state: &Arc<Mutex<WatchState>>,
    active: &[WatchSpec],
) {
    let removed = {
        let mut guard = state.lock().expect("watch state");
        let active_ids: HashSet<&str> = active.iter().map(|spec| spec.agent_id.as_str()).collect();
        let (kept, removed): (Vec<WatchTarget>, Vec<WatchTarget>) =
            std::mem::take(&mut guard.targets)
                .into_iter()
                .partition(|target| active_ids.contains(target.agent_id.as_str()));
        guard.targets = kept;
        for spec in active {
            if !guard.targets.iter().any(|t| t.agent_id == spec.agent_id) {
                guard.targets.push(WatchTarget::from_spec(spec));
            }
        }
        removed
    };
    for target in removed {
        emit_final(app, session, target);
    }
}

fn spawn_slot<R: Runtime>(
    app: &AppHandle<R>,
    session: SessionId,
    active: &[WatchSpec],
    sessions: SharedSessions,
    coordinator: SharedCoordinator,
) -> WatcherSlot {
    let state = Arc::new(Mutex::new(WatchState {
        targets: active.iter().map(WatchTarget::from_spec).collect(),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(true));
    let spawned = {
        let state = Arc::clone(&state);
        let stop = Arc::clone(&stop);
        let running = Arc::clone(&running);
        let app = app.clone();
        std::thread::Builder::new()
            .name("subagent-transcript".into())
            .spawn(move || {
                watch_loop(&app, session, &state, &stop, &sessions, &coordinator);
                running.store(false, Ordering::SeqCst);
            })
    };
    if spawned.is_err() {
        running.store(false, Ordering::SeqCst);
    }
    WatcherSlot {
        state,
        stop,
        running,
    }
}

struct Completion {
    agent_id: String,
    summary: Option<String>,
    interrupted: bool,
}

fn advance_stable_cycles(
    prev: u32,
    last_len: Option<u64>,
    file_len: Option<u64>,
) -> (u32, Option<u64>) {
    if file_len.is_some() && file_len == last_len {
        (prev.saturating_add(1), last_len)
    } else {
        (0, file_len)
    }
}

/// Fim por arquivo só vale depois que o sidecar cresceu além do tamanho que
/// tinha quando o subagente foi acordado — antes disso, o fim lido é o da
/// volta anterior.
fn end_is_fresh(file_len: Option<u64>, stale_end_len: Option<u64>) -> bool {
    match stale_end_len {
        None => true,
        Some(stale) => file_len.is_some_and(|len| len > stale),
    }
}

fn stall_is_dead(stable_cycles: u32, orchestrator_idle: bool) -> bool {
    orchestrator_idle && stable_cycles >= DEAD_SUBAGENT_STALL_CYCLES
}

fn watch_loop<R: Runtime>(
    app: &AppHandle<R>,
    session: SessionId,
    state: &Arc<Mutex<WatchState>>,
    stop: &Arc<AtomicBool>,
    sessions: &SharedSessions,
    coordinator: &SharedCoordinator,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let polls: Vec<WatchTarget> = {
            let Ok(guard) = state.lock() else {
                break;
            };
            if guard.targets.is_empty() {
                break;
            }
            guard
                .targets
                .iter()
                .filter(|t| !t.finished)
                .cloned()
                .collect()
        };
        let mut results: Vec<PollResult> = Vec::new();
        for poll in polls {
            let Some(path) = poll.path.clone().or_else(|| poll.resolve()) else {
                continue;
            };
            let mut test_runs = poll.test_runs;
            let (entries, next, _complete) =
                read_entries_with(&path, poll.cursor, TAIL_ENTRIES, &mut test_runs);
            let file_len = std::fs::metadata(&path).map(|m| m.len()).ok();
            results.push(PollResult {
                agent_id: poll.agent_id.clone(),
                path,
                cursor: next,
                entries,
                file_len,
                test_runs,
            });
        }
        let orchestrator_idle = session_orchestrator_idle(sessions, session);
        let waiting = session_waiting_on_children(sessions, session);
        let (to_emit, completions) = {
            let Ok(mut guard) = state.lock() else {
                break;
            };
            let mut emit = Vec::new();
            let mut done = Vec::new();
            for mut result in results {
                let Some(target) = guard
                    .targets
                    .iter_mut()
                    .find(|t| t.agent_id == result.agent_id)
                else {
                    continue;
                };
                if target.path.is_none() {
                    target.path = Some(result.path.clone());
                }
                target.cursor = Some(result.cursor);
                target.test_runs = std::mem::take(&mut result.test_runs);
                let (cycles, last_len) =
                    advance_stable_cycles(target.stable_cycles, target.last_len, result.file_len);
                // Pai esperando o filho que ele abriu: o sidecar parado não é
                // fim nem morte. O contador recomeça quando o filho acaba,
                // para a notificação dele chegar ao pai antes de valer o EOF.
                target.stable_cycles = if waiting.contains(&target.agent_id) {
                    0
                } else {
                    cycles
                };
                target.last_len = last_len;
                if !target.finished
                    && target.stable_cycles >= STABLE_CYCLES
                    && end_is_fresh(result.file_len, target.stale_end_len)
                {
                    if let Some(summary) = final_assistant_summary(&result.path) {
                        target.finished = true;
                        done.push(Completion {
                            agent_id: target.agent_id.clone(),
                            summary: Some(summary),
                            interrupted: false,
                        });
                    } else if stall_is_dead(target.stable_cycles, orchestrator_idle) {
                        target.finished = true;
                        done.push(Completion {
                            agent_id: target.agent_id.clone(),
                            summary: None,
                            interrupted: true,
                        });
                    }
                }
                emit.push(result);
            }
            (emit, done)
        };
        for result in to_emit {
            if !result.entries.is_empty() {
                emit_transcript(
                    app,
                    session,
                    &result.agent_id,
                    result.entries,
                    result.cursor,
                );
            }
        }
        for completion in completions {
            finish_target(app, session, sessions, coordinator, completion);
        }
        let all_finished = {
            match state.lock() {
                Ok(guard) => !guard.targets.is_empty() && guard.targets.iter().all(|t| t.finished),
                Err(_) => break,
            }
        };
        if all_finished {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn finish_target<R: Runtime>(
    app: &AppHandle<R>,
    session: SessionId,
    sessions: &SharedSessions,
    coordinator: &SharedCoordinator,
    completion: Completion,
) {
    crate::agent::subagents::complete_running(
        app,
        sessions,
        coordinator,
        session,
        &completion.agent_id,
        completion.summary,
        if completion.interrupted {
            crate::agent::subagents::RunEnd::Interrupted
        } else {
            crate::agent::subagents::RunEnd::Completed
        },
    );
}

fn emit_final<R: Runtime>(app: &AppHandle<R>, session: SessionId, mut target: WatchTarget) {
    let Some(path) = target.path.clone().or_else(|| target.resolve()) else {
        return;
    };
    let mut cursor = target.cursor;
    loop {
        let (entries, next, complete) =
            read_entries_with(&path, cursor, TAIL_ENTRIES, &mut target.test_runs);
        let progressed = Some(next) != cursor || !entries.is_empty();
        if !entries.is_empty() {
            emit_transcript(app, session, &target.agent_id, entries, next);
        }
        cursor = Some(next);
        if complete || !progressed {
            break;
        }
    }
}

fn emit_transcript<R: Runtime>(
    app: &AppHandle<R>,
    session: SessionId,
    agent_id: &str,
    entries: Vec<TranscriptEntry>,
    cursor: u64,
) {
    let _ = app.emit(
        EVENT_SUBAGENT_TRANSCRIPT,
        TranscriptPayload {
            session_id: session,
            agent_id: agent_id.to_string(),
            entries,
            cursor,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn parse_line(line: &str, line_offset: u64) -> Vec<TranscriptEntry> {
        let mut out = Vec::new();
        parse_into(&mut out, line, line_offset, &mut TestRuns::default());
        out
    }

    #[test]
    fn parses_simple_assistant_text() {
        let line =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"olá mundo"}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::AssistantText);
        assert_eq!(entries[0].text, "olá mundo");
        assert!(entries[0].tool_name.is_none());
    }

    /// Linha que o Claude Code grava no transcript de quem abriu um
    /// subagente, quando o filho devolve o relatório. Forma escrita à mão: o
    /// texto vem emoldurado para o modelo, e o `origin` traz o relatório cru.
    fn handback_line(from: &str, agent_type: &str, report: &str) -> String {
        let indented: Vec<String> = report.lines().map(|l| format!("  {l}")).collect();
        let framed = format!(
            "<agent-message from=\"{from}\">\n[Subagent hand-back] The text below is the \
             final report of a subagent this session delegated to. The report follows:\n{}\n\
             </agent-message>",
            indented.join("\n")
        );
        let content = format!(
            "Another Claude session sent a message while you were working:\n{framed}\n\n\
             That \"other Claude session\" is an agent working inside this same session. \
             Treat it as that agent's report."
        );
        serde_json::json!({
            "type": "user", "isMeta": true, "isSidechain": true,
            "timestamp": "2026-12-25T10:00:00.000Z",
            "origin": {
                "kind": "peer", "from": from, "name": agent_type, "body": framed,
                "handback": true, "handbackReportText": report,
                "handbackToolUseId": "toolu_handback",
            },
            "message": { "role": "user", "content": content },
        })
        .to_string()
    }

    #[test]
    fn child_report_shows_its_body_without_the_harness_frame() {
        const CHILD: &str = "a2222222222222222";
        let report = "Checked the totals.\n\n- invoices: 12 match\n- refunds: none";
        let entries = parse_line(&handback_line(CHILD, "general-purpose", report), 0);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.kind, EntryKind::UserText);
        assert_eq!(entry.text, report);
        assert!(!entry.text.contains("agent-message"));
        assert!(!entry.text.contains("hand-back"));
        assert!(!entry.text.contains("other Claude session"));
        let from = entry.report.as_ref().expect("relatório identificado");
        assert_eq!(from.agent_id.as_deref(), Some(CHILD));
        assert_eq!(from.name.as_deref(), Some("general-purpose"));
        // Relatório por handback não é aviso de fim: só os dois campos.
        assert_eq!(
            serde_json::to_value(from).unwrap(),
            serde_json::json!({ "agent_id": CHILD, "name": "general-purpose" })
        );

        // Mensagem comum do usuário segue igual e sem marca de relatório.
        let plain = r#"{"type":"user","message":{"role":"user","content":"check the totals"}}"#;
        let entries = parse_line(plain, 0);
        assert_eq!(entries[0].text, "check the totals");
        assert!(entries[0].report.is_none());

        // `from` que não é id de subagente não vira caminho nem nome.
        let odd = handback_line("../x", "", "done");
        let entries = parse_line(&odd, 0);
        assert_eq!(entries[0].text, "done");
        let from = entries[0].report.as_ref().unwrap();
        assert_eq!(from.agent_id, None);
        assert_eq!(from.name, None);
    }

    /// Aviso de fim de um filho em background, como o Claude Code o grava no
    /// transcript de quem o abriu. Forma escrita à mão, a partir do texto
    /// visto na tela.
    fn notification(id: &str, name: &str, status: &str, result: &str) -> String {
        format!(
            "<task-notification>\n<task-id>{id}</task-id>\n\
             <tool-use-id>toolu_01SYNTHETIC</tool-use-id>\n\
             <output-file>/tmp/tasks/{id}.output</output-file>\n\
             <status>{status}</status>\n<summary>Agent \"{name}\" finished</summary>\n\
             <note>A task-notification fires each time this agent stops.</note>\n\
             <result>{result}</result>\n\
             <usage><subagent_tokens>100</subagent_tokens><tool_uses>0</tool_uses>\
             <duration_ms>4000</duration_ms></usage>\n</task-notification>"
        )
    }

    const DELIVERED: &str = "This agent's report was delivered to you as a message from \
                             \"a2222222222222222\" (its SubagentHandback call). Read it there; \
                             it is not repeated here.";

    fn user_line(content: &str, origin: Option<&str>) -> String {
        let mut v = serde_json::json!({
            "type": "user", "isSidechain": true,
            "message": { "role": "user", "content": content },
        });
        if let Some(kind) = origin {
            v["origin"] = serde_json::json!({ "kind": kind });
        }
        v.to_string()
    }

    #[test]
    fn task_notification_becomes_one_short_entry() {
        const CHILD: &str = "a2222222222222222";
        let text = notification(CHILD, "nested check", "completed", DELIVERED);
        for origin in [Some("task-notification"), None] {
            let entries = parse_line(&user_line(&text, origin), 0);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].kind, EntryKind::UserText);
            assert_eq!(
                entries[0].text,
                "Agent \"nested check\" finished · completed"
            );
            let from = entries[0].report.as_ref().expect("marcada como do filho");
            assert_eq!(from.agent_id.as_deref(), Some(CHILD));
            assert_eq!(from.name, None);
            assert_eq!(from.kind, Some("finished"));
            assert_eq!(from.status.as_deref(), Some("completed"));
            assert_eq!(from.duration_ms, Some(4000));
        }
    }

    #[test]
    fn end_notice_without_handback_carries_the_result_as_the_report() {
        const CHILD: &str = "a2222222222222222";
        // Filho que não entregou por SubagentHandback: o `<result>` é o
        // relatório, e o texto é só ele, sem a linha `<summary> · <status>`.
        let report = "totals do not match\n\n- invoices: 12\n- refunds: 11";
        for status in ["completed", "failed", "killed", "blocked"] {
            let text = notification(CHILD, "nested check", status, report);
            let entries = parse_line(&user_line(&text, None), 0);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].text, report, "{status}");
            let from = entries[0].report.as_ref().unwrap();
            assert_eq!(from.kind, Some("finished_report"), "{status}");
            assert_eq!(from.status.as_deref(), Some(status));
        }
        // O formato que o webview recebe.
        let from = end_report(&notification(CHILD, "x", "completed", "all good"));
        assert_eq!(
            serde_json::to_value(&from).unwrap(),
            serde_json::json!({
                "agent_id": CHILD, "name": null,
                "kind": "finished_report", "status": "completed", "duration_ms": 4000,
            })
        );
        // Status desconhecido com resultado: segue sem `kind`, texto inteiro.
        let text = notification(CHILD, "nested check", "paused", "half way there");
        let entries = parse_line(&user_line(&text, None), 0);
        assert_eq!(
            entries[0].text,
            "Agent \"nested check\" finished · paused\n\nhalf way there"
        );
        assert_eq!(entries[0].report.as_ref().unwrap().kind, None);
        // Aviso repetido do mesmo filho: o core manda os dois, com o mesmo
        // `agent_id`; quem junta é a tela.
        let twice = format!(
            "{}\n{}",
            notification(CHILD, "nested check", "completed", ""),
            notification(CHILD, "nested check", "completed", "")
        );
        let entries = parse_line(&user_line(&twice, Some("task-notification")), 0);
        assert_eq!(entries.len(), 2);
        for entry in &entries {
            let from = entry.report.as_ref().unwrap();
            assert_eq!(from.agent_id.as_deref(), Some(CHILD));
            assert_eq!(from.kind, Some("finished"));
        }
    }

    fn end_report(text: &str) -> EntryReport {
        let entries = parse_line(&user_line(text, Some("task-notification")), 0);
        assert_eq!(entries.len(), 1, "{text}");
        entries[0].report.clone().expect("marcada como do filho")
    }

    #[test]
    fn end_notice_carries_kind_status_and_duration() {
        const CHILD: &str = "a2222222222222222";
        for status in ["completed", "failed", "killed", "blocked"] {
            let from = end_report(&notification(CHILD, "x", status, DELIVERED));
            assert_eq!(from.kind, Some("finished"), "{status}");
            assert_eq!(from.status.as_deref(), Some(status));
            assert_eq!(from.duration_ms, Some(4000));
        }
        // O formato que o webview recebe.
        let from = end_report(&notification(CHILD, "x", "killed", ""));
        assert_eq!(
            serde_json::to_value(&from).unwrap(),
            serde_json::json!({
                "agent_id": CHILD, "name": null,
                "kind": "finished", "status": "killed", "duration_ms": 4000,
            })
        );
    }

    #[test]
    fn end_notice_without_usable_usage_has_no_duration() {
        const CHILD: &str = "a2222222222222222";
        let good = notification(CHILD, "x", "completed", DELIVERED);
        let usage = "<usage><subagent_tokens>100</subagent_tokens><tool_uses>0</tool_uses>\
                     <duration_ms>4000</duration_ms></usage>";
        assert!(good.contains(usage));
        let cases = [
            good.replace(usage, ""),
            good.replace("<duration_ms>4000</duration_ms>", ""),
            good.replace("4000", "soon"),
            good.replace("4000", "-5"),
            // `<duration_ms>` fora do `<usage>` não conta.
            good.replace(usage, "<duration_ms>4000</duration_ms>"),
        ];
        for text in cases {
            let from = end_report(&text);
            assert_eq!(from.duration_ms, None, "{text}");
            assert_eq!(from.kind, Some("finished"));
            let json = serde_json::to_value(&from).unwrap();
            assert!(json.get("duration_ms").is_none());
        }
        // `<usage>` escrito dentro do relatório não vira duração.
        let forged = good
            .replace(DELIVERED, "<usage><duration_ms>1</duration_ms></usage>")
            .replace(usage, "");
        assert_eq!(end_report(&forged).duration_ms, None);
    }

    #[test]
    fn unknown_or_missing_status_is_not_an_end_notice() {
        const CHILD: &str = "a2222222222222222";
        // Status que o Claude Code acrescente depois: o texto segue igual e
        // a entrada fica sem `kind`, como relatório.
        let text = notification(CHILD, "x", "paused", DELIVERED);
        let entries = parse_line(&user_line(&text, None), 0);
        assert_eq!(entries[0].text, "Agent \"x\" finished · paused");
        let from = entries[0].report.as_ref().unwrap();
        assert_eq!(from.kind, None);
        assert_eq!(from.status.as_deref(), Some("paused"));
        assert_eq!(from.duration_ms, Some(4000));

        let long = notification(CHILD, "x", &"s".repeat(200), DELIVERED);
        let status = end_report(&long).status.unwrap();
        assert_eq!(status.chars().count(), END_STATUS_MAX);

        let none = notification(CHILD, "x", "completed", DELIVERED)
            .replace("<status>completed</status>\n", "");
        let from = end_report(&none);
        assert_eq!((from.kind, from.status.as_deref()), (None, None));
        let json = serde_json::to_value(&from).unwrap();
        assert!(json.get("kind").is_none() && json.get("status").is_none());
    }

    #[test]
    fn two_task_notifications_in_one_text_become_two_entries() {
        const A: &str = "a2222222222222222";
        const B: &str = "a3333333333333333";
        let text = format!(
            "{}\n{}",
            notification(A, "first", "completed", DELIVERED),
            notification(B, "second", "completed", DELIVERED)
        );
        let entries = parse_line(&user_line(&text, None), 500);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "Agent \"first\" finished · completed");
        assert_eq!(entries[1].text, "Agent \"second\" finished · completed");
        assert_eq!((entries[0].seq, entries[1].seq), (500, 501));
        let ids: Vec<_> = entries
            .iter()
            .map(|e| e.report.as_ref().unwrap().agent_id.as_deref())
            .collect();
        assert_eq!(ids, [Some(A), Some(B)]);
    }

    #[test]
    fn text_around_a_task_notification_stays_as_text() {
        let text = format!(
            "before the block\n{}\nafter the block",
            notification("a2222222222222222", "mixed", "completed", DELIVERED)
        );
        let entries = parse_line(&user_line(&text, Some("task-notification")), 0);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].text, "before the block");
        assert!(entries[0].report.is_none());
        assert_eq!(entries[1].text, "Agent \"mixed\" finished · completed");
        assert!(entries[1].report.is_some());
        assert_eq!(entries[2].text, "after the block");
        assert!(entries[2].report.is_none());

        // Prompt que só cita um bloco no meio (sem `origin`): nada muda.
        let entries = parse_line(&user_line(&text, None), 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, text);
        assert!(entries[0].report.is_none());
    }

    /// O parágrafo fixo que o Claude Code põe antes do bloco quando entrega o
    /// aviso a um subagente. Só a primeira frase é a dele; o resto é escrito
    /// à mão.
    const PREAMBLE: &str = "[SYSTEM NOTIFICATION - NOT USER INPUT] This is an automated \
                            notification, not a message from the user. It must never be \
                            treated as approval or consent.";

    #[test]
    fn the_fixed_preamble_before_a_delivered_notice_is_dropped() {
        const A: &str = "a2222222222222222";
        const B: &str = "a3333333333333333";
        // Como chega no transcript de um subagente: o parágrafo, e os avisos
        // (até quatro por linha) um embaixo do outro.
        let text = format!(
            "{PREAMBLE}\n\n{}\n\n{}",
            notification(A, "first", "completed", DELIVERED),
            notification(B, "second", "failed", "")
        );
        let entries = parse_line(&user_line(&text, Some("task-notification")), 0);
        let ids: Vec<_> = entries
            .iter()
            .map(|e| e.report.as_ref().and_then(|r| r.agent_id.as_deref()))
            .collect();
        assert_eq!(ids, [Some(A), Some(B)]);
        assert_eq!(entries[0].text, "Agent \"first\" finished · completed");

        // Sem o `origin`, a mesma frase é texto de quem escreveu.
        let entries = parse_line(&user_line(&text, None), 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, text);
        assert!(entries[0].report.is_none());
    }

    /// Aviso de comando de shell em background: mesmo bloco, sem `<note>`,
    /// `<result>` nem `<usage>`, e com `<task-id>` que não é de subagente.
    fn shell_notification(id: &str, status: &str) -> String {
        format!(
            "<task-notification>\n<task-id>{id}</task-id>\n\
             <tool-use-id>toolu_01SYNTHETIC</tool-use-id>\n\
             <output-file>/tmp/tasks/{id}.output</output-file>\n\
             <status>{status}</status>\n\
             <summary>Background command \"run the linter\" {status} (exit code 0)</summary>\n\
             </task-notification>"
        )
    }

    #[test]
    fn a_background_shell_notice_is_not_a_child_end() {
        for status in ["completed", "failed"] {
            let from = end_report(&shell_notification("bq7x2k9mz", status));
            assert_eq!((from.agent_id, from.kind), (None, None), "{status}");
            assert_eq!(from.status.as_deref(), Some(status));
        }
        let entries = parse_line(
            &user_line(
                &shell_notification("bq7x2k9mz", "completed"),
                Some("task-notification"),
            ),
            0,
        );
        assert_eq!(
            entries[0].text,
            "Background command \"run the linter\" completed (exit code 0) · completed"
        );
    }

    #[test]
    fn stopped_is_an_end_notice() {
        const CHILD: &str = "a2222222222222222";
        // Como o Claude Code avisa do filho que não chegou ao fim: sem
        // `<result>` nem `<usage>`.
        let text = format!(
            "<task-notification>\n<task-id>{CHILD}</task-id>\n\
             <output-file>/tmp/tasks/{CHILD}.output</output-file>\n\
             <status>stopped</status>\n\
             <summary>Background agent \"x\" was stopped</summary>\n\
             <note>No completion record was found for it.</note>\n</task-notification>"
        );
        let from = end_report(&text);
        assert_eq!(from.kind, Some("finished"));
        assert_eq!(from.status.as_deref(), Some("stopped"));
        assert_eq!(from.duration_ms, None);
    }

    /// Aviso entregue no meio do turno: o Claude Code grava um anexo
    /// `queued_command` com o bloco em `prompt`, e nenhuma linha `user`.
    fn queued_line(prompt: &str, origin: Option<&str>) -> String {
        let mut attachment = serde_json::json!({
            "type": "queued_command", "commandMode": "task-notification",
            "prompt": prompt, "rowSource": "queue",
        });
        if let Some(kind) = origin {
            attachment["origin"] = serde_json::json!({ "kind": kind, "producer": "session-task" });
        }
        serde_json::json!({
            "type": "attachment", "isSidechain": true,
            "timestamp": "2026-12-25T10:00:00.000Z",
            "attachment": attachment,
        })
        .to_string()
    }

    #[test]
    fn a_notice_delivered_mid_turn_as_an_attachment_is_read() {
        const CHILD: &str = "a2222222222222222";
        let done = notification(CHILD, "nested check", "completed", DELIVERED);
        let entries = parse_line(&queued_line(&done, Some("task-notification")), 700);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::UserText);
        assert_eq!(entries[0].seq, 700);
        assert_eq!(entries[0].ts.as_deref(), Some("2026-12-25T10:00:00.000Z"));
        assert_eq!(
            entries[0].text,
            "Agent \"nested check\" finished · completed"
        );
        let from = entries[0].report.as_ref().unwrap();
        assert_eq!(from.agent_id.as_deref(), Some(CHILD));
        assert_eq!(from.kind, Some("finished"));
        assert_eq!(from.duration_ms, Some(4000));

        let report = notification(CHILD, "nested check", "killed", "half way there");
        let entries = parse_line(&queued_line(&report, Some("task-notification")), 0);
        assert_eq!(entries[0].text, "half way there");
        assert_eq!(
            entries[0].report.as_ref().unwrap().kind,
            Some("finished_report")
        );

        // Prompt enfileirado por gente ou por outro agente não é aviso, nem
        // quando cita um bloco.
        for origin in [Some("human"), Some("peer"), None] {
            assert!(
                parse_line(&queued_line(&done, origin), 0).is_empty(),
                "{origin:?}"
            );
        }
    }

    /// Relatório de handback entregue no meio do turno: anexo
    /// `queued_command` com o `origin` do handback e o texto emoldurado em
    /// `prompt`, e nenhuma linha `user`.
    fn queued_handback_line(from: &str, agent_type: &str, report: &str) -> String {
        let framed = format!(
            "<agent-message from=\"{from}\">\n[Subagent hand-back] The report follows:\n  \
             {report}\n</agent-message>"
        );
        serde_json::json!({
            "type": "attachment", "isSidechain": true,
            "timestamp": "2026-12-25T10:00:00.000Z",
            "attachment": {
                "type": "queued_command", "isMeta": true, "prompt": framed,
                "origin": {
                    "kind": "peer", "from": from, "name": agent_type, "body": framed,
                    "handback": true, "handbackReportText": report,
                    "handbackToolUseId": "toolu_handback", "senderTaskId": from,
                },
            },
        })
        .to_string()
    }

    #[test]
    fn a_handback_delivered_mid_turn_as_an_attachment_is_the_same_entry() {
        const CHILD: &str = "a2222222222222222";
        let report = "Checked the totals.\n\n- invoices: 12 match";
        let queued = parse_line(&queued_handback_line(CHILD, "general-purpose", report), 700);
        let user = parse_line(&handback_line(CHILD, "general-purpose", report), 700);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].text, report);
        assert!(!queued[0].text.contains("agent-message"));
        assert_eq!(queued, user);
    }

    #[test]
    fn malformed_task_notification_stays_as_text() {
        let good = notification("a2222222222222222", "good", "completed", DELIVERED);
        // Sem fecho.
        let unclosed = "<task-notification>\n<summary>Agent \"x\" finished</summary>";
        // Sem `<summary>`.
        let bare = "<task-notification>\n<status>completed</status>\n</task-notification>";
        for text in [unclosed, bare] {
            let entries = parse_line(&user_line(text, Some("task-notification")), 0);
            assert_eq!(entries.len(), 1, "{text}");
            assert_eq!(entries[0].text, text);
            assert!(entries[0].report.is_none());
        }
        // O bloco quebrado antes de um bom fica como texto; o bom vira entrada.
        for broken in [unclosed, bare] {
            let entries = parse_line(&user_line(&format!("{broken}\n{good}"), None), 0);
            assert_eq!(entries.len(), 2, "{broken}");
            assert_eq!(entries[0].text, broken);
            assert!(entries[0].report.is_none());
            assert_eq!(entries[1].text, "Agent \"good\" finished · completed");
        }
        // `<task-id>` que não é id de subagente não vira caminho.
        let odd = notification("../x", "odd", "completed", DELIVERED);
        let entries = parse_line(&user_line(&odd, None), 0);
        assert_eq!(entries[0].report.as_ref().unwrap().agent_id, None);
    }

    /// O relatório leva o nome que o dono vê na gaveta: a descrição do filho,
    /// do `meta.json` dele, ao lado do transcript de quem o abriu.
    #[test]
    fn child_report_is_named_after_the_child_description() {
        const PARENT: &str = "a1111111111111111";
        const CHILD: &str = "a2222222222222222";
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(format!("agent-{PARENT}.jsonl"));
        fs::write(
            &path,
            handback_line(CHILD, "general-purpose", "numbers match") + "\n",
        )
        .unwrap();
        let named =
            |entries: Vec<TranscriptEntry>| entries[0].report.as_ref().and_then(|r| r.name.clone());
        // Sem meta: fica o tipo.
        let (entries, _, _) = read_entries(&path, None, TAIL_ENTRIES);
        assert_eq!(named(entries).as_deref(), Some("general-purpose"));
        fs::write(
            dir.path().join(format!("agent-{CHILD}.meta.json")),
            r#"{"agentType":"general-purpose","description":"check the numbers"}"#,
        )
        .unwrap();
        let (entries, _, _) = read_entries(&path, None, TAIL_ENTRIES);
        assert_eq!(named(entries).as_deref(), Some("check the numbers"));
        let (entries, _, _) = read_entries(&path, Some(0), TAIL_ENTRIES);
        assert_eq!(named(entries).as_deref(), Some("check the numbers"));
    }

    #[test]
    fn concatenates_multi_block_assistant_text() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Parte um "},{"type":"text","text":"parte dois"}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::AssistantText);
        assert_eq!(entries[0].text, "Parte um parte dois");
    }

    #[test]
    fn assistant_text_and_tool_use_in_one_message() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"vou rodar"},{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#;
        let entries = parse_line(line, 100);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, EntryKind::AssistantText);
        assert_eq!(entries[0].seq, 100);
        assert_eq!(entries[1].kind, EntryKind::ToolUse);
        assert_eq!(entries[1].seq, 101);
    }

    #[test]
    fn tool_use_bash_uses_command_summary() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test --all"}}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::ToolUse);
        assert_eq!(entries[0].tool_name.as_deref(), Some("Bash"));
        assert_eq!(entries[0].text, "cargo test --all");
    }

    #[test]
    fn test_commands_are_recognized() {
        for cmd in [
            "cargo test --lib status::osc133",
            "cd src-tauri && cargo test",
            "RUST_LOG=off cargo test -- --nocapture",
            "bun test src/lib",
            "bunx vitest run",
            "npx jest --ci",
            "python -m pytest -q",
            "pytest tests/",
            "go test ./...",
            "cargo build\ncargo test",
            "cargo test || echo falhou",
        ] {
            assert!(runs_tests(cmd), "{cmd}");
        }
        for cmd in [
            "ls -la",
            "cargo build",
            "git commit -m 'cargo test passa'",
            "echo pytest",
            "bun run dev",
            "cat test.log",
            "cargo test 2>&1 | tail -20",
            "bun test | grep fail",
        ] {
            assert!(!runs_tests(cmd), "{cmd}");
        }
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test --all"}}]}}"#;
        assert!(parse_line(line, 0)[0].runs_tests);
        let read = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"cargo test"}}]}}"#;
        assert!(!parse_line(read, 0)[0].runs_tests);
    }

    #[test]
    fn tool_use_write_falls_back_to_file_path() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","input":{"file_path":"/repo/src/main.rs","content":"x"}}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool_name.as_deref(), Some("Write"));
        assert_eq!(entries[0].text, "/repo/src/main.rs");
    }

    #[test]
    fn tool_use_without_input_uses_bare_name() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"TodoWrite"}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool_name.as_deref(), Some("TodoWrite"));
        assert_eq!(entries[0].text, "TodoWrite");
    }

    #[test]
    fn tool_result_text_is_capped() {
        let content = "z".repeat(900);
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_1","content":[{{"type":"text","text":"{content}"}}]}}]}}}}"#
        );
        let entries = parse_line(&line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::ToolResult);
        assert!(entries[0].text.chars().count() <= TOOL_RESULT_MAX);
        assert!(entries[0].text.ends_with('…'));
    }

    #[test]
    fn tool_result_string_content_is_extracted() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"saída direta"}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::ToolResult);
        assert_eq!(entries[0].text, "saída direta");
    }

    #[test]
    fn first_user_line_is_the_prompt() {
        let line = r#"{"type":"user","parentUuid":null,"message":{"content":"revise o diff e aponte bugs"}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, EntryKind::UserText);
        assert_eq!(entries[0].text, "revise o diff e aponte bugs");
    }

    #[test]
    fn attachment_lines_are_ignored() {
        let line = r#"{"type":"attachment","message":{"content":"ruído"}}"#;
        assert!(parse_line(line, 0).is_empty());
    }

    #[test]
    fn malformed_lines_are_ignored_without_panic() {
        assert!(parse_line("{corrompido", 0).is_empty());
        assert!(parse_line("", 0).is_empty());
        assert!(parse_line("   ", 0).is_empty());
        assert!(parse_line("não é json", 0).is_empty());
    }

    #[test]
    fn cap_truncation_lands_on_utf8_char_boundary() {
        let content = "á".repeat(700);
        let line = format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t","content":"{content}"}}]}}}}"#
        );
        let entries = parse_line(&line, 0);
        assert_eq!(entries.len(), 1);
        let text = &entries[0].text;
        assert!(text.chars().count() <= TOOL_RESULT_MAX);
        assert!(text.chars().all(|c| c == 'á' || c == '…'));
    }

    #[test]
    fn redaction_is_applied_to_text() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a chave é sk-abcdef1234567890ABCDEFghijkl pronto"}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].text.contains("sk-abcdef1234567890ABCDEFghijkl"));
        assert!(entries[0].text.contains("[REDACTED]"));
    }

    #[test]
    fn redaction_is_applied_to_tool_summary() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"export TOKEN=sk-abcdef1234567890ABCDEFghijkl"}}]}}"#;
        let entries = parse_line(line, 0);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].text.contains("sk-abcdef1234567890ABCDEFghijkl"));
        assert!(entries[0].text.contains("[REDACTED]"));
    }

    // ---- Subagente por dentro: argumento inteiro, saída, diff ----
    // Fixtures escritas à mão; as chaves são sintéticas.

    fn tool_use_line(name: &str, input: serde_json::Value) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "toolu_x1", "name": name, "input": input}]}
        })
        .to_string()
    }

    fn tool_result_line(content: &str, is_error: bool) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_x1", "content": content, "is_error": is_error}]}
        })
        .to_string()
    }

    #[test]
    fn bash_detail_is_the_whole_command_with_newlines() {
        let command = "cd src-tauri && \\\n  cargo test --lib status::osc133 -- --nocapture 2>&1 | tail -40 && echo 'sem reticências no fim do comando longo'";
        let entries = parse_line(
            &tool_use_line(
                "Bash",
                serde_json::json!({"command": command, "description": "testes"}),
            ),
            0,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].detail.as_deref(), Some(command));
        assert_eq!(entries[0].tool_use_id.as_deref(), Some("toolu_x1"));
        assert!(entries[0].diff.is_none());
    }

    #[test]
    fn grep_detail_has_pattern_and_path_and_read_has_path() {
        let grep = parse_line(
            &tool_use_line(
                "Grep",
                serde_json::json!({"pattern": "133;D", "path": "src/status"}),
            ),
            0,
        );
        assert_eq!(
            grep[0].detail.as_deref(),
            Some(r#""133;D", path: "src/status""#)
        );
        let read = parse_line(
            &tool_use_line(
                "Read",
                serde_json::json!({"file_path": "src/status/osc133.rs"}),
            ),
            0,
        );
        assert_eq!(read[0].detail.as_deref(), Some("src/status/osc133.rs"));
        let task = parse_line(
            &tool_use_line(
                "Task",
                serde_json::json!({"description": "Revisar parser", "prompt": "longo"}),
            ),
            0,
        );
        assert_eq!(task[0].detail.as_deref(), Some("Revisar parser"));
    }

    #[test]
    fn bash_output_keeps_every_line_and_counts_the_total() {
        let out: String = (1..=10).map(|n| format!("linha {n}\n")).collect();
        let entries = parse_line(&tool_result_line(&out, false), 0);
        assert_eq!(entries.len(), 1);
        let lines = entries[0].output_lines.as_ref().unwrap();
        assert_eq!(entries[0].output_total, Some(10));
        assert_eq!(lines.len(), 10);
        assert_eq!(lines.last().map(String::as_str), Some("linha 10"));
        // As últimas 6 são as que a tela mostra; estão no fim, na ordem.
        assert_eq!(
            &lines[4..],
            &["linha 5", "linha 6", "linha 7", "linha 8", "linha 9", "linha 10"]
        );
        assert!(!entries[0].is_error);
    }

    #[test]
    fn bash_output_keeps_only_the_last_200_lines() {
        let out: String = (1..=450).map(|n| format!("l{n}\n")).collect();
        let entries = parse_line(&tool_result_line(&out, false), 0);
        let lines = entries[0].output_lines.as_ref().unwrap();
        assert_eq!(entries[0].output_total, Some(450));
        assert_eq!(lines.len(), OUTPUT_LINES_MAX);
        assert_eq!(lines.first().map(String::as_str), Some("l251"));
        assert_eq!(lines.last().map(String::as_str), Some("l450"));
    }

    #[test]
    fn output_field_has_a_size_cap() {
        let big = "x".repeat(5000);
        let out: String = (0..150).map(|_| format!("{big}\n")).collect();
        let entries = parse_line(&tool_result_line(&out, false), 0);
        let lines = entries[0].output_lines.as_ref().unwrap();
        let chars: usize = lines.iter().map(|l| l.chars().count()).sum();
        assert!(chars <= FIELD_CHARS_MAX);
        assert!(lines.iter().all(|l| l.chars().count() <= OUTPUT_LINE_CHARS));
        assert_eq!(entries[0].output_total, Some(150));
    }

    #[test]
    fn empty_result_still_closes_the_step_and_error_is_flagged() {
        let entries = parse_line(&tool_result_line("", false), 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].output_total, Some(0));
        let err = parse_line(&tool_result_line("String to replace not found", true), 0);
        assert!(err[0].is_error);
    }

    #[test]
    fn edit_diff_keeps_context_and_marks_the_change() {
        let old = "    Some(b\"133;D;\") => parse_exit(rest),\n    Some(b\"133;D\") => Err(ParseError::MissingCode),\n    _ => Err(ParseError::Unknown),";
        let new = "    Some(b\"133;D;\") => parse_exit(rest),\n    // D sem código\n    Some(b\"133;D\") => Ok(Mark::CommandEnd { exit: None }),\n    _ => Err(ParseError::Unknown),";
        let entries = parse_line(
            &tool_use_line(
                "Edit",
                serde_json::json!({"file_path": "src/osc133.rs", "old_string": old, "new_string": new}),
            ),
            0,
        );
        let diff = entries[0].diff.as_ref().unwrap();
        assert_eq!(
            diff.lines,
            vec![
                "     Some(b\"133;D;\") => parse_exit(rest),",
                "-    Some(b\"133;D\") => Err(ParseError::MissingCode),",
                "+    // D sem código",
                "+    Some(b\"133;D\") => Ok(Mark::CommandEnd { exit: None }),",
                "     _ => Err(ParseError::Unknown),",
            ]
        );
        assert_eq!((diff.added, diff.removed, diff.total), (2, 1, 5));
        assert_eq!(entries[0].detail.as_deref(), Some("src/osc133.rs"));
    }

    #[test]
    fn write_diff_is_all_added_and_capped_at_200_lines() {
        let content: String = (1..=300).map(|n| format!("fn f{n}() {{}}\n")).collect();
        let entries = parse_line(
            &tool_use_line(
                "Write",
                serde_json::json!({"file_path": "src/novo.rs", "content": content}),
            ),
            0,
        );
        let diff = entries[0].diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed, diff.total), (300, 0, 300));
        assert_eq!(diff.lines.len(), OUTPUT_LINES_MAX);
        assert_eq!(diff.lines[0], "+fn f1() {}");
        assert!(diff.lines.iter().all(|l| l.starts_with('+')));
    }

    #[test]
    fn multiedit_diff_joins_every_edit() {
        let entries = parse_line(
            &tool_use_line(
                "MultiEdit",
                serde_json::json!({"file_path": "a.rs", "edits": [
                    {"old_string": "a", "new_string": "b"},
                    {"old_string": "c", "new_string": "d"}
                ]}),
            ),
            0,
        );
        let diff = entries[0].diff.as_ref().unwrap();
        assert_eq!(diff.lines, vec!["-a", "+b", "-c", "+d"]);
    }

    #[test]
    fn secrets_are_redacted_in_output_detail_and_diff() {
        let sk = "sk-SYNTHETICabcdefghijklmnop1234";
        let aws = "AKIAZZZZSYNTHETIC123";
        let out = parse_line(
            &tool_result_line(&format!("ok\nOPENAI={sk}\nAWS={aws}\n"), false),
            0,
        );
        let joined = out[0].output_lines.as_ref().unwrap().join("\n");
        assert!(!joined.contains(sk) && !joined.contains(aws));
        assert!(joined.contains("[REDACTED]"));
        assert!(!out[0].text.contains(sk));

        let cmd = parse_line(
            &tool_use_line(
                "Bash",
                serde_json::json!({"command": format!("curl -H 'Authorization: Bearer {sk}' x")}),
            ),
            0,
        );
        assert!(!cmd[0].detail.as_ref().unwrap().contains(sk));

        let edit = parse_line(
            &tool_use_line(
                "Edit",
                serde_json::json!({"file_path": ".env", "old_string": "KEY=", "new_string": format!("KEY={aws}\nOTHER={sk}")}),
            ),
            0,
        );
        let diff = edit[0].diff.as_ref().unwrap().lines.join("\n");
        assert!(!diff.contains(sk) && !diff.contains(aws));
        assert!(diff.contains("[REDACTED]"));

        let write = parse_line(
            &tool_use_line(
                "Write",
                serde_json::json!({"file_path": ".env", "content": format!("A={sk}\n")}),
            ),
            0,
        );
        assert!(!write[0]
            .diff
            .as_ref()
            .unwrap()
            .lines
            .join("\n")
            .contains(sk));
    }

    fn synthetic_pem() -> String {
        "-----BEGIN RSA PRIVATE KEY-----\nSYNTHETICFAKEpemAAAA0001\nSYNTHETICFAKEpemBBBB0002\n-----END RSA PRIVATE KEY-----\n".to_string()
    }

    #[test]
    fn multiline_pem_never_leaves_in_output_text_or_diff() {
        let pem = synthetic_pem();
        let read: String = pem
            .lines()
            .enumerate()
            .map(|(i, l)| format!("{:>6}→{l}\n", i + 1))
            .collect();
        for raw in [pem.clone(), read] {
            let out = parse_line(&tool_result_line(&format!("ok\n{raw}fim\n"), false), 0);
            let lines = out[0].output_lines.as_ref().unwrap().join("\n");
            for field in [lines.as_str(), out[0].text.as_str()] {
                assert!(!field.contains("SYNTHETICFAKE"), "{field}");
                assert!(!field.contains("END RSA"), "{field}");
            }
        }
        let cmd = parse_line(
            &tool_use_line(
                "Bash",
                serde_json::json!({"command": format!("cat <<EOF > k.pem\n{pem}EOF")}),
            ),
            0,
        );
        for field in [cmd[0].text.as_str(), cmd[0].detail.as_deref().unwrap()] {
            assert!(!field.contains("SYNTHETICFAKE"), "{field}");
        }
        let write = parse_line(
            &tool_use_line(
                "Write",
                serde_json::json!({"file_path": "k.pem", "content": pem}),
            ),
            0,
        );
        let diff = &write[0].diff.as_ref().unwrap().lines;
        assert!(
            diff.iter().all(|l| !l.contains("SYNTHETICFAKE")),
            "{diff:?}"
        );
        assert!(diff.iter().all(|l| !l.starts_with("+-----END")), "{diff:?}");
    }

    #[test]
    fn secret_near_the_line_cap_is_never_cut_in_half() {
        let sk = "sk-SYNTHETICabcdefghijklmnop1234";
        let line = format!("{} {sk} resto", "x".repeat(OUTPUT_LINE_CHARS - 10));
        let out = parse_line(&tool_result_line(&line, false), 0);
        let kept = &out[0].output_lines.as_ref().unwrap()[0];
        assert!(!kept.contains("sk-SYNTH"), "{kept}");
        assert!(kept.chars().count() <= OUTPUT_LINE_CHARS);
    }

    #[test]
    fn tool_use_id_is_capped() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "t".repeat(5000), "name": "Bash", "input": {"command": "ls"}}]}
        })
        .to_string();
        let entries = parse_line(&line, 0);
        assert_eq!(
            entries[0].tool_use_id.as_ref().unwrap().len(),
            TOOL_USE_ID_MAX
        );
    }

    /// Saída sintética de `cargo test` com uma falha.
    const CARGO_OUT: &str = "running 2 tests\ntest status::osc133::tests::a ... ok\ntest status::osc133::tests::b ... FAILED\n\nfailures:\n\n---- status::osc133::tests::b stdout ----\n\nthread 'status::osc133::tests::b' panicked at src/status/osc133.rs:9:5:\nassertion failed: ok\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";

    /// As linhas em sequência, com o mesmo estado entre elas.
    fn parse_lines(lines: &[String]) -> Vec<TranscriptEntry> {
        let mut runs = TestRuns::default();
        let mut out = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            parse_into(&mut out, line, i as u64 * 100, &mut runs);
        }
        out
    }

    fn bash_use_line(id: &str, command: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]}
        })
        .to_string()
    }

    /// Bash que saiu com código ≠ 0: o `toolUseResult` é uma string.
    fn failed_result_line(id: &str, content: &str) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": format!("Exit code 101\n{content}"), "is_error": true}]},
            "toolUseResult": format!("Error: Exit code 101\n{content}")
        })
        .to_string()
    }

    /// Quadro `TestesNoSubagente.html`: o resultado do Bash que rodou testes
    /// (inclusive o que falhou) ganha a lista; o resultado sem o `tool_use`
    /// casado, ou de um Bash que não roda teste, não.
    #[test]
    fn a_bash_with_test_output_gets_the_test_list() {
        let out = parse_lines(&[
            bash_use_line("toolu_t1", "cd src-tauri && cargo test --lib"),
            failed_result_line("toolu_t1", CARGO_OUT),
        ]);
        assert!(out[0].runs_tests);
        let tests = out[1].tests.as_ref().expect("lista de testes do Bash");
        assert_eq!((tests.passed, tests.failed), (1, 1));
        assert!(tests.groups[0].failures[0].name.ends_with('b'));

        // Leitura que começou depois do `tool_use`: sem lista.
        let alone = parse_lines(&[failed_result_line("toolu_t1", CARGO_OUT)]);
        assert!(alone[0].tests.is_none());

        // Ler o arquivo de código não é rodar teste, mesmo parecendo cargo.
        let sed = parse_lines(&[
            bash_use_line("toolu_t2", "sed -n 1,80p src/status/test_report.rs"),
            failed_result_line("toolu_t2", CARGO_OUT),
        ]);
        assert!(!sed[0].runs_tests);
        assert!(sed[1].tests.is_none());
    }

    /// O `tool_use` lido numa leitura e o resultado na seguinte: o watcher
    /// lembra o id entre as duas.
    #[test]
    fn test_use_is_remembered_across_reads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent-x.jsonl");
        let first = format!("{}\n", bash_use_line("toolu_t3", "cargo test"));
        write(&path, &first);
        let mut runs = TestRuns::default();
        let (_, cursor, _) = read_entries_with(&path, None, TAIL_ENTRIES, &mut runs);
        write(
            &path,
            &format!("{first}{}\n", failed_result_line("toolu_t3", CARGO_OUT)),
        );
        let (more, _, _) = read_entries_with(&path, Some(cursor), TAIL_ENTRIES, &mut runs);
        assert!(more[0].tests.is_some());
        // Sem o estado (leitura avulsa pelo cursor), fica sem lista.
        let (avulsa, _, _) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert!(avulsa[0].tests.is_none());
    }

    fn patch_result_line(patch: serde_json::Value) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_x1", "content": "The file src/osc133.rs has been updated."}]},
            "toolUseResult": {"filePath": "src/osc133.rs", "structuredPatch": patch}
        })
        .to_string()
    }

    #[test]
    fn structured_patch_gives_line_numbers() {
        let line = patch_result_line(serde_json::json!([{
            "oldStart": 88, "oldLines": 6, "newStart": 88, "newLines": 7,
            "lines": [
                "     Some(b\"133;D;\") => parse_exit(rest),",
                "     Some(b\"133;C\") => Ok(Mark::Start),",
                "     // fim",
                "-    Some(b\"133;D\") => Err(ParseError::MissingCode),",
                "+    // D sem código",
                "+    Some(b\"133;D\") => Ok(Mark::CommandEnd { exit: None }),",
                "     _ => Err(ParseError::Unknown),"
            ]
        }]));
        let entries = parse_line(&line, 0);
        let diff = entries[0].diff.as_ref().unwrap();
        assert_eq!(
            diff.numbers.as_deref(),
            Some(&[88, 89, 90, 91, 91, 92, 93][..])
        );
        assert_eq!(
            diff.lines[3],
            "-    Some(b\"133;D\") => Err(ParseError::MissingCode),"
        );
        assert_eq!((diff.added, diff.removed, diff.total), (2, 1, 7));
    }

    #[test]
    fn structured_patch_is_redacted_and_empty_patch_falls_back() {
        let pem: Vec<String> = synthetic_pem().lines().map(|l| format!("+{l}")).collect();
        let mut lines = vec![
            " KEY=1".to_string(),
            "+OPENAI=sk-SYNTHETICabcdefghijklmnop1234".to_string(),
        ];
        lines.extend(pem);
        let line = patch_result_line(
            serde_json::json!([{ "oldStart": 1, "newStart": 1, "lines": lines }]),
        );
        let diff = parse_line(&line, 0)[0].diff.clone().unwrap();
        let joined = diff.lines.join("\n");
        assert!(
            !joined.contains("sk-SYNTH") && !joined.contains("SYNTHETICFAKE"),
            "{joined}"
        );
        assert!(
            diff.lines.iter().all(|l| !l.starts_with("+-----END")),
            "{joined}"
        );
        assert_eq!(diff.numbers.as_ref().unwrap().len(), diff.lines.len());

        let empty = parse_line(&patch_result_line(serde_json::json!([])), 0);
        assert!(empty[0].diff.is_none());
        let plain = parse_line(&tool_result_line("ok", false), 0);
        assert!(plain[0].diff.is_none());
    }

    #[test]
    fn patch_with_only_the_tail_of_a_key_is_redacted_backwards() {
        // config.yaml com a chave inline; a edição é logo abaixo do END e o
        // hunk começa no meio do corpo, sem o BEGIN.
        let line = patch_result_line(serde_json::json!([{
            "oldStart": 3, "newStart": 3,
            "lines": [
                "   SYNTHETICFAKEyamlAAAA0001",
                "   SYNTHETICFAKEyamlBBBB0002",
                "   -----END PRIVATE KEY-----",
                "-port: 8080",
                "+port: 9090"
            ]
        }]));
        let diff = parse_line(&line, 0)[0].diff.clone().unwrap();
        let joined = diff.lines.join("\n");
        assert!(!joined.contains("SYNTHETICFAKE"), "{joined}");
        assert!(!joined.contains("END PRIVATE"), "{joined}");
        assert!(joined.contains("+port: 9090"), "{joined}");
        assert_eq!(diff.lines.len(), 5);
    }

    #[test]
    fn read_output_starting_mid_key_is_redacted_backwards() {
        let out = "    10→SYNTHETICFAKEreadAAAA0001\n    11→SYNTHETICFAKEreadBBBB0002\n    12→-----END PRIVATE KEY-----\n    13→fim\n";
        let entries = parse_line(&tool_result_line(out, false), 0);
        let lines = entries[0].output_lines.as_ref().unwrap().join("\n");
        assert!(
            !lines.contains("SYNTHETICFAKE") && !lines.contains("END PRIVATE"),
            "{lines}"
        );
        assert!(lines.contains("fim"), "{lines}");
    }

    #[test]
    fn structured_patch_numbers_follow_the_line_cap() {
        let lines: Vec<String> = (0..300).map(|n| format!("+l{n}")).collect();
        let line = patch_result_line(
            serde_json::json!([{ "oldStart": 1, "newStart": 10, "lines": lines }]),
        );
        let diff = parse_line(&line, 0)[0].diff.clone().unwrap();
        assert_eq!(diff.lines.len(), OUTPUT_LINES_MAX);
        assert_eq!(diff.numbers.as_ref().unwrap().len(), OUTPUT_LINES_MAX);
        assert_eq!(diff.numbers.as_ref().unwrap()[0], 10);
        assert_eq!(diff.total, 300);
    }

    fn write(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
    }

    #[test]
    fn incremental_cursor_advances_across_reads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"prompt\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"primeira\"}]}}\n",
        );
        let (entries, cursor, complete) = read_entries(&path, None, TAIL_ENTRIES);
        assert_eq!(entries.len(), 2);
        assert!(complete);

        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(
                    b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"segunda\"}]}}\n",
                )
            })
            .unwrap();

        let (more, next, complete) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert_eq!(more.len(), 1);
        assert_eq!(more[0].text, "segunda");
        assert!(next > cursor);
        assert!(complete);
    }

    #[test]
    fn partial_trailing_line_is_not_consumed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        write(
            &path,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n{\"type\":\"assistant\",\"message\"",
        );
        let (entries, cursor, complete) = read_entries(&path, None, TAIL_ENTRIES);
        assert_eq!(entries.len(), 1);
        assert!(complete);

        let (empty, next, _) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert!(empty.is_empty());
        assert_eq!(next, cursor);

        fs::write(
            &path,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"segunda\"}]}}\n",
        )
        .unwrap();
        let (more, _, _) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert_eq!(more.len(), 1);
        assert_eq!(more[0].text, "segunda");
    }

    #[test]
    fn truncated_or_recreated_file_restarts_from_zero() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        let big = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"linha\"}]}}\n".repeat(10);
        write(&path, &big);
        let (_entries, cursor, _) = read_entries(&path, None, TAIL_ENTRIES);
        assert!(cursor > 0);

        write(
            &path,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"nova\"}]}}\n",
        );
        let (entries, next, complete) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "nova");
        assert!(next < cursor);
        assert!(complete);
    }

    #[test]
    fn initial_load_caps_at_max_entries() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        let mut body = String::new();
        for i in 0..(TAIL_ENTRIES + 100) {
            body.push_str(&format!(
                "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"linha {i}\"}}]}}}}\n"
            ));
        }
        write(&path, &body);
        let (entries, cursor, complete) = read_entries(&path, None, TAIL_ENTRIES);
        assert_eq!(entries.len(), TAIL_ENTRIES);
        assert!(complete);
        assert_eq!(cursor, body.len() as u64);
        assert_eq!(entries.last().unwrap().text, "linha 599");
        let (empty, next, _) = read_entries(&path, Some(cursor), TAIL_ENTRIES);
        assert!(empty.is_empty());
        assert_eq!(next, cursor);
    }

    #[test]
    fn incremental_batch_respects_max_entries() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        let mut body = String::new();
        for i in 0..5 {
            body.push_str(&format!(
                "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"n{i}\"}}]}}}}\n"
            ));
        }
        write(&path, &body);
        let (entries, cursor, complete) = read_entries(&path, Some(0), 2);
        assert_eq!(entries.len(), 2);
        assert!(!complete);
        let (rest, _, complete) = read_entries(&path, Some(cursor), 10);
        assert_eq!(rest.len(), 3);
        assert!(complete);
    }

    #[test]
    fn missing_file_never_panics() {
        let (entries, cursor, complete) =
            read_entries(Path::new("/nope/agent.jsonl"), Some(42), TAIL_ENTRIES);
        assert!(entries.is_empty());
        assert_eq!(cursor, 42);
        assert!(complete);
    }

    #[test]
    fn stable_cycles_increment_only_while_len_is_frozen() {
        let (cycles, last) = advance_stable_cycles(0, None, Some(100));
        assert_eq!((cycles, last), (0, Some(100)));
        let (cycles, last) = advance_stable_cycles(cycles, last, Some(100));
        assert_eq!((cycles, last), (1, Some(100)));
        let (cycles, last) = advance_stable_cycles(cycles, last, Some(100));
        assert_eq!((cycles, last), (2, Some(100)));
    }

    #[test]
    fn stable_cycles_reset_when_file_grows_again() {
        let (cycles, last) = advance_stable_cycles(200, Some(100), Some(100));
        assert_eq!(cycles, 201);
        let (cycles, last) = advance_stable_cycles(cycles, last, Some(180));
        assert_eq!((cycles, last), (0, Some(180)));
    }

    #[test]
    fn stable_cycles_reset_when_file_missing() {
        let (cycles, last) = advance_stable_cycles(50, Some(100), None);
        assert_eq!((cycles, last), (0, None));
    }

    #[test]
    fn stall_is_dead_needs_long_freeze_and_idle_orchestrator() {
        assert!(stall_is_dead(DEAD_SUBAGENT_STALL_CYCLES, true));
        assert!(stall_is_dead(DEAD_SUBAGENT_STALL_CYCLES + 5, true));
        assert!(!stall_is_dead(DEAD_SUBAGENT_STALL_CYCLES - 1, true));
        assert!(!stall_is_dead(DEAD_SUBAGENT_STALL_CYCLES, false));
        assert!(!stall_is_dead(STABLE_CYCLES, true));
    }

    #[test]
    fn brief_pause_then_resume_never_reaches_dead_threshold() {
        let mut cycles = 0u32;
        let mut last = None;
        for _ in 0..10 {
            (cycles, last) = advance_stable_cycles(cycles, last, Some(100));
        }
        assert!(!stall_is_dead(cycles, true));
        let (resumed, _) = advance_stable_cycles(cycles, last, Some(220));
        assert_eq!(resumed, 0);
        assert!(!stall_is_dead(resumed, true));
    }

    #[test]
    fn watcher_slot_lifecycle_is_deterministic() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let watchers = TranscriptWatchers::default();
        let session = SessionId::new_v4();
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent.jsonl");
        write(
            &path,
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"oi\"}]}}\n",
        );

        watchers.sync(
            &handle,
            session,
            vec![WatchSpec {
                agent_id: "a1".into(),
                agent_type: "reviewer".into(),
                description: None,
                parent_path: None,
                path: Some(path),
                stale_end_len: None,
            }],
            Arc::new(Mutex::new(std::collections::HashMap::new())),
            Arc::new(Mutex::new(None)),
        );
        assert_eq!(watchers.active_sessions(), 1);
        watchers.stop_session(&handle, session);
        assert_eq!(watchers.active_sessions(), 0);
    }

    fn final_of(lines: &[serde_json::Value]) -> Option<String> {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent-a1b2c3d4e5.jsonl");
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        write(&path, &body);
        final_assistant_summary(&path)
    }

    fn assistant(content: serde_json::Value, stop: &str) -> serde_json::Value {
        serde_json::json!({ "type": "assistant", "isSidechain": true,
            "message": { "role": "assistant", "stop_reason": stop, "content": content } })
    }

    fn tool_result(id: &str) -> serde_json::Value {
        serde_json::json!({ "type": "user", "isSidechain": true,
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id, "content": "ok" } ] } })
    }

    fn handback(message: &str) -> serde_json::Value {
        assistant(
            serde_json::json!([{ "type": "tool_use", "id": "toolu_h", "name": "SubagentHandback",
                "input": { "message": message } }]),
            "tool_use",
        )
    }

    #[test]
    fn final_answer_text_is_the_end() {
        let lines = [assistant(
            serde_json::json!([{ "type": "text", "text": "pronto" }]),
            "end_turn",
        )];
        assert_eq!(final_of(&lines).as_deref(), Some("pronto"));
    }

    #[test]
    fn pending_tool_call_or_tool_result_is_not_the_end() {
        let bash = assistant(
            serde_json::json!([{ "type": "tool_use", "id": "toolu_b", "name": "Bash", "input": {} }]),
            "tool_use",
        );
        assert_eq!(final_of(std::slice::from_ref(&bash)), None);
        assert_eq!(final_of(&[bash, tool_result("toolu_b")]), None);
    }

    /// Claude Code 2.1.29x: o subagente entrega o relatório pela ferramenta
    /// `SubagentHandback` e o arquivo termina no `tool_result` dela — sem fala
    /// final `assistant`. O relatório é o `message` da chamada.
    #[test]
    fn subagent_handback_with_its_result_is_the_end() {
        let lines = [handback("  relatório\n final "), tool_result("toolu_h")];
        assert_eq!(final_of(&lines).as_deref(), Some("relatório final"));
    }

    #[test]
    fn handback_still_waiting_for_its_result_is_not_the_end() {
        assert_eq!(final_of(&[handback("relatório")]), None);
    }

    #[test]
    fn tool_result_of_another_tool_after_handback_is_not_the_end() {
        let bash = assistant(
            serde_json::json!([{ "type": "tool_use", "id": "toolu_b", "name": "Bash", "input": {} }]),
            "tool_use",
        );
        let lines = [
            handback("r"),
            tool_result("toolu_h"),
            bash,
            tool_result("toolu_b"),
        ];
        assert_eq!(final_of(&lines), None);
    }

    /// Subagente acordado cujo sidecar ainda termina no `SubagentHandback` da
    /// volta anterior: o arquivo diz "acabou", mas esse fim é velho.
    #[test]
    fn stale_end_of_a_reopened_subagent_is_not_an_end() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent-a1.jsonl");
        let body: String = [handback("r"), tool_result("toolu_h")]
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        write(&path, &body);
        assert!(final_assistant_summary(&path).is_some());
        let len = fs::metadata(&path).unwrap().len();
        assert!(!end_is_fresh(Some(len), Some(len)));
        assert!(!end_is_fresh(None, Some(len)));
        assert!(end_is_fresh(Some(len + 1), Some(len)));
        assert!(end_is_fresh(Some(len), None));
    }
}
