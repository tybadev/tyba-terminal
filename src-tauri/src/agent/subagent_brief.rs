//! A ficha do subagente (quadro `SubagenteNoPane22`, v5, aprovado em
//! 2026-12-21): o que o dono precisa saber de cada subagente da rodada SEM
//! ler o transcript — preciso agir? está andando? o que mudou? deu certo?
//!
//! Tudo sai do que o parser do transcript já lê (`TranscriptEntry`): o diff
//! de cada edição, o `TestReport` do Bash que rodou teste, o `is_error` do
//! resultado. O webview só desenha: não soma arquivo, não cruza a rodada,
//! não decide quem está parado.
//!
//! Observar nunca pilota: nada aqui escreve no transcript nem fala com o
//! agente.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::status::subagent_transcript::{read_entries, EntryKind, TranscriptEntry};
use crate::status::test_report::TestReport;

/// Rodando sem ação nova há mais que isto: "parado" (régua do quadro, item
/// 2: "está andando?"). Ação nova é qualquer linha nova no transcript ou
/// ferramenta nova pelo hook. Um comando que demora mais que isto (build
/// longo) também acende: a ficha diz qual ação "ainda não voltou" e o dono
/// decide — o TYBA não mata nem cutuca o subagente.
pub const STUCK_AFTER_MS: u64 = 90_000;

/// Teto da última fala guardada na ficha: o texto inteiro mora no passo a
/// passo, embaixo.
const LAST_TEXT_MAX_CHARS: usize = 600;

/// Quantos transcripts a ficha lembra já somados (pelo tamanho do arquivo).
const CACHE_MAX: usize = 128;

/// O traço de cada passo, na ordem: a forma do trabalho num relance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Read,
    Search,
    Edit,
    Run,
    /// O resultado voltou com erro.
    Fail,
    /// Chamada sem resultado ainda, num subagente que roda.
    Now,
}

/// Um arquivo que o subagente editou, com as linhas somadas das edições.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileTouch {
    /// O caminho como a ferramenta recebeu (em geral absoluto).
    pub path: String,
    /// Relativo à pasta da sessão quando está dentro dela; senão o mesmo.
    pub display: String,
    pub added: usize,
    pub removed: usize,
}

/// Outro subagente da MESMA rodada editou o mesmo arquivo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overlap {
    pub path: String,
    pub display: String,
    pub with_agent_id: String,
    pub with_description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SubagentBrief {
    pub agent_id: String,
    pub files: Vec<FileTouch>,
    pub added: usize,
    pub removed: usize,
    /// O último `TestReport` do subagente (o teste mais recente vale).
    pub tests: Option<TestReport>,
    /// Resultados de ferramenta que voltaram com erro.
    pub errors: usize,
    pub steps: Vec<StepKind>,
    /// A última fala do subagente, cortada.
    pub last_text: Option<String>,
    /// Última ação vista (ms): linha nova no transcript ou ferramenta nova.
    pub last_activity_ms: u64,
    /// Rodando e sem ação nova há mais que [`STUCK_AFTER_MS`]: há quanto.
    pub stuck_ms: Option<u64>,
    pub overlaps: Vec<Overlap>,
}

/// As fichas da rodada mais nova de uma sessão.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoundBrief {
    pub round: u32,
    /// Quando a ficha foi montada (ms): o "há Xs" do front conta daqui.
    pub at_ms: u64,
    pub briefs: Vec<SubagentBrief>,
}

/// Um nó da rodada, como o tracker sabe dele.
#[derive(Debug, Clone)]
pub struct RoundMember {
    pub agent_id: String,
    pub description: String,
    pub running: bool,
    pub started_at_ms: u64,
    /// Ferramenta nova pelo hook (`PreToolUse`).
    pub activity_at_ms: Option<u64>,
    pub transcript_path: Option<PathBuf>,
}

/// Um passo, antes de saber se o subagente ainda roda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepState {
    Ok,
    Failed,
    Pending,
}

/// O que se soma de um transcript: depende só do arquivo, então pode ser
/// lembrado enquanto ele não cresce.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptFacts {
    files: Vec<(String, usize, usize)>,
    tests: Option<TestReport>,
    errors: usize,
    steps: Vec<(StepKind, StepState)>,
    last_text: Option<String>,
}

fn tool_kind(tool: &str) -> StepKind {
    match tool {
        "Read" | "Glob" | "LS" | "NotebookRead" => StepKind::Read,
        "Grep" | "WebSearch" | "WebFetch" => StepKind::Search,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => StepKind::Edit,
        _ => StepKind::Run,
    }
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

/// Soma o transcript. Cada edição conta uma vez: o diff com número de linha
/// do resultado (`structuredPatch`, o que o Claude Code gravou) quando há; o
/// montado do input quando não. Edição que voltou com erro não mudou nada.
pub fn facts_from_entries(entries: &[TranscriptEntry]) -> TranscriptFacts {
    let results: HashMap<&str, &TranscriptEntry> = entries
        .iter()
        .filter(|e| e.kind == EntryKind::ToolResult)
        .filter_map(|e| e.tool_use_id.as_deref().map(|id| (id, e)))
        .collect();
    let mut facts = TranscriptFacts::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    for e in entries {
        match e.kind {
            EntryKind::AssistantText => {
                if !e.text.trim().is_empty() {
                    facts.last_text = Some(cut(e.text.trim(), LAST_TEXT_MAX_CHARS));
                }
            }
            EntryKind::ToolResult => {
                if e.is_error {
                    facts.errors += 1;
                }
                if let Some(t) = &e.tests {
                    facts.tests = Some(t.clone());
                }
            }
            EntryKind::ToolUse => {
                let tool = e.tool_name.as_deref().unwrap_or("");
                let kind = tool_kind(tool);
                let result = e.tool_use_id.as_deref().and_then(|id| results.get(id));
                let state = match result {
                    None => StepState::Pending,
                    Some(r) if r.is_error => StepState::Failed,
                    Some(_) => StepState::Ok,
                };
                facts.steps.push((kind, state));
                if kind != StepKind::Edit || state == StepState::Failed {
                    continue;
                }
                let diff = result.and_then(|r| r.diff.as_ref()).or(e.diff.as_ref());
                let (Some(diff), Some(path)) = (diff, e.detail.as_deref()) else {
                    continue;
                };
                let slot = *index.entry(path.to_string()).or_insert_with(|| {
                    facts.files.push((path.to_string(), 0, 0));
                    facts.files.len() - 1
                });
                facts.files[slot].1 += diff.added;
                facts.files[slot].2 += diff.removed;
            }
            EntryKind::UserText => {}
        }
    }
    facts
}

/// Há quanto o subagente que roda está sem ação nova, se passou do teto.
pub fn stuck_for(running: bool, last_activity_ms: u64, now_ms: u64) -> Option<u64> {
    let idle = now_ms.saturating_sub(last_activity_ms);
    (running && idle > STUCK_AFTER_MS).then_some(idle)
}

/// O caminho relativo à pasta da sessão, quando está dentro dela.
fn display_path(path: &str, base: Option<&Path>) -> String {
    base.and_then(|b| Path::new(path).strip_prefix(b).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// Monta as fichas de uma rodada: a soma de cada transcript (`facts`, na
/// ordem de `members`), o parado e o cruzamento da rodada.
pub fn build_round(
    round: u32,
    members: &[RoundMember],
    facts: &[Option<(TranscriptFacts, Option<u64>)>],
    base: Option<&Path>,
    now_ms: u64,
) -> RoundBrief {
    // Quem editou cada arquivo, na ordem da rodada.
    let mut editors: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, f) in facts.iter().enumerate() {
        for (path, _, _) in f.as_ref().map(|(f, _)| f.files.as_slice()).unwrap_or(&[]) {
            let list = editors.entry(path.as_str()).or_default();
            if !list.contains(&i) {
                list.push(i);
            }
        }
    }
    let briefs = members
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let (f, file_ms) = facts
                .get(i)
                .and_then(|f| f.clone())
                .unwrap_or((TranscriptFacts::default(), None));
            let last_activity_ms = [Some(m.started_at_ms), m.activity_at_ms, file_ms]
                .into_iter()
                .flatten()
                .max()
                .unwrap_or(m.started_at_ms);
            let files: Vec<FileTouch> = f
                .files
                .iter()
                .map(|(path, added, removed)| FileTouch {
                    path: path.clone(),
                    display: display_path(path, base),
                    added: *added,
                    removed: *removed,
                })
                .collect();
            let overlaps = f
                .files
                .iter()
                .flat_map(|(path, _, _)| {
                    editors
                        .get(path.as_str())
                        .into_iter()
                        .flatten()
                        .filter(move |&&j| j != i)
                        .map(move |&j| Overlap {
                            path: path.clone(),
                            display: display_path(path, base),
                            with_agent_id: members[j].agent_id.clone(),
                            with_description: members[j].description.clone(),
                        })
                })
                .collect();
            let steps = f
                .steps
                .iter()
                .map(|(kind, state)| match state {
                    StepState::Failed => StepKind::Fail,
                    StepState::Pending if m.running => StepKind::Now,
                    _ => *kind,
                })
                .collect();
            SubagentBrief {
                agent_id: m.agent_id.clone(),
                added: files.iter().map(|f| f.added).sum(),
                removed: files.iter().map(|f| f.removed).sum(),
                files,
                tests: f.tests,
                errors: f.errors,
                steps,
                last_text: f.last_text,
                last_activity_ms,
                stuck_ms: stuck_for(m.running, last_activity_ms, now_ms),
                overlaps,
            }
        })
        .collect();
    RoundBrief {
        round,
        at_ms: now_ms,
        briefs,
    }
}

/// Soma lembrada por transcript: (tamanho do arquivo, soma). O transcript
/// só cresce; mesmo tamanho é a mesma soma.
static CACHE: LazyLock<Mutex<HashMap<PathBuf, (u64, TranscriptFacts)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A soma do transcript e quando ele mudou pela última vez (ms). Lê o
/// arquivo inteiro só quando ele cresceu desde a última leitura.
pub fn facts_for(path: &Path) -> Option<(TranscriptFacts, Option<u64>)> {
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    let modified_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    if let Some((seen, facts)) = CACHE.lock().ok()?.get(path) {
        if *seen == len {
            return Some((facts.clone(), modified_ms));
        }
    }
    let (entries, _, _) = read_entries(path, Some(0), usize::MAX);
    let facts = facts_from_entries(&entries);
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (len, facts.clone()));
    }
    Some((facts, modified_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::subagent_transcript::EntryDiff;
    use crate::status::test_report::{TestFailure, TestGroup};

    // Transcripts escritos à mão: só a forma, nada de sessão real.

    fn entry(kind: EntryKind) -> TranscriptEntry {
        TranscriptEntry {
            seq: 0,
            kind,
            text: String::new(),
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

    fn use_(id: &str, tool: &str, detail: &str) -> TranscriptEntry {
        TranscriptEntry {
            tool_name: Some(tool.into()),
            tool_use_id: Some(id.into()),
            detail: Some(detail.into()),
            ..entry(EntryKind::ToolUse)
        }
    }

    fn edit(id: &str, path: &str, added: usize, removed: usize) -> TranscriptEntry {
        TranscriptEntry {
            diff: Some(diff(added, removed)),
            ..use_(id, "Edit", path)
        }
    }

    fn diff(added: usize, removed: usize) -> EntryDiff {
        EntryDiff {
            lines: Vec::new(),
            total: added + removed,
            added,
            removed,
            numbers: None,
        }
    }

    fn result(id: &str) -> TranscriptEntry {
        TranscriptEntry {
            tool_use_id: Some(id.into()),
            ..entry(EntryKind::ToolResult)
        }
    }

    fn failed(id: &str) -> TranscriptEntry {
        TranscriptEntry {
            is_error: true,
            ..result(id)
        }
    }

    fn said(text: &str) -> TranscriptEntry {
        TranscriptEntry {
            text: text.into(),
            ..entry(EntryKind::AssistantText)
        }
    }

    fn report(passed: u32, failed: u32) -> TestReport {
        TestReport {
            runner: "bun".into(),
            total: passed + failed,
            passed,
            failed,
            duration: None,
            groups_total: 1,
            groups: vec![TestGroup {
                name: "src/a.test.ts".into(),
                passed: Some(passed),
                total: Some(passed + failed),
                failed,
                failures: if failed > 0 {
                    vec![TestFailure {
                        name: "soma".into(),
                        error: Some("expected 2".into()),
                    }]
                } else {
                    Vec::new()
                },
            }],
        }
    }

    fn member(id: &str, description: &str, running: bool) -> RoundMember {
        RoundMember {
            agent_id: id.into(),
            description: description.into(),
            running,
            started_at_ms: 1_000,
            activity_at_ms: None,
            transcript_path: None,
        }
    }

    #[test]
    fn sums_edits_per_file_in_first_edit_order() {
        let facts = facts_from_entries(&[
            edit("1", "/r/src/b.ts", 3, 1),
            result("1"),
            edit("2", "/r/src/a.ts", 5, 0),
            result("2"),
            edit("3", "/r/src/b.ts", 2, 2),
            result("3"),
        ]);
        assert_eq!(
            facts.files,
            vec![
                ("/r/src/b.ts".to_string(), 5, 3),
                ("/r/src/a.ts".to_string(), 5, 0)
            ]
        );
    }

    #[test]
    fn result_patch_wins_over_input_diff_and_counts_once() {
        let mut res = result("1");
        res.diff = Some(diff(7, 4));
        let facts = facts_from_entries(&[edit("1", "/r/a.ts", 1, 1), res]);
        assert_eq!(facts.files, vec![("/r/a.ts".to_string(), 7, 4)]);
    }

    #[test]
    fn failed_edit_changes_nothing_and_counts_as_error() {
        let facts = facts_from_entries(&[edit("1", "/r/a.ts", 9, 9), failed("1")]);
        assert!(facts.files.is_empty());
        assert_eq!(facts.errors, 1);
        assert_eq!(facts.steps, vec![(StepKind::Edit, StepState::Failed)]);
    }

    #[test]
    fn pending_edit_still_counts_its_input_diff() {
        // O Write em curso já tem o conteúdo no input: o arquivo aparece.
        let write = TranscriptEntry {
            diff: Some(diff(4, 0)),
            ..use_("1", "Write", "/r/new.ts")
        };
        let facts = facts_from_entries(&[write]);
        assert_eq!(facts.files, vec![("/r/new.ts".to_string(), 4, 0)]);
    }

    #[test]
    fn last_test_report_and_last_text_win() {
        let mut first = result("1");
        first.tests = Some(report(1, 1));
        let mut second = failed("2");
        second.tests = Some(report(2, 0));
        let facts = facts_from_entries(&[
            use_("1", "Bash", "bun test"),
            first,
            said("primeira"),
            use_("2", "Bash", "bun test"),
            second,
            said("  segunda  "),
        ]);
        assert_eq!(facts.tests, Some(report(2, 0)));
        assert_eq!(facts.last_text.as_deref(), Some("segunda"));
    }

    #[test]
    fn last_text_is_capped() {
        let long = "x".repeat(LAST_TEXT_MAX_CHARS * 2);
        let facts = facts_from_entries(&[said(&long)]);
        let text = facts.last_text.unwrap();
        assert_eq!(text.chars().count(), LAST_TEXT_MAX_CHARS);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn step_kinds_follow_the_tool_and_the_result() {
        let facts = facts_from_entries(&[
            use_("1", "Read", "a"),
            result("1"),
            use_("2", "Grep", "b"),
            result("2"),
            use_("3", "Bash", "c"),
            failed("3"),
            use_("4", "mcp__x__y", "d"),
        ]);
        let m = [member("a", "um", true)];
        let round = build_round(1, &m, &[Some((facts.clone(), None))], None, 2_000);
        assert_eq!(
            round.briefs[0].steps,
            vec![
                StepKind::Read,
                StepKind::Search,
                StepKind::Fail,
                StepKind::Now
            ]
        );
        // Terminado, chamada sem resultado não é "agora": fica o tipo.
        let m = [member("a", "um", false)];
        let round = build_round(1, &m, &[Some((facts, None))], None, 2_000);
        assert_eq!(round.briefs[0].steps[3], StepKind::Run);
    }

    #[test]
    fn stuck_only_when_running_past_the_limit() {
        assert_eq!(
            stuck_for(true, 0, STUCK_AFTER_MS),
            None,
            "no limite ainda anda"
        );
        assert_eq!(
            stuck_for(true, 0, STUCK_AFTER_MS + 1),
            Some(STUCK_AFTER_MS + 1)
        );
        assert_eq!(
            stuck_for(false, 0, STUCK_AFTER_MS * 10),
            None,
            "acabou não é parado"
        );
        assert_eq!(stuck_for(true, 5_000, 1_000), None, "relógio para trás");
    }

    #[test]
    fn last_activity_is_the_newest_signal() {
        let mut m = member("a", "um", true);
        m.started_at_ms = 1_000;
        m.activity_at_ms = Some(5_000);
        let now = 5_000 + STUCK_AFTER_MS + 10;
        // O arquivo cresceu depois da última ferramenta: anda.
        let fresh = build_round(
            1,
            std::slice::from_ref(&m),
            &[Some((TranscriptFacts::default(), Some(now - 1_000)))],
            None,
            now,
        );
        assert_eq!(fresh.briefs[0].last_activity_ms, now - 1_000);
        assert_eq!(fresh.briefs[0].stuck_ms, None);
        // Sem transcript, vale o hook.
        let stale = build_round(1, std::slice::from_ref(&m), &[None], None, now);
        assert_eq!(stale.briefs[0].last_activity_ms, 5_000);
        assert_eq!(stale.briefs[0].stuck_ms, Some(STUCK_AFTER_MS + 10));
    }

    #[test]
    fn overlap_names_the_other_subagent_of_the_round() {
        let a = facts_from_entries(&[edit("1", "/r/src/x.ts", 1, 0), result("1")]);
        let b = facts_from_entries(&[
            edit("1", "/r/src/x.ts", 2, 0),
            result("1"),
            edit("2", "/r/src/y.ts", 1, 0),
            result("2"),
        ]);
        let c = facts_from_entries(&[edit("1", "/r/src/y.ts", 1, 1), result("1")]);
        let members = [
            member("a", "Fix", true),
            member("b", "Tests", true),
            member("c", "Docs", false),
        ];
        let round = build_round(
            3,
            &members,
            &[Some((a, None)), Some((b, None)), Some((c, None))],
            Some(Path::new("/r")),
            2_000,
        );
        let a = &round.briefs[0];
        assert_eq!(a.overlaps.len(), 1);
        assert_eq!(a.overlaps[0].display, "src/x.ts");
        assert_eq!(a.overlaps[0].with_agent_id, "b");
        assert_eq!(a.overlaps[0].with_description, "Tests");
        let b = &round.briefs[1];
        let with: Vec<_> = b
            .overlaps
            .iter()
            .map(|o| o.with_agent_id.as_str())
            .collect();
        assert_eq!(with, vec!["a", "c"]);
        assert_eq!(round.briefs[2].overlaps[0].with_agent_id, "b");
        assert_eq!(round.round, 3);
    }

    #[test]
    fn same_subagent_editing_twice_is_not_an_overlap() {
        let a = facts_from_entries(&[
            edit("1", "/r/x.ts", 1, 0),
            result("1"),
            edit("2", "/r/x.ts", 1, 0),
            result("2"),
        ]);
        let round = build_round(1, &[member("a", "um", true)], &[Some((a, None))], None, 0);
        assert!(round.briefs[0].overlaps.is_empty());
        assert_eq!(round.briefs[0].added, 2);
    }

    #[test]
    fn display_path_is_relative_inside_the_session_folder_only() {
        let base = Some(Path::new("/r/app"));
        assert_eq!(display_path("/r/app/src/a.ts", base), "src/a.ts");
        assert_eq!(display_path("/r/other/a.ts", base), "/r/other/a.ts");
        assert_eq!(display_path("src/a.ts", None), "src/a.ts");
    }

    #[test]
    fn reads_a_handwritten_transcript_from_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("agent-a1b2c3d4e5f6a7b8c.jsonl");
        let lines = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/r/a.ts","old_string":"a\nb","new_string":"a\nc\nd"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Pronto."}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let (facts, modified) = facts_for(&path).unwrap();
        assert!(modified.is_some());
        assert_eq!(facts.files, vec![("/r/a.ts".to_string(), 2, 1)]);
        assert_eq!(facts.last_text.as_deref(), Some("Pronto."));
        // Mesmo tamanho: a soma lembrada volta igual.
        assert_eq!(facts_for(&path).unwrap().0, facts);
    }
}
