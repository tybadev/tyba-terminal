//! A redação do app: os padrões do crate comum (`tyba-redact`) com os
//! literais do Orbit e as impressões de segredo de snippet por cima.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use parking_lot::RwLock;

pub use tyba_redact::{looks_like_key_body, REDACTION_MARK};

/// Valores literais a redigir além dos padrões: as variáveis secretas do
/// Orbit vigentes ([`crate::orbit::secret`]), por chave de quem registrou.
static LITERALS: LazyLock<RwLock<BTreeMap<String, String>>> = LazyLock::new(Default::default);

/// Literal mais curto que isto não é redigido: "1" ou "ok" virariam marca em
/// toda saída.
pub const MIN_LITERAL_CHARS: usize = 4;

/// Passa a redigir `value` (ou para, se for curto demais), sob `key`.
pub fn set_literal(key: &str, value: &str) {
    let mut literals = LITERALS.write();
    if value.chars().count() < MIN_LITERAL_CHARS {
        literals.remove(key);
    } else {
        literals.insert(key.to_string(), value.to_string());
    }
}

/// Para de redigir o literal de `key`.
pub fn forget_literal(key: &str) {
    LITERALS.write().remove(key);
}

/// Os literais vigentes no texto, o mais longo primeiro (um literal que
/// contém outro sai inteiro). `Borrowed` quando nenhum aparece.
fn redact_literals(input: &str) -> Cow<'_, str> {
    let literals = LITERALS.read();
    if literals.is_empty() {
        return Cow::Borrowed(input);
    }
    let mut found: Vec<&str> = literals
        .values()
        .map(String::as_str)
        .filter(|v| input.contains(v))
        .collect();
    if found.is_empty() {
        return Cow::Borrowed(input);
    }
    found.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = input.to_string();
    for v in found {
        out = out.replace(v, REDACTION_MARK);
    }
    Cow::Owned(out)
}

/// Os literais em memória e as impressões dos segredos de snippet
/// ([`super::prints`]), que sobrevivem a reiniciar o app.
fn redact_known(input: &str) -> Cow<'_, str> {
    match redact_literals(input) {
        Cow::Borrowed(s) => super::prints::redact(s),
        Cow::Owned(s) => Cow::Owned(super::prints::redact(&s).into_owned()),
    }
}

pub fn redact(input: &str) -> Cow<'_, str> {
    match redact_known(input) {
        Cow::Borrowed(s) => tyba_redact::redact(s),
        Cow::Owned(s) => Cow::Owned(tyba_redact::redact(&s).into_owned()),
    }
}

/// Mesmos padrões do [`redact`], como pergunta: o texto carrega um segredo?
pub fn contains_secret(input: &str) -> bool {
    matches!(redact_known(input), Cow::Owned(_)) || tyba_redact::contains_secret(input)
}

/// [`redact`] linha a linha, lembrando do bloco de chave aberto
/// ([`tyba_redact::LineRedactor`], com os literais e as impressões do app).
///
/// Como no `redact`, `Cow::Owned` quer dizer que algo foi redigido.
#[derive(Default)]
pub struct LineRedactor(tyba_redact::LineRedactor);

impl LineRedactor {
    pub fn line<'a>(&mut self, line: &'a str) -> Cow<'a, str> {
        self.0.line(line, redact)
    }

    /// Depois de um buraco no fluxo: ver
    /// [`tyba_redact::LineRedactor::assume_open_key`].
    pub fn assume_open_key(&mut self) {
        self.0.assume_open_key();
    }

    /// A linha fecha uma chave cujo começo este redator não viu (o teto de
    /// linhas cortou a cabeça do bloco). Quem tem as linhas anteriores redige
    /// para trás as que parecem corpo.
    pub fn closes_unseen(&self, line: &str) -> bool {
        self.0.closes_unseen(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Os testes só de padrão moram no crate `tyba-redact`; aqui ficam os da
    // composição do app (literais, impressões, hook do servidor).

    /// O resumo que o hook do servidor corta (`tyba-ptyd`, decisão 8) chega
    /// aqui antes de ser redigido: uma chave PEM cortada no meio ainda é
    /// reconhecida, e nada do corpo sobra.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_pem_cut_by_the_remote_hook_is_still_redacted() {
        let line = &"SYNTHETICFAKE".repeat(5)[..64];
        let lines = format!("{line}\n").repeat(6);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{lines}-----END PRIVATE KEY-----\n");
        let text = format!("A chave:\n{pem}");
        let summary = tyba_ptyd::hook::clip_summary(&text).unwrap();
        assert!(summary.len() < text.len(), "não cortou");
        let redacted = redact(&summary);
        assert!(!redacted.contains("SYNTHETICFAKE"), "{redacted}");
        assert!(redacted.contains("A chave:"), "{redacted}");
    }

    #[test]
    fn redacts_registered_literals_until_forgotten() {
        // Fixtures sintéticas e únicas: o registro é global aos testes.
        let slot = "teste:redacts_registered_literals";
        let value = "fixture-literal-Zq81Ww";
        let line = format!("curl -H 'Authorization: Bearer {value}' http://x");
        assert_eq!(redact(&line), line);
        set_literal(slot, value);
        let out = redact(&line).into_owned();
        assert!(!out.contains(value), "{out}");
        assert!(out.contains(REDACTION_MARK), "{out}");
        assert!(contains_secret(&line));
        let mut lines = LineRedactor::default();
        assert!(!lines.line(&line).contains(value));
        forget_literal(slot);
        assert_eq!(redact(&line), line);
    }

    #[test]
    fn short_literal_is_not_registered() {
        let slot = "teste:short_literal";
        set_literal(slot, "xyz");
        assert_eq!(redact("xyz abc"), "xyz abc");
        set_literal(slot, "fixture-short-to-long-Hh2");
        set_literal(slot, "xy");
        assert_eq!(
            redact("fixture-short-to-long-Hh2"),
            "fixture-short-to-long-Hh2"
        );
    }

    #[test]
    fn passes_clean_text_through_without_allocating() {
        let input = "just some normal terminal output, nothing secret here";
        let out = redact(input);
        assert_eq!(out, input);
        assert!(matches!(out, Cow::Borrowed(_)));
    }
}
