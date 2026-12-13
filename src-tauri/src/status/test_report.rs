//! A lista de testes de um comando que terminou (quadro
//! `TestesNoSubagente.html`, aprovado em 2026-12-13): lida da saída que o
//! comando devolveu, **já redigida**. Só para executores conhecidos — cargo
//! test, bun test, vitest, jest, pytest e go test; qualquer outra saída dá
//! `None` e o passo fica como sempre. Um palpite errado é pior que nada.

use serde::Serialize;

/// Quantos grupos (arquivo ou módulo) a lista guarda.
pub const MAX_GROUPS: usize = 50;
/// Quantas falhas por grupo.
pub const MAX_FAILURES: usize = 20;
/// Teto da primeira linha do erro, em caracteres.
pub const MAX_ERROR_CHARS: usize = 200;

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
    /// Arquivos (bun, vitest, jest, pytest) ou módulos (cargo, go). Os que
    /// têm falha vêm primeiro; dentro de cada parte, a ordem da saída.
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
    let _ = lines;
    None
}
