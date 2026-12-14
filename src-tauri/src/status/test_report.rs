//! A lista de testes de um comando que terminou (quadro
//! `TestesNoSubagente.html`, aprovado em 2026-12-13): lida da saída que o
//! comando devolveu, **já redigida**. Só para executores conhecidos — cargo
//! test, bun test, vitest, jest, pytest e go test; qualquer outra saída dá
//! `None` e o passo fica como sempre. Um palpite errado é pior que nada.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::session::redact::redact;

/// Regex estática, compilada na primeira vez.
macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pat).expect("regex do test_report"));
    };
}

/// Quantos grupos (arquivo ou módulo) a lista guarda.
pub const MAX_GROUPS: usize = 50;
/// Quantas falhas por grupo.
pub const MAX_FAILURES: usize = 20;
/// Teto da primeira linha do erro, em caracteres.
pub const MAX_ERROR_CHARS: usize = 200;
/// Teto do nome de um grupo ou de uma falha, em caracteres.
pub const MAX_NAME_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestReport {
    /// `cargo`, `bun`, `vitest`, `jest`, `pytest` ou `go`.
    pub runner: String,
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    /// O tempo como o executor escreveu (`0.40s`, `1.9s`), se escreveu.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// Quantos arquivos ou módulos rodaram: o que o executor declara (bun,
    /// vitest, jest) ou os grupos vistos antes do corte; 0 quando não se sabe.
    pub groups_total: u32,
    /// Arquivos (bun, vitest, jest, pytest) ou módulos (cargo, go). Os que
    /// têm falha vêm primeiro; dentro de cada parte, a ordem da saída. Um
    /// grupo de nome vazio junta as falhas sem arquivo conhecido.
    pub groups: Vec<TestGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestGroup {
    pub name: String,
    /// Passaram e total do grupo, quando a saída diz (o jest e o go sem
    /// `-v` não dizem por arquivo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    pub failed: u32,
    pub failures: Vec<TestFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestFailure {
    pub name: String,
    /// A primeira linha útil do erro, cortada em `MAX_ERROR_CHARS`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A lista de testes da saída inteira (todas as linhas, já redigidas), ou
/// `None` quando a saída não é de um executor conhecido.
pub fn parse(lines: &[String]) -> Option<TestReport> {
    re!(ANSI, r"\x1b\[[0-9;?]*[A-Za-z]");
    // Tirar o ANSI pode juntar um segredo que o redator não viu inteiro
    // (`\x1b[31msk-…`): a linha limpa passa de novo pela redação.
    let clean: Vec<String> = lines
        .iter()
        .map(|l| {
            let plain = ANSI.replace_all(l, "");
            redact(plain.trim_end_matches(['\r', '\n'])).into_owned()
        })
        .collect();
    // Cada executor exige a própria assinatura; a ordem só desempata o
    // improvável.
    parse_cargo(&clean)
        .or_else(|| parse_go(&clean))
        .or_else(|| parse_pytest(&clean))
        .or_else(|| parse_vitest(&clean))
        .or_else(|| parse_jest(&clean))
        .or_else(|| parse_bun(&clean))
}

// ---------------------------------------------------------------------------
// Acumulador comum

#[derive(Default)]
struct GroupAcc {
    name: String,
    passed: u32,
    total: u32,
    /// A saída disse passaram/total deste grupo.
    counted: bool,
    failed: u32,
    failures: Vec<TestFailure>,
    seen: HashMap<String, usize>,
}

enum Outcome {
    Pass,
    Fail,
    Other,
}

#[derive(Default)]
struct Groups {
    list: Vec<GroupAcc>,
    index: HashMap<String, usize>,
}

impl Groups {
    fn get(&mut self, name: &str) -> usize {
        if let Some(&i) = self.index.get(name) {
            return i;
        }
        self.list.push(GroupAcc {
            name: cut(name, MAX_NAME_CHARS),
            ..Default::default()
        });
        let i = self.list.len() - 1;
        self.index.insert(name.to_string(), i);
        i
    }

    /// Registra a falha `name` no grupo (sem repetir) e devolve o índice.
    fn fail(&mut self, gi: usize, name: &str, error: Option<&str>) -> Option<usize> {
        let g = self.list.get_mut(gi)?;
        let fi = match g.seen.get(name) {
            Some(&fi) => fi,
            None => {
                g.failures.push(TestFailure {
                    name: cut(name, MAX_NAME_CHARS),
                    error: None,
                });
                let fi = g.failures.len() - 1;
                g.seen.insert(name.to_string(), fi);
                fi
            }
        };
        if let Some(e) = error {
            self.set_error(gi, fi, e);
        }
        Some(fi)
    }

    /// Guarda o erro se a falha ainda não tem um.
    fn set_error(&mut self, gi: usize, fi: usize, error: &str) {
        let Some(f) = self.list.get_mut(gi).and_then(|g| g.failures.get_mut(fi)) else {
            return;
        };
        if f.error.is_none() {
            f.error = cut_error(error);
        }
    }

    fn count(&mut self, gi: usize, outcome: Outcome) {
        let Some(g) = self.list.get_mut(gi) else {
            return;
        };
        g.counted = true;
        g.total = g.total.saturating_add(1);
        match outcome {
            Outcome::Pass => g.passed = g.passed.saturating_add(1),
            Outcome::Fail => g.failed = g.failed.saturating_add(1),
            Outcome::Other => {}
        }
    }

    /// `declared`: quantos arquivos o executor diz que rodaram; sem isso,
    /// os grupos vistos (sem o de nome vazio), antes do corte.
    fn finish(
        self,
        runner: &str,
        total: u32,
        passed: u32,
        failed: u32,
        duration: Option<String>,
        declared: Option<u32>,
    ) -> Option<TestReport> {
        if total == 0 {
            return None;
        }
        let groups_total = declared.unwrap_or_else(|| {
            let seen = self.list.iter().filter(|g| !g.name.is_empty()).count();
            seen.try_into().unwrap_or(u32::MAX)
        });
        let mut bad = Vec::new();
        let mut good = Vec::new();
        for g in self.list {
            // O grupo sem nome só existe para guardar falha.
            if g.name.is_empty() && g.failures.is_empty() {
                continue;
            }
            let failed = g
                .failed
                .max(g.failures.len().try_into().unwrap_or(u32::MAX));
            let mut failures = g.failures;
            failures.truncate(MAX_FAILURES);
            let group = TestGroup {
                name: g.name,
                passed: g.counted.then_some(g.passed),
                total: g.counted.then_some(g.total),
                failed,
                failures,
            };
            if failed > 0 {
                bad.push(group);
            } else {
                good.push(group);
            }
        }
        bad.extend(good);
        bad.truncate(MAX_GROUPS);
        Some(TestReport {
            runner: runner.to_string(),
            total,
            passed,
            failed,
            duration,
            groups_total,
            groups: bad,
        })
    }
}

/// A linha do erro aparada e cortada em `MAX_ERROR_CHARS` caracteres.
fn cut_error(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| cut(s, MAX_ERROR_CHARS))
}

/// `s` com no máximo `max` caracteres; o corte termina em `…`.
fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

fn num(s: &str) -> u32 {
    s.parse().unwrap_or(0)
}

// ---------------------------------------------------------------------------
// cargo test
//
// Grupo = caminho do teste sem o último segmento e sem um `::tests` final
// (`status::osc133::tests::x` → `status::osc133`); doctest agrupa pelo
// arquivo; teste solto (integração) pelo alvo do `Running`. `total` soma
// passaram + falharam + ignorados de todos os `test result:`.

fn parse_cargo(lines: &[String]) -> Option<TestReport> {
    re!(RUNNING, r"^running \d+ tests?$");
    re!(
        RESULT,
        r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; \d+ filtered out(?:; finished in (\S+))?$"
    );
    re!(TEST, r"^test (.+) \.\.\. (ok|FAILED|ignored)(?:,.*)?$");
    re!(HEADER, r"^---- (.+) std(?:out|err) ----$");
    re!(PANIC_NEW, r"^thread '[^']*' panicked at .+:\d+:\d+:$");
    re!(
        PANIC_OLD,
        r"^thread '[^']*' panicked at '(.*)', \S+:\d+:\d+$"
    );
    re!(TARGET, r"^\s*Running (?:unittests )?(\S+)");

    let mut running = false;
    let mut results = false;
    let (mut passed, mut failed, mut ignored) = (0u32, 0u32, 0u32);
    let mut durations: Vec<&str> = Vec::new();
    let mut target: Option<String> = None;
    let mut any_test_line = false;
    let mut in_successes = false;
    let mut current: Option<(usize, usize)> = None;
    let mut await_msg = false;
    let mut g = Groups::default();

    for line in lines {
        if std::mem::take(&mut await_msg) && !line.trim().is_empty() {
            if let Some((gi, fi)) = current {
                g.set_error(gi, fi, line);
            }
        }
        if RUNNING.is_match(line) {
            running = true;
            in_successes = false;
            current = None;
        } else if let Some(c) = RESULT.captures(line) {
            results = true;
            passed = passed.saturating_add(num(&c[1]));
            failed = failed.saturating_add(num(&c[2]));
            ignored = ignored.saturating_add(num(&c[3]));
            if let Some(d) = c.get(4) {
                durations.push(d.as_str());
            }
            current = None;
        } else if let Some(c) = TEST.captures(line) {
            any_test_line = true;
            let (gi, short) = cargo_place(&mut g, &c[1], target.as_deref());
            match &c[2] {
                "ok" => g.count(gi, Outcome::Pass),
                "FAILED" => {
                    g.count(gi, Outcome::Fail);
                    g.fail(gi, &short, None);
                }
                _ => g.count(gi, Outcome::Other),
            }
        } else if line == "successes:" {
            in_successes = true;
            current = None;
        } else if line == "failures:" {
            in_successes = false;
            current = None;
        } else if let Some(c) = HEADER.captures(line) {
            current = if in_successes {
                None
            } else {
                let (gi, short) = cargo_place(&mut g, &c[1], target.as_deref());
                g.fail(gi, &short, None).map(|fi| (gi, fi))
            };
        } else if PANIC_NEW.is_match(line) {
            await_msg = current.is_some();
        } else if let Some(c) = PANIC_OLD.captures(line) {
            if let Some((gi, fi)) = current {
                g.set_error(gi, fi, &c[1]);
            }
        } else if let Some(c) = TARGET.captures(line) {
            target = Some(c[1].to_string());
        }
    }
    if !(running && results) {
        return None;
    }
    if !any_test_line {
        // `cargo test -q`: sem linha por teste, não há passaram/total por grupo.
        for gr in &mut g.list {
            gr.counted = false;
        }
    }
    let duration = match durations.as_slice() {
        [] => None,
        [one] => Some((*one).to_string()),
        many => many
            .iter()
            .map(|d| d.strip_suffix('s').and_then(|n| n.parse::<f64>().ok()))
            .sum::<Option<f64>>()
            .map(|s| format!("{s:.2}s")),
    };
    let total = passed.saturating_add(failed).saturating_add(ignored);
    g.finish("cargo", total, passed, failed, duration, None)
}

/// Grupo e nome curto de um teste do cargo.
fn cargo_place(g: &mut Groups, name: &str, target: Option<&str>) -> (usize, String) {
    if let Some((file, _)) = name.split_once(" - ") {
        if file.ends_with(".rs") {
            return (g.get(file), name.to_string());
        }
    }
    let path = name.split(" - ").next().unwrap_or(name);
    match path.rsplit_once("::") {
        Some((module, short)) => {
            let module = module.strip_suffix("::tests").unwrap_or(module);
            (g.get(module), short.to_string())
        }
        None => (g.get(target.unwrap_or("tests")), path.to_string()),
    }
}

// ---------------------------------------------------------------------------
// go test
//
// Grupo = pacote. Com `-v` os números são de testes (top-level); sem `-v` o
// go não lista os que passaram, então `total/passed/failed` contam pacotes.

fn parse_go(lines: &[String]) -> Option<TestReport> {
    re!(
        PKG_OK,
        r"^ok\s+(\S+)\s+(?:\(cached\)|\d+(?:\.\d+)?s)(?:\s.*)?$"
    );
    re!(PKG_FAIL, r"^FAIL\s+(\S+)\s+(\d+(?:\.\d+)?s|\[[^\]]+\])$");
    re!(RESULT, r"^--- (PASS|FAIL|SKIP): (\S+) \(");
    re!(RUN, r"^=== RUN\s+(\S+)");

    let mut pending: Vec<GoTest> = Vec::new();
    let mut capturing = false;
    let mut pre_error: Option<String> = None;
    let mut verbose = false;
    let mut pkgs = (0u32, 0u32); // (ok, FAIL)
    let mut tests = (0u32, 0u32, 0u32); // (pass, fail, skip)
    let mut g = Groups::default();

    for line in lines {
        let indented = line.starts_with([' ', '\t']);
        if indented {
            let t = line.trim();
            let useful = !t.is_empty() && !t.starts_with("--- ") && !t.starts_with("=== ");
            if useful {
                if capturing {
                    if let Some(p) = pending.last_mut() {
                        if p.error.is_none() {
                            p.error = Some(t.to_string());
                        }
                    }
                    capturing = false;
                } else if pre_error.is_none() {
                    pre_error = Some(t.to_string());
                }
            }
            continue;
        }
        if capturing && line.starts_with("panic: ") {
            if let Some(p) = pending.last_mut() {
                p.error.get_or_insert_with(|| line.clone());
            }
        }
        capturing = false;
        if let Some(c) = RUN.captures(line) {
            verbose = true;
            if !c[1].contains('/') {
                pre_error = None;
            }
        } else if let Some(c) = RESULT.captures(line) {
            let outcome = match &c[1] {
                "PASS" => {
                    verbose = true;
                    "pass"
                }
                "FAIL" => "fail",
                _ => "skip",
            };
            let error = if outcome == "fail" {
                pre_error.take()
            } else {
                pre_error = None;
                None
            };
            pending.push(GoTest {
                name: c[2].to_string(),
                outcome,
                error,
            });
            capturing = outcome == "fail";
        } else if let Some(c) = PKG_OK.captures(line) {
            pkgs.0 = pkgs.0.saturating_add(1);
            let gi = g.get(&c[1]);
            flush_go(&mut g, gi, &mut pending, &mut tests);
        } else if let Some(c) = PKG_FAIL.captures(line) {
            pkgs.1 = pkgs.1.saturating_add(1);
            let gi = g.get(&c[1]);
            if c[2].starts_with('[') && pending.is_empty() {
                // `[build failed]` e afins: nenhum teste rodou.
                let label = c[2].trim_matches(['[', ']']);
                g.fail(gi, label, None);
            }
            flush_go(&mut g, gi, &mut pending, &mut tests);
        }
    }
    if pkgs.0.saturating_add(pkgs.1) == 0 {
        return None;
    }
    if verbose {
        let total = tests.0.saturating_add(tests.1).saturating_add(tests.2);
        g.finish("go", total, tests.0, tests.1, None, None)
    } else {
        for gr in &mut g.list {
            gr.counted = false;
        }
        g.finish(
            "go",
            pkgs.0.saturating_add(pkgs.1),
            pkgs.0,
            pkgs.1,
            None,
            None,
        )
    }
}

/// Teste do go à espera da linha do pacote, que vem depois dele.
struct GoTest {
    name: String,
    outcome: &'static str,
    error: Option<String>,
}

fn flush_go(g: &mut Groups, gi: usize, pending: &mut Vec<GoTest>, tests: &mut (u32, u32, u32)) {
    for p in pending.drain(..) {
        match p.outcome {
            "pass" => {
                tests.0 = tests.0.saturating_add(1);
                g.count(gi, Outcome::Pass);
            }
            "fail" => {
                tests.1 = tests.1.saturating_add(1);
                g.count(gi, Outcome::Fail);
                g.fail(gi, &p.name, p.error.as_deref());
            }
            _ => {
                tests.2 = tests.2.saturating_add(1);
                g.count(gi, Outcome::Other);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// pytest
//
// Grupo = arquivo. Assinatura: a linha final `=== 1 failed, 4 passed in
// 0.12s ===` (ou sem os `=`, no `-q`), só com contagens conhecidas. O erro
// vem do resumo curto (`FAILED arq::teste - msg`).

fn parse_pytest(lines: &[String]) -> Option<TestReport> {
    re!(PROG, r"^(\S+\.py) ([.FEsxX]+)\s*(?:\[\s*\d+%\])?$");
    re!(PROG_CONT, r"^([.FEsxX]+)\s*\[\s*\d+%\]$");
    re!(
        VERBOSE,
        r"^(\S+\.py)::(.+?) (PASSED|FAILED|ERROR|SKIPPED|XFAIL|XPASS)(?:\s+\[\s*\d+%\])?$"
    );
    re!(
        SHORT,
        r"^(?:FAILED|ERROR) (\S+?\.py)(?:::(.+?))?(?: - (.*))?$"
    );
    re!(
        FINAL_BORDER,
        r"^=+ (.+) in (\d+(?:\.\d+)?s)(?: \([^)]*\))? =+$"
    );
    re!(FINAL_BARE, r"^(.+) in (\d+(?:\.\d+)?s)(?: \([^)]*\))?$");
    re!(
        ITEM,
        r"^(\d+) (passed|failed|errors?|skipped|xfailed|xpassed|deselected|warnings?|rerun)$"
    );

    // (passed, failed, total) se o corpo for só contagens do pytest.
    fn summary(body: &str) -> Option<(u32, u32, u32)> {
        let (mut passed, mut failed, mut total) = (0u32, 0u32, 0u32);
        let mut any = false;
        for item in body.split(", ") {
            let c = ITEM.captures(item)?;
            let n = num(&c[1]);
            match &c[2] {
                "passed" | "xpassed" => {
                    passed = passed.saturating_add(n);
                    total = total.saturating_add(n);
                    any = true;
                }
                "failed" | "error" | "errors" => {
                    failed = failed.saturating_add(n);
                    total = total.saturating_add(n);
                    any = true;
                }
                "skipped" | "xfailed" => total = total.saturating_add(n),
                _ => {}
            }
        }
        any.then_some((passed, failed, total))
    }

    let mut result: Option<(u32, u32, u32, String)> = None;
    let mut last_prog: Option<usize> = None;
    let mut g = Groups::default();

    let tally = |g: &mut Groups, gi: usize, chars: &str| {
        for ch in chars.chars() {
            let o = match ch {
                '.' => Outcome::Pass,
                'F' | 'E' => Outcome::Fail,
                _ => Outcome::Other,
            };
            g.count(gi, o);
        }
    };

    for line in lines {
        let prog = last_prog.take();
        if let Some(c) = PROG.captures(line) {
            let gi = g.get(&c[1]);
            tally(&mut g, gi, &c[2]);
            last_prog = Some(gi);
        } else if let (Some(gi), Some(c)) = (prog, PROG_CONT.captures(line)) {
            tally(&mut g, gi, &c[1]);
            last_prog = Some(gi);
        } else if let Some(c) = VERBOSE.captures(line) {
            let gi = g.get(&c[1]);
            let o = match &c[3] {
                "PASSED" | "XPASS" => Outcome::Pass,
                "FAILED" | "ERROR" => Outcome::Fail,
                _ => Outcome::Other,
            };
            g.count(gi, o);
        } else if let Some(c) = SHORT.captures(line) {
            let gi = g.get(&c[1]);
            let name = c.get(2).map_or(&c[1], |m| m.as_str()).to_string();
            g.fail(gi, &name, c.get(3).map(|m| m.as_str()));
        } else if let Some(c) = FINAL_BORDER
            .captures(line)
            .or_else(|| FINAL_BARE.captures(line))
        {
            if let Some((p, f, t)) = summary(&c[1]) {
                result = Some((p, f, t, c[2].to_string()));
            }
        }
    }
    let (passed, failed, total, duration) = result?;
    g.finish("pytest", total, passed, failed, Some(duration), None)
}

// ---------------------------------------------------------------------------
// vitest
//
// Grupo = arquivo (` ✓ src/a.test.ts (8 tests) 5ms`). Assinatura: as linhas
// ` Test Files  … (N)` e `      Tests  … (N)`. Falha: o bloco
// ` FAIL  arquivo > suite > nome` e a primeira linha `…Error…` depois dele.

/// Contagens `2 failed | 21 passed` (vitest) ou `2 failed, 21 passed` (jest):
/// (passed, failed); `None` se algum item não for contagem.
fn counts(body: &str, sep: &str) -> Option<(u32, u32)> {
    re!(
        ITEM,
        r"^(\d+) (passed|failed|skipped|todo|pending|total|expected fail)$"
    );
    let (mut passed, mut failed) = (0u32, 0u32);
    for item in body.split(sep) {
        let c = ITEM.captures(item.trim())?;
        match &c[2] {
            "passed" => passed = num(&c[1]),
            "failed" => failed = num(&c[1]),
            _ => {}
        }
    }
    Some((passed, failed))
}

fn parse_vitest(lines: &[String]) -> Option<TestReport> {
    re!(
        FILE,
        r"^\s*(?:✓|√|❯|×|✗|↓)\s+(?:\|[^|]*\|\s+)?(\S+)\s+\(([^)]*)\)"
    );
    re!(TEST_X, r"^\s+(?:×|✗)\s+(.+?)(?:\s+\d+(?:\.\d+)?m?s)?$");
    re!(FAIL, r"^\s*FAIL\s+(?:\|[^|]*\|\s+)?(\S+)(?: > (.+))?$");
    re!(ERROR, r"^\s*\w*(?:Error|Exception)(?::|\s|$)");
    re!(FILES_SUM, r"^\s*Test Files\s+(.+?)\s+\((\d+)\)$");
    re!(TESTS_SUM, r"^\s*Tests\s+(.+?)\s+\((\d+)\)$");
    re!(DURATION, r"^\s*Duration\s+(\S+)");
    re!(TESTS_ITEM, r"^(\d+) tests?$");

    let mut files: Option<u32> = None;
    let mut tests: Option<(u32, u32, u32)> = None;
    let mut duration = None;
    let mut current_file: Option<usize> = None;
    let mut fallback: Vec<(Option<usize>, String)> = Vec::new();
    let mut pending: Vec<(usize, usize)> = Vec::new();
    let mut any_fail_header = false;
    let mut g = Groups::default();

    for line in lines {
        if let Some(c) = FILES_SUM.captures(line) {
            if counts(&c[1], " | ").is_some() {
                files = Some(num(&c[2]));
            }
        } else if let Some(c) = TESTS_SUM.captures(line) {
            if let Some((p, f)) = counts(&c[1], " | ") {
                tests = Some((num(&c[2]), p, f));
            }
        } else if let Some(c) = DURATION.captures(line) {
            duration = Some(c[1].to_string());
        } else if let Some(c) = FILE.captures(line) {
            // `(6 tests | 2 failed | 1 skipped)`
            let mut items = c[2].split(" | ");
            let Some(n) = items.next().and_then(|i| TESTS_ITEM.captures(i)) else {
                current_file = None;
                continue;
            };
            let total = num(&n[1]);
            let (mut failed, mut other) = (0u32, 0u32);
            for item in items {
                if let Some((num_s, kind)) = item.trim().split_once(' ') {
                    match kind {
                        "failed" => failed = num(num_s),
                        "skipped" | "todo" => other = other.saturating_add(num(num_s)),
                        _ => {}
                    }
                }
            }
            let gi = g.get(&c[1]);
            if let Some(gr) = g.list.get_mut(gi) {
                gr.counted = true;
                gr.total = total;
                gr.failed = failed;
                gr.passed = total.saturating_sub(failed).saturating_sub(other);
            }
            current_file = Some(gi);
        } else if let Some(c) = FAIL.captures(line) {
            any_fail_header = true;
            let gi = g.get(&c[1]);
            let name = c.get(2).map_or(&c[1], |m| m.as_str()).to_string();
            if let Some(fi) = g.fail(gi, &name, None) {
                pending.push((gi, fi));
            }
        } else if line.contains('⎯') {
            pending.clear();
        } else if ERROR.is_match(line) && !pending.is_empty() {
            for (gi, fi) in pending.drain(..) {
                g.set_error(gi, fi, line);
            }
        } else if let Some(c) = TEST_X.captures(line) {
            fallback.push((current_file, c[1].to_string()));
        }
    }
    let (total, passed, failed) = tests?;
    let files = files?;
    if !any_fail_header {
        // Sem o bloco de falhas, os `×` da lista dão ao menos o nome.
        // Sem o arquivo (saída cortada), a falha vai para o grupo sem nome.
        for (gi, name) in fallback {
            let gi = gi.unwrap_or_else(|| g.get(""));
            g.fail(gi, &name, None);
        }
    }
    g.finish("vitest", total, passed, failed, duration, Some(files))
}

// ---------------------------------------------------------------------------
// jest
//
// Grupo = arquivo (`PASS`/`FAIL arquivo`). Assinatura: `Test Suites: … N
// total` e `Tests: … N total`. Falha: `● suite › nome` e a primeira linha não
// vazia depois. Passaram/total por arquivo só com as linhas `✓`/`✕`.

fn parse_jest(lines: &[String]) -> Option<TestReport> {
    re!(SUITE, r"^\s*(?:PASS|FAIL)\s+(\S+)(?:\s+\(.*\))?$");
    re!(
        CASE,
        r"^\s+(✓|✕|√|×|○)\s+(.+?)(?:\s+\(\d+(?:\.\d+)?\s*m?s\))?$"
    );
    re!(BULLET, r"^\s*● (.+)$");
    re!(SUITES_SUM, r"^Test Suites:\s+(.+)$");
    re!(SUITES_TOTAL, r"(\d+) total$");
    re!(TESTS_SUM, r"^Tests:\s+(.+), (\d+) total$");
    re!(TIME, r"^Time:\s+(.+)$");

    let mut suites: Option<u32> = None;
    let mut tests: Option<(u32, u32, u32)> = None;
    let mut duration = None;
    let mut current_file: Option<usize> = None;
    let mut awaiting: Option<(usize, usize)> = None;
    let mut g = Groups::default();

    for line in lines {
        if let Some((gi, fi)) = awaiting {
            if !line.trim().is_empty() {
                g.set_error(gi, fi, line);
                awaiting = None;
                continue;
            }
        }
        if let Some(c) = SUITES_SUM.captures(line) {
            if counts(&c[1], ", ").is_some() {
                suites = Some(SUITES_TOTAL.captures(&c[1]).map_or(0, |t| num(&t[1])));
            }
        } else if let Some(c) = TESTS_SUM.captures(line) {
            if let Some((p, f)) = counts(&c[1], ", ") {
                tests = Some((num(&c[2]), p, f));
            }
        } else if let Some(c) = TIME.captures(line) {
            duration = Some(c[1].trim().to_string());
        } else if let Some(c) = SUITE.captures(line) {
            current_file = Some(g.get(&c[1]));
        } else if let Some(c) = BULLET.captures(line) {
            let name = &c[1];
            if name.starts_with("Console") {
                continue;
            }
            let gi = current_file.unwrap_or_else(|| g.get(""));
            awaiting = g.fail(gi, name, None).map(|fi| (gi, fi));
        } else if let Some(c) = CASE.captures(line) {
            if let Some(gi) = current_file {
                let o = match &c[1] {
                    "✓" | "√" => Outcome::Pass,
                    "✕" | "×" => Outcome::Fail,
                    _ => Outcome::Other,
                };
                g.count(gi, o);
            }
        }
    }
    let (total, passed, failed) = tests?;
    let suites = suites?;
    g.finish("jest", total, passed, failed, duration, Some(suites))
}

// ---------------------------------------------------------------------------
// bun test
//
// Grupo = arquivo (linha `caminho/a.test.ts:`). Assinatura: `Ran N tests
// across M files.`. O erro do bun vem ANTES do `(fail)`: a última linha
// `error: …` desde o teste anterior. No modo agente (`CLAUDECODE=1`) o bun
// só escreve os arquivos com falha e as linhas `(fail)`: sem nenhum
// `(pass)` na saída, não há passaram/total por arquivo. Falha sem arquivo
// (saída cortada por `tail`) vai para o grupo sem nome.

fn parse_bun(lines: &[String]) -> Option<TestReport> {
    re!(
        RAN,
        r"^Ran (\d+) tests? across (\d+) files?\.(?: \[(.+)\])?$"
    );
    re!(PASS_N, r"^\s*(\d+) pass$");
    re!(FAIL_N, r"^\s*(\d+) fail$");
    re!(HEADER, r"^(\S+\.[cm]?[jt]sx?):$");
    re!(
        CASE,
        r"^(\(pass\)|✓|\(fail\)|✗|\(skip\)|\(todo\)|») (.+?)(?: \[\d+(?:\.\d+)?m?s\])?$"
    );
    re!(ERROR, r"^(?:error|\w*Error): ");
    re!(TAIL, r"^\d+ tests? (?:failed|skipped|todo):$");

    let mut ran: Option<(u32, u32, Option<String>)> = None;
    let (mut passed, mut failed) = (None, None);
    let mut current_file: Option<usize> = None;
    let mut in_tail = false;
    let mut any_pass = false;
    let mut last_error: Option<String> = None;
    let mut g = Groups::default();

    for line in lines {
        if let Some(c) = RAN.captures(line) {
            ran = Some((
                num(&c[1]),
                num(&c[2]),
                c.get(3).map(|m| m.as_str().to_string()),
            ));
        } else if let Some(c) = PASS_N.captures(line) {
            passed = Some(num(&c[1]));
        } else if let Some(c) = FAIL_N.captures(line) {
            failed = Some(num(&c[1]));
        } else if let Some(c) = HEADER.captures(line) {
            current_file = Some(g.get(&c[1]));
            in_tail = false;
            last_error = None;
        } else if TAIL.is_match(line) {
            current_file = None;
            in_tail = true;
        } else if let Some(c) = CASE.captures(line) {
            let error = last_error.take();
            let fail = matches!(&c[1], "(fail)" | "✗");
            if in_tail {
                // O bun repete as falhas no fim: só entra a que a saída
                // cortada não mostrou antes.
                if fail && !g.list.iter().any(|gr| gr.seen.contains_key(&c[2])) {
                    let gi = g.get("");
                    g.fail(gi, &c[2], None);
                }
                continue;
            }
            match (&c[1], current_file) {
                ("(pass)" | "✓", Some(gi)) => {
                    any_pass = true;
                    g.count(gi, Outcome::Pass);
                }
                ("(pass)" | "✓", None) => any_pass = true,
                _ if fail => {
                    let gi = current_file.unwrap_or_else(|| g.get(""));
                    g.count(gi, Outcome::Fail);
                    g.fail(gi, &c[2], error.as_deref());
                }
                (_, Some(gi)) => g.count(gi, Outcome::Other),
                (_, None) => {}
            }
        } else if ERROR.is_match(line) {
            last_error = Some(line.clone());
        }
    }
    let (total, files, duration) = ran?;
    for gr in &mut g.list {
        if !any_pass || gr.name.is_empty() {
            gr.counted = false;
        }
    }
    let passed = passed.unwrap_or(0);
    let failed = failed.unwrap_or(0);
    g.finish("bun", total, passed, failed, duration, Some(files))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures sintéticas, escritas à mão.
    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    fn report(s: &str) -> TestReport {
        parse(&lines(s)).expect("deveria reconhecer a saída")
    }

    fn group<'a>(r: &'a TestReport, name: &str) -> &'a TestGroup {
        r.groups
            .iter()
            .find(|g| g.name == name)
            .unwrap_or_else(|| panic!("sem o grupo {name}: {r:?}"))
    }

    const CARGO_GREEN: &str = "\
   Compiling demo v0.1.0 (/home/dev/demo)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 2.10s
     Running unittests src/lib.rs (target/debug/deps/demo-abc123)

running 3 tests
test parser::tests::reads_header ... ok
test parser::tests::reads_body ... ok
test diff::tests::empty ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s
";

    #[test]
    fn cargo_green() {
        let r = report(CARGO_GREEN);
        assert_eq!(r.runner, "cargo");
        assert_eq!((r.total, r.passed, r.failed), (3, 3, 0));
        assert_eq!(r.duration.as_deref(), Some("0.40s"));
        let names: Vec<_> = r.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["parser", "diff"]);
        let p = group(&r, "parser");
        assert_eq!((p.passed, p.total, p.failed), (Some(2), Some(2), 0));
    }

    const CARGO_TWO_BINARIES: &str = "\
     Running unittests src/lib.rs (target/debug/deps/demo-abc123)

running 4 tests
test parser::tests::reads_header ... ok
test parser::tests::reads_body ... FAILED
test diff::tests::empty ... ok
test diff::tests::slow ... ignored

failures:

---- parser::tests::reads_body stdout ----

thread 'parser::tests::reads_body' panicked at src/parser.rs:42:9:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    parser::tests::reads_body

test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.25s

     Running tests/cli.rs (target/debug/deps/cli-def456)

running 2 tests
test prints_help ... ok
test old_style ... FAILED

failures:

---- old_style stdout ----
thread 'old_style' panicked at 'boom: bad input', tests/cli.rs:9:5

failures:
    old_style

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.50s

error: test failed, to rerun pass `--test cli`
";

    #[test]
    fn cargo_two_binaries_sum_and_failures() {
        let r = report(CARGO_TWO_BINARIES);
        assert_eq!((r.total, r.passed, r.failed), (6, 3, 2));
        assert_eq!(r.duration.as_deref(), Some("0.75s"));
        // Falhas primeiro, na ordem da saída.
        let names: Vec<_> = r.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["parser", "tests/cli.rs", "diff"]);
        let p = group(&r, "parser");
        assert_eq!(p.failed, 1);
        assert_eq!(p.failures[0].name, "reads_body");
        assert_eq!(
            p.failures[0].error.as_deref(),
            Some("assertion `left == right` failed")
        );
        let cli = group(&r, "tests/cli.rs");
        assert_eq!(cli.failures[0].name, "old_style");
        assert_eq!(cli.failures[0].error.as_deref(), Some("boom: bad input"));
        let d = group(&r, "diff");
        assert_eq!((d.passed, d.total), (Some(1), Some(2)));
    }

    #[test]
    fn cargo_needs_running_and_result() {
        assert_eq!(parse(&lines("test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s")), None);
        assert_eq!(
            parse(&lines("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s")),
            None
        );
    }

    const GO_GREEN: &str = "\
ok  \texample.com/calc\t0.002s
ok  \texample.com/util\t(cached)
?   \texample.com/cmd\t[no test files]
";

    #[test]
    fn go_green_counts_packages() {
        let r = report(GO_GREEN);
        assert_eq!(r.runner, "go");
        assert_eq!((r.total, r.passed, r.failed), (2, 2, 0));
        assert_eq!(r.groups.len(), 2);
        assert_eq!(r.groups[0].total, None);
    }

    const GO_FAIL: &str = "\
--- FAIL: TestAdd (0.00s)
    calc_test.go:12: expected 3, got 4
--- FAIL: TestDiv (0.00s)
    --- FAIL: TestDiv/zero (0.00s)
        calc_test.go:30: division by zero not caught
FAIL
FAIL\texample.com/calc\t0.003s
ok  \texample.com/util\t0.001s
FAIL
";

    #[test]
    fn go_failures() {
        let r = report(GO_FAIL);
        assert_eq!((r.total, r.passed, r.failed), (2, 1, 1));
        let c = &r.groups[0];
        assert_eq!(c.name, "example.com/calc");
        assert_eq!(c.failed, 2);
        assert_eq!(c.failures[0].name, "TestAdd");
        assert_eq!(
            c.failures[0].error.as_deref(),
            Some("calc_test.go:12: expected 3, got 4")
        );
        assert_eq!(c.failures[1].name, "TestDiv");
        assert_eq!(
            c.failures[1].error.as_deref(),
            Some("calc_test.go:30: division by zero not caught")
        );
    }

    const GO_VERBOSE: &str = "\
=== RUN   TestAdd
    calc_test.go:12: expected 3, got 4
--- FAIL: TestAdd (0.00s)
=== RUN   TestSub
--- PASS: TestSub (0.00s)
FAIL
FAIL\texample.com/calc\t0.003s
";

    #[test]
    fn go_verbose_counts_tests() {
        let r = report(GO_VERBOSE);
        assert_eq!((r.total, r.passed, r.failed), (2, 1, 1));
        let c = &r.groups[0];
        assert_eq!((c.passed, c.total, c.failed), (Some(1), Some(2), 1));
        assert_eq!(
            c.failures[0].error.as_deref(),
            Some("calc_test.go:12: expected 3, got 4")
        );
    }

    const PYTEST_GREEN: &str = "\
============================= test session starts ==============================
platform linux -- Python 3.12.0, pytest-8.0.0, pluggy-1.4.0
rootdir: /home/dev/demo
collected 5 items

tests/test_math.py ...                                                   [ 60%]
tests/test_text.py ..                                                    [100%]

============================== 5 passed in 0.12s ===============================
";

    #[test]
    fn pytest_green() {
        let r = report(PYTEST_GREEN);
        assert_eq!(r.runner, "pytest");
        assert_eq!((r.total, r.passed, r.failed), (5, 5, 0));
        assert_eq!(r.duration.as_deref(), Some("0.12s"));
        let m = group(&r, "tests/test_math.py");
        assert_eq!((m.passed, m.total), (Some(3), Some(3)));
    }

    const PYTEST_FAIL: &str = "\
============================= test session starts ==============================
collected 5 items

tests/test_math.py ..F                                                   [ 60%]
tests/test_text.py ..                                                    [100%]

=================================== FAILURES ===================================
___________________________________ test_sub ___________________________________

    def test_sub():
>       assert 1 - 1 == 2
E       assert 0 == 2

tests/test_math.py:9: AssertionError
=========================== short test summary info ============================
FAILED tests/test_math.py::test_sub - assert 0 == 2
========================= 1 failed, 4 passed in 0.15s ==========================
";

    #[test]
    fn pytest_failure() {
        let r = report(PYTEST_FAIL);
        assert_eq!((r.total, r.passed, r.failed), (5, 4, 1));
        let m = &r.groups[0];
        assert_eq!(m.name, "tests/test_math.py");
        assert_eq!((m.passed, m.total, m.failed), (Some(2), Some(3), 1));
        assert_eq!(m.failures[0].name, "test_sub");
        assert_eq!(m.failures[0].error.as_deref(), Some("assert 0 == 2"));
    }

    #[test]
    fn pytest_quiet_and_no_tests() {
        let r = report("..F..                                                    [100%]\nFAILED tests/test_a.py::test_x - ValueError: nope\n1 failed, 4 passed in 0.10s");
        assert_eq!((r.total, r.passed, r.failed), (5, 4, 1));
        assert_eq!(r.groups[0].total, None);
        assert_eq!(
            r.groups[0].failures[0].error.as_deref(),
            Some("ValueError: nope")
        );
        assert_eq!(
            parse(&lines("============ no tests ran in 0.01s ============")),
            None
        );
        assert_eq!(parse(&lines("I finished the job in 2s")), None);
    }

    const VITEST_GREEN: &str = "
 RUN  v2.1.0 /home/dev/demo

 ✓ src/a.test.ts (8 tests) 5ms
 ✓ src/b.test.ts (1 test) 2ms

 Test Files  2 passed (2)
      Tests  9 passed (9)
   Start at  10:00:00
   Duration  1.90s (transform 40ms, setup 0ms, collect 60ms, tests 7ms)
";

    #[test]
    fn vitest_green() {
        let r = report(VITEST_GREEN);
        assert_eq!(r.runner, "vitest");
        assert_eq!((r.total, r.passed, r.failed), (9, 9, 0));
        assert_eq!(r.duration.as_deref(), Some("1.90s"));
        let a = group(&r, "src/a.test.ts");
        assert_eq!((a.passed, a.total), (Some(8), Some(8)));
    }

    const VITEST_FAIL: &str = "
 ✓ src/a.test.ts (8 tests) 5ms
 ❯ src/b.test.ts (6 tests | 2 failed | 1 skipped) 9ms
   × adds numbers 3ms
     → expected 1 to be 2
   × parses empty 1ms
     → boom

⎯⎯⎯⎯⎯⎯⎯ Failed Tests 2 ⎯⎯⎯⎯⎯⎯⎯

 FAIL  src/b.test.ts > math > adds numbers
AssertionError: expected 1 to be 2 // Object.is equality

- Expected
+ Received

 ❯ src/b.test.ts:5:15
⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[1/2]⎯

 FAIL  src/b.test.ts > parses empty
Error: boom
 ❯ src/b.test.ts:9:11
⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[2/2]⎯

 Test Files  1 failed | 1 passed (2)
      Tests  2 failed | 11 passed | 1 skipped (14)
   Duration  2.05s
";

    #[test]
    fn vitest_failure() {
        let r = report(VITEST_FAIL);
        assert_eq!((r.total, r.passed, r.failed), (14, 11, 2));
        let b = &r.groups[0];
        assert_eq!(b.name, "src/b.test.ts");
        assert_eq!((b.passed, b.total, b.failed), (Some(3), Some(6), 2));
        assert_eq!(b.failures[0].name, "math > adds numbers");
        assert_eq!(
            b.failures[0].error.as_deref(),
            Some("AssertionError: expected 1 to be 2 // Object.is equality")
        );
        assert_eq!(b.failures[1].name, "parses empty");
        assert_eq!(b.failures[1].error.as_deref(), Some("Error: boom"));
    }

    const JEST_GREEN: &str = "\
PASS src/a.test.js
PASS src/b.test.js

Test Suites: 2 passed, 2 total
Tests:       6 passed, 6 total
Snapshots:   0 total
Time:        1.234 s
Ran all test suites.
";

    #[test]
    fn jest_green() {
        let r = report(JEST_GREEN);
        assert_eq!(r.runner, "jest");
        assert_eq!((r.total, r.passed, r.failed), (6, 6, 0));
        assert_eq!(r.duration.as_deref(), Some("1.234 s"));
        assert_eq!(r.groups.len(), 2);
        assert_eq!(r.groups[0].total, None);
    }

    const JEST_FAIL: &str = "\
PASS src/a.test.js
FAIL src/b.test.js
  math
    ✓ adds (2 ms)
    ✕ subtracts (3 ms)

  ● math › subtracts

    expect(received).toBe(expected) // Object.is equality

    Expected: 2
    Received: 0

  ● Console

    console.log
      hello

Summary of all failing tests
FAIL src/b.test.js
  ● math › subtracts

    expect(received).toBe(expected) // Object.is equality

Test Suites: 1 failed, 1 passed, 2 total
Tests:       1 failed, 5 passed, 6 total
Snapshots:   0 total
Time:        0.9 s
";

    #[test]
    fn jest_failure() {
        let r = report(JEST_FAIL);
        assert_eq!((r.total, r.passed, r.failed), (6, 5, 1));
        let b = &r.groups[0];
        assert_eq!(b.name, "src/b.test.js");
        assert_eq!((b.passed, b.total, b.failed), (Some(1), Some(2), 1));
        assert_eq!(b.failures.len(), 1);
        assert_eq!(b.failures[0].name, "math › subtracts");
        assert_eq!(
            b.failures[0].error.as_deref(),
            Some("expect(received).toBe(expected) // Object.is equality")
        );
    }

    const BUN_GREEN: &str = "\
bun test v1.1.30 (7996d06b)

src/a.test.ts:
(pass) math > adds [0.10ms]
(pass) math > subtracts [0.05ms]

src/b.test.ts:
✓ parses [0.20ms]

 3 pass
 0 fail
 4 expect() calls
Ran 3 tests across 2 files. [12.00ms]
";

    #[test]
    fn bun_green() {
        let r = report(BUN_GREEN);
        assert_eq!(r.runner, "bun");
        assert_eq!((r.total, r.passed, r.failed), (3, 3, 0));
        assert_eq!(r.duration.as_deref(), Some("12.00ms"));
        let a = group(&r, "src/a.test.ts");
        assert_eq!((a.passed, a.total), (Some(2), Some(2)));
        assert_eq!(group(&r, "src/b.test.ts").total, Some(1));
    }

    const BUN_FAIL: &str = "\
src/a.test.ts:
(pass) adds [0.10ms]

src/b.test.ts:
1 | import { expect, test } from \"bun:test\";
2 | test(\"divides\", () => {
3 |   expect(1 / 1).toBe(2);
                    ^
error: expect(received).toBe(expected)

Expected: 2
Received: 1

      at <anonymous> (/home/dev/demo/src/b.test.ts:3:17)
(fail) math > divides [0.30ms]
(pass) multiplies [0.02ms]

1 tests failed:
(fail) math > divides [0.30ms]

 2 pass
 1 fail
Ran 3 tests across 2 files. [20.00ms]
";

    #[test]
    fn bun_failure() {
        let r = report(BUN_FAIL);
        assert_eq!((r.total, r.passed, r.failed), (3, 2, 1));
        let b = &r.groups[0];
        assert_eq!(b.name, "src/b.test.ts");
        assert_eq!((b.passed, b.total, b.failed), (Some(1), Some(2), 1));
        assert_eq!(b.failures.len(), 1);
        assert_eq!(b.failures[0].name, "math > divides");
        assert_eq!(
            b.failures[0].error.as_deref(),
            Some("error: expect(received).toBe(expected)")
        );
        assert_eq!(r.groups[1].name, "src/a.test.ts");
    }

    // Modo agente (`CLAUDECODE=1`): sem `(pass)` nem cabeçalho de arquivo verde.
    const BUN_AGENT_GREEN: &str = "\
bun test v1.4.0 (0000000a)

 12 pass
 0 fail
 30 expect() calls
Ran 12 tests across 4 files. [80.00ms]
";

    const BUN_AGENT_FAIL: &str = "\
bun test v1.4.0 (0000000a)

src/lib/math.test.ts:
1 | import { expect, test } from \"bun:test\";
2 | test(\"divides\", () => { expect(1 / 1).toBe(2); });
                                          ^
error: expect(received).toBe(expected)

Expected: 2
Received: 1

      at <anonymous> (/home/dev/demo/src/lib/math.test.ts:2:43)
(fail) divides [0.20ms]

 11 pass
 1 fail
 30 expect() calls
Ran 12 tests across 4 files. [85.00ms]
";

    /// O mesmo com `| tail -6`: o cabeçalho do arquivo ficou de fora.
    const BUN_AGENT_TAIL: &str = "\
(fail) divides [0.20ms]

 11 pass
 1 fail
 30 expect() calls
Ran 12 tests across 4 files. [85.00ms]
";

    #[test]
    fn bun_agent_mode() {
        let r = report(BUN_AGENT_GREEN);
        assert_eq!(
            (r.total, r.passed, r.failed, r.groups_total),
            (12, 12, 0, 4)
        );
        assert!(r.groups.is_empty());

        let r = report(BUN_AGENT_FAIL);
        assert_eq!(
            (r.total, r.passed, r.failed, r.groups_total),
            (12, 11, 1, 4)
        );
        assert_eq!(r.groups.len(), 1);
        let g = &r.groups[0];
        assert_eq!(g.name, "src/lib/math.test.ts");
        // Sem `(pass)` na saída não se sabe quantos passaram no arquivo.
        assert_eq!((g.passed, g.total, g.failed), (None, None, 1));
        assert_eq!(g.failures[0].name, "divides");
        assert_eq!(
            g.failures[0].error.as_deref(),
            Some("error: expect(received).toBe(expected)")
        );

        let r = report(BUN_AGENT_TAIL);
        assert_eq!((r.failed, r.groups_total), (1, 4));
        assert_eq!(r.groups.len(), 1);
        let g = &r.groups[0];
        assert_eq!(g.name, "");
        assert_eq!((g.passed, g.total, g.failed), (None, None, 1));
        assert_eq!(g.failures[0].name, "divides");
    }

    /// A repetição das falhas no fim entra só quando a saída cortada não a
    /// mostrou antes.
    #[test]
    fn bun_tail_repeat_is_not_counted_twice() {
        let r = report(BUN_FAIL);
        assert!(r.groups.iter().all(|g| !g.name.is_empty()));
        let cut = "1 tests failed:\n(fail) math > divides [0.30ms]\n\n 2 pass\n 1 fail\nRan 3 tests across 2 files. [20.00ms]";
        let r = report(cut);
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.groups[0].name, "");
        assert_eq!(r.groups[0].failures[0].name, "math > divides");
    }

    #[test]
    fn groups_total_is_what_the_runner_declares() {
        assert_eq!(report(BUN_GREEN).groups_total, 2);
        assert_eq!(
            report(VITEST_GREEN).groups_total,
            report(VITEST_GREEN).groups.len() as u32
        );
        assert_eq!(
            report(JEST_FAIL).groups_total,
            report(JEST_FAIL).groups.len() as u32
        );
        assert_eq!(
            report(CARGO_GREEN).groups_total,
            report(CARGO_GREEN).groups.len() as u32
        );
    }

    #[test]
    fn jest_failure_without_a_file_is_kept() {
        let s = "  ● math › divides\n\n    expect(received).toBe(expected)\n\nTest Suites: 1 failed, 2 passed, 3 total\nTests:       1 failed, 5 passed, 6 total\nTime:        1.2 s";
        let r = report(s);
        assert_eq!(r.groups_total, 3);
        assert_eq!(r.groups.len(), 1);
        assert_eq!(r.groups[0].name, "");
        assert_eq!(r.groups[0].failures[0].name, "math › divides");
    }

    /// Tirar o ANSI não pode juntar um segredo que a redação deixou passar.
    #[test]
    fn secret_joined_by_ansi_removal_is_redacted() {
        let s = "src/a.test.ts:\nError: bad key \x1b[31msk-SYNTHETICabcdefghijklmnop1234\x1b[39m\n(fail) reads the key [0.10ms]\n\n 0 pass\n 1 fail\nRan 1 test across 1 file. [1.00ms]";
        let r = report(s);
        let e = r.groups[0].failures[0].error.as_deref().unwrap_or_default();
        assert!(e.starts_with("Error: bad key"), "{e}");
        assert!(!e.contains("sk-SYNTH"), "{e}");
    }

    #[test]
    fn long_names_are_capped() {
        let long = "x".repeat(500);
        let s = format!("running 1 test\ntest {long}::{long} ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s");
        let r = report(&s);
        let g = &r.groups[0];
        assert_eq!(g.name.chars().count(), MAX_NAME_CHARS);
        assert!(g.name.ends_with('…'));
        assert_eq!(g.failures[0].name.chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn not_tests_are_none() {
        let ls = "total 16\ndrwxr-xr-x  4 dev staff  128 Dec 13 10:00 .\n-rw-r--r--  1 dev staff   42 Dec 13 10:00 test_result.txt";
        let status = "On branch main\nChanges not staged for commit:\n\tmodified:   src/tests/foo.rs\n\nno changes added to commit";
        let cat = "# Notas\nO test result: ok aparece no fim.\nrunning tests is fun\nTests: a lot\nok  go home\nRan out of tests";
        for s in [ls, status, cat, ""] {
            assert_eq!(parse(&lines(s)), None, "{s}");
        }
    }

    #[test]
    fn zero_total_is_none() {
        assert_eq!(parse(&lines("Ran 0 tests across 0 files. [1.00ms]")), None);
        assert_eq!(
            parse(&lines(
                " Test Files  no tests (0)\n      Tests  0 passed (0)"
            )),
            None
        );
    }

    #[test]
    fn ansi_is_stripped() {
        let colored: String = CARGO_GREEN
            .replace("... ok", "... \x1b[32mok\x1b[0m")
            .replace("test result: ok", "test result: \x1b[32mok\x1b[0m");
        let r = report(&colored);
        assert_eq!((r.total, r.passed), (3, 3));
    }

    #[test]
    fn caps_groups_failures_and_error() {
        let mut s = String::from("running 51 tests\n");
        for i in 0..51 {
            s.push_str(&format!("test m{i}::t ... ok\n"));
        }
        s.push_str("test result: ok. 51 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n");
        let r = report(&s);
        assert_eq!(r.groups.len(), MAX_GROUPS);
        assert_eq!(r.groups[0].name, "m0");
        assert_eq!(r.groups_total, 51);

        let long = "é".repeat(500);
        let mut s = String::from("running 25 tests\n");
        for i in 0..25 {
            s.push_str(&format!("test m::t{i} ... FAILED\n"));
        }
        s.push_str(&format!(
            "failures:\n---- m::t0 stdout ----\nthread 'm::t0' panicked at src/m.rs:1:1:\n{long}\n"
        ));
        s.push_str("test result: FAILED. 0 passed; 25 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n");
        let r = report(&s);
        let m = &r.groups[0];
        assert_eq!(m.failed, 25);
        assert_eq!(m.failures.len(), MAX_FAILURES);
        let e = m.failures[0].error.as_deref().unwrap_or_default();
        assert_eq!(e.chars().count(), MAX_ERROR_CHARS);
        assert!(e.ends_with('…'));
    }

    #[test]
    fn failing_groups_first() {
        let s = "running 3 tests\ntest a::x ... ok\ntest b::y ... ok\ntest c::z ... FAILED\ntest result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s";
        let r = report(s);
        let names: Vec<_> = r.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["c", "a", "b"]);
    }
}
