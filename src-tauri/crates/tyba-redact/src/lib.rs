//! Redação de segredos por padrões (princípio 10): chaves privadas (PEM, PGP,
//! PuTTY), tokens com prefixo conhecido (AWS, OpenAI, GitHub, GitLab, Slack,
//! Google), JWT e a senha de URL.
//!
//! Só o que não depende de estado: os literais do Orbit e as impressões de
//! segredo de snippet ficam no app (`session::redact`), que os aplica antes
//! destes padrões. Sem dependência além do `regex`: o crate vai para o
//! `tyba-ptyd` (também musl estático no remoto), que o aplica sempre ao
//! registro de sessões, como piso.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

pub const REDACTION_MARK: &str = "[REDACTED]";

// Texto que se mostra em outra tela (rótulo, título, célula de tabela): o
// mesmo critério no app e no daemon, em todo SO.

/// ZWJ e seletores de variação montam emoji (`👩‍💻`, `⚙️`) e não invertem
/// direção nem escondem texto: quem limpa invisíveis para mostrar os mantém.
pub fn composes(c: char) -> bool {
    matches!(c, '\u{200D}' | '\u{FE00}'..='\u{FE0F}')
}

/// Formatação e branco que não se vê (Unicode Cf, Zl, Zp e os preenchedores).
/// Inclui as tags (`U+E0000–E007F`: escondem texto ASCII inteiro, o
/// "ASCII smuggling"), a formatação musical (`U+1D173–1D17A`) e o braille
/// em branco (`U+2800`, T8). A bandeira de subdivisão (🏴 + tags) vira 🏴.
pub fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{2800}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Marcas combinantes (Unicode `M`) que um mesmo caractere-base mostrado
/// mantém. Escrita real chega a 5 ou 6 numa sílaba (birmanês "လျှော့": Mc Mn Mc
/// Mc Mn; tibetano com subjuntas); acima de 8 é "zalgo", que cobre as linhas
/// vizinhas da tela (T8). A conta é por caractere-base: os invisíveis no meio
/// (ZWJ, seletores) não a zeram, senão `marca×4 + ZWJ` repetido passaria.
pub const MAX_MARKS: usize = 8;

static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{M}$").unwrap());

fn is_mark(c: char) -> bool {
    let mut buf = [0u8; 4];
    MARK.is_match(c.encode_utf8(&mut buf))
}

/// Cada caractere de `text` e se ele passa de [`MAX_MARKS`] marcas no
/// caractere-base dele. Os seletores (`FE00–FE0F`, que também são `M`) e os
/// invisíveis não contam nem zeram a conta.
fn over_marks(text: &str) -> impl Iterator<Item = (char, bool)> + '_ {
    let mut run = 0usize;
    text.chars().map(move |c| {
        if composes(c) || invisible(c) {
            (c, false)
        } else if is_mark(c) {
            run += 1;
            (c, run > MAX_MARKS)
        } else {
            run = 0;
            (c, false)
        }
    })
}

/// Algum caractere-base leva mais de [`MAX_MARKS`] marcas combinantes?
pub fn stacked_marks(text: &str) -> bool {
    over_marks(text).any(|(_, over)| over)
}

/// O texto sem as marcas combinantes além de [`MAX_MARKS`] em cada
/// caractere-base.
pub fn cap_marks(text: &str) -> Cow<'_, str> {
    if !stacked_marks(text) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        over_marks(text)
            .filter(|(_, over)| !over)
            .map(|(c, _)| c)
            .collect(),
    )
}

/// Começo e fim de um bloco de chave privada: PEM (PKCS#1/#8, EC, OpenSSH,
/// cifrada), PGP armor e a parte privada do `.ppk` do PuTTY.
const KEY_START: &str =
    r"-----BEGIN (?:[A-Z ]*PRIVATE KEY|PGP PRIVATE KEY BLOCK)-----|Private-Lines: *[0-9]+";
const KEY_END: &str =
    r"-----END (?:[A-Z ]*PRIVATE KEY|PGP PRIVATE KEY BLOCK)-----|Private-MAC: *[0-9A-Fa-f]*";
/// Cabeçalho que pode estar DENTRO de um bloco de chave (PEM cifrado, armor
/// do PGP); o resto do corpo é base64.
const KEY_HEADER: &str = r"(?:Proc-Type|DEK-Info|Comment|Version|Hash):";
/// Quebra de linha real ou `\n` escapado (chave dentro de JSON/YAML).
const KEY_SEP: &str = r"(?:[\t ]*(?:\r?\n|\\n))+[\t ]*";
/// Prefixo de número de linha que ferramentas põem em cada linha do arquivo:
/// `cat -n` e o Read do Claude (`     2\tMIIE…`, `     2→MIIE…`) e o
/// `grep -n` (`caminho:2:MIIE…`, `2:MIIE…`, `caminho-2-` no contexto). Sem
/// ele na regra, só o BEGIN de uma chave lida assim virava marca e o corpo
/// passava inteiro.
/// O caminho do grep pode ter espaço e `:` (drive do Windows): vai até o
/// último `:n:` da linha. O crate `regex` é linear, então o `.*?` não explode.
const LINE_PREFIX: &str = r"(?:[\t ]*[0-9]+(?:\t|→)|(?:[^\r\n]*?[:-])?[0-9]+[:-])";

/// O bloco de chave vem primeiro. Ele engole a linha do começo, as linhas
/// seguintes enquanto tiverem cara de corpo e, se vier logo depois, a do fim.
/// Um BEGIN citado (`rg`, diff de fixture) leva só ele mesmo: a primeira linha
/// que não parece corpo encerra o bloco.
///
/// Linha real de corpo precisa ir até o fim da linha (`(?m:$)`), senão o
/// base64 comeria o prefixo de `src/a.rs:10: …`. No `\n` escapado não há fim
/// de linha a exigir; o pior caso é um prefixo a mais dentro da mesma string.
static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    let real_line = format!(
        r"(?:[\t ]*\r?\n)+[\t ]*{LINE_PREFIX}?(?:{KEY_HEADER}[^\r\n]*|[A-Za-z0-9+/=]+[\t ]*\r?(?m:$))"
    );
    let escaped_line = format!(r#"(?:\\n)+(?:{KEY_HEADER}[^\\"\r\n]*|[A-Za-z0-9+/=]+)"#);
    let key_block = format!(
        r"(?:{KEY_START})(?:{real_line}|{escaped_line})*(?:{KEY_SEP}{LINE_PREFIX}?(?:{KEY_END}))?"
    );
    // Token de prefixo só vale no começo de uma palavra: sem a fronteira,
    // `task-runner-for-monorepos` virava `ta[REDACTED]`. O crate `regex` não
    // tem lookbehind, então o caractere anterior entra no match (grupo `b`) e
    // o `redact` o devolve. `\n` escapado conta como fronteira (JSON).
    let prefixed = [
        r"(?:AKIA|ASIA)[0-9A-Z]{16}",
        r"sk-[A-Za-z0-9_-]{20,}",
        r"gh[pousr]_[A-Za-z0-9]{20,}",
        r"github_pat_[A-Za-z0-9_]{20,}",
        r"glpat-[A-Za-z0-9_-]{20,}",
        r"(?:xoxe\.)?xox[abposre]-[A-Za-z0-9-]{10,}",
        r"xapp-[A-Za-z0-9-]{10,}",
        r"AIza[0-9A-Za-z_-]{35}",
    ]
    .join("|");
    let bounded = format!(r"(?:^|(?P<b>\\[nrt]|[^A-Za-z0-9]))(?:{prefixed})");
    Regex::new(
        &[
            key_block.as_str(),
            bounded.as_str(),
            // base64("-----BEGIN"): PEM inteiro em base64 (Secret do
            // Kubernetes). Certificado também cai aqui, e tudo bem.
            r"LS0tLS1CRUdJTi[A-Za-z0-9+/=]*",
            r"eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
        ]
        .join("|"),
    )
    .unwrap()
});

/// `scheme://user:SENHA@host`: o grupo 1 fica, só a senha vira marca. A senha
/// vai até o ÚLTIMO `@` antes de `/`, `?`, `#`, aspas ou espaço — host nunca
/// tem `@`, senha crua às vezes tem.
///
/// O grupo 2 marca o digest de imagem (`docker://alpine:3.18@sha256:…`): tem a
/// forma de `user:senha@`, mas é tag e hash, e fica como está.
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z][A-Za-z0-9+.-]*://[^\s:/@]*:)[^\s/?#"'<>]+@(sha(?:256|512):)?"#).unwrap()
});

/// As senhas de URL do texto, pulando digest de imagem. `Borrowed` quando não
/// há nenhuma.
fn redact_url_passwords(input: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut last = 0;
    for c in URL_PASSWORD.captures_iter(input) {
        if c.get(2).is_some() {
            continue;
        }
        let m = c.get(0).unwrap();
        out.push_str(&input[last..m.start()]);
        out.push_str(&c[1]);
        out.push_str(REDACTION_MARK);
        out.push('@');
        last = m.end();
    }
    if last == 0 {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[last..]);
    Cow::Owned(out)
}

static KEY_START_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(KEY_START).unwrap());
static KEY_END_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(KEY_END).unwrap());
static KEY_BODY_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^\s*{LINE_PREFIX}?(?:[A-Za-z0-9+/=]*|{KEY_HEADER}.*)\s*$"
    ))
    .unwrap()
});

/// Os padrões no texto: cada segredo vira [`REDACTION_MARK`]. `Borrowed`
/// quando não há nenhum.
pub fn redact(input: &str) -> Cow<'_, str> {
    // O bloco de chave vira UMA marca seguida das quebras que ele tinha: o
    // texto mantém o número de linhas (`error_line` do CI, export de logs).
    let mark = |c: &regex::Captures| {
        if let Some(b) = c.name("b") {
            return format!("{}{REDACTION_MARK}", b.as_str());
        }
        let m = &c[0];
        let nl = if m.contains("\r\n") { "\r\n" } else { "\n" };
        format!("{REDACTION_MARK}{}", nl.repeat(m.matches('\n').count()))
    };
    match SECRETS.replace_all(input, mark) {
        Cow::Borrowed(s) => redact_url_passwords(s),
        Cow::Owned(s) => Cow::Owned(redact_url_passwords(&s).into_owned()),
    }
}

/// Mesmos padrões do [`redact`], como pergunta: o texto carrega um segredo?
pub fn contains_secret(input: &str) -> bool {
    SECRETS.is_match(input)
        || URL_PASSWORD
            .captures_iter(input)
            .any(|c| c.get(2).is_none())
}

/// A linha poderia ser corpo de uma chave: base64, vazia ou cabeçalho de PEM
/// cifrado / armor do PGP.
pub fn looks_like_key_body(line: &str) -> bool {
    KEY_BODY_LINE.is_match(line)
}

/// Redação linha a linha, lembrando do bloco de chave aberto.
///
/// Quem redige por linha lógica (blocos) recebe o BEGIN, o corpo base64 e o
/// END separados. O `redact` sozinho esconderia só a linha do BEGIN, e o corpo
/// — que É a chave — passaria. Aqui, depois de um começo de chave, as linhas
/// com cara de corpo viram marca até o fim do bloco ou até a primeira que não
/// parece corpo — essa fecha o estado e é redigida normalmente, para um BEGIN
/// citado não apagar o resto da saída. Base64 solto fora de um bloco não é
/// tocado: hash e dump dariam falso positivo demais.
///
/// A redação de cada linha é de quem chama (`redact`): o app passa a dele,
/// com os literais e as impressões por cima destes padrões. Como no
/// `redact`, `Cow::Owned` quer dizer que algo foi redigido.
#[derive(Default)]
pub struct LineRedactor {
    in_key: bool,
}

impl LineRedactor {
    pub fn line<'a>(&mut self, line: &'a str, redact: fn(&str) -> Cow<'_, str>) -> Cow<'a, str> {
        if self.in_key {
            if let Some(end) = KEY_END_RE.find(line) {
                self.in_key = false;
                let rest = self.line(&line[end.end()..], redact);
                return Cow::Owned(format!("{REDACTION_MARK}{rest}"));
            }
            if looks_like_key_body(line) {
                return Cow::Owned(REDACTION_MARK.to_string());
            }
            self.in_key = false;
        }
        let out = redact(line);
        // Começo de chave sempre redige, então `Borrowed` dispensa a busca.
        if matches!(out, Cow::Owned(_)) {
            self.in_key = KEY_START_RE
                .find_iter(line)
                .last()
                .is_some_and(|b| !KEY_END_RE.is_match(&line[b.end()..]));
        }
        out
    }

    /// O que vem a seguir pode ser o corpo de uma chave cujo começo se perdeu
    /// (buraco no fluxo): segue como se o bloco estivesse aberto — as linhas
    /// com cara de corpo viram marca até o fim do bloco ou até a primeira que
    /// não parece corpo. Para quem grava em fluxo e não tem como redigir para
    /// trás ([`Self::closes_unseen`]).
    pub fn assume_open_key(&mut self) {
        self.in_key = true;
    }

    /// A linha fecha uma chave cujo começo este redator não viu (o teto de
    /// linhas cortou a cabeça do bloco). Quem tem as linhas anteriores redige
    /// para trás as que parecem corpo.
    pub fn closes_unseen(&self, line: &str) -> bool {
        !self.in_key
            && KEY_END_RE
                .find(line)
                .is_some_and(|e| !KEY_START_RE.is_match(&line[..e.start()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T8: tags, formatação musical e braille em branco são invisíveis; o
    /// resto do plano 14 e o braille com pontos não.
    #[test]
    fn tag_chars_musical_format_and_blank_braille_are_invisible() {
        for c in [
            '\u{E0000}',
            '\u{E0001}',
            '\u{E0041}',
            '\u{E007F}',
            '\u{1D173}',
            '\u{1D17A}',
            '\u{2800}',
        ] {
            assert!(invisible(c), "{:X}", c as u32);
        }
        for c in ['\u{E0080}', '\u{1D172}', '\u{1D17B}', '\u{2801}', 'a'] {
            assert!(!invisible(c), "{:X}", c as u32);
        }
        // "ASCII smuggling": "ok" + "rm -rf" em tags some inteiro.
        let hidden: String = "rm -rf"
            .chars()
            .map(|c| char::from_u32(0xE0000 + c as u32).unwrap())
            .collect();
        let shown: String = format!("ok{hidden}")
            .chars()
            .filter(|c| !invisible(*c))
            .collect();
        assert_eq!(shown, "ok");
    }

    /// T8: pilhas de marcas combinantes acima de [`MAX_MARKS`] são cortadas;
    /// o acento real, o birmanês, o emoji com seletor e o keycap ficam
    /// inteiros.
    #[test]
    fn stacked_combining_marks_are_capped() {
        let zalgo = format!("a{}b", "\u{0301}".repeat(40));
        assert!(stacked_marks(&zalgo));
        assert_eq!(
            cap_marks(&zalgo),
            format!("a{}b", "\u{0301}".repeat(MAX_MARKS))
        );
        // Marcas de tipos diferentes contam juntas.
        let mixed = "e\u{0301}\u{0302}\u{0323}\u{0308}\u{20DD}\u{0489}\u{0300}\u{0304}\u{0306}x";
        assert!(stacked_marks(mixed));
        assert_eq!(cap_marks(mixed).chars().count(), 1 + MAX_MARKS + 1);
        for real in [
            "e\u{0323}\u{0302}", // ệ decomposto
            "⚙\u{FE0F} infra",   // seletor
            "1\u{FE0F}\u{20E3}", // keycap
            "café",
            "\u{0E01}\u{0E34}\u{0E48}", // tailandês: vogal + tom
            "Mac \u{101C}\u{103B}\u{103E}\u{1031}\u{102C}\u{1037}", // birmanês, 5 marcas
            "👩\u{200D}💻 api",
            &format!("x{}", "\u{0301}".repeat(MAX_MARKS)),
        ] {
            assert!(!stacked_marks(real), "{real:?}");
            assert!(matches!(cap_marks(real), Cow::Borrowed(_)), "{real:?}");
        }
    }

    /// Gate do T8b, S2: ZWJ ou seletor no meio da pilha não zeram a conta.
    #[test]
    fn invisibles_inside_a_stack_do_not_reset_the_count() {
        for joiner in ["\u{200D}", "\u{FE0F}", "\u{200B}"] {
            let zalgo = format!(
                "a{}b",
                format!("{}{joiner}", "\u{0301}".repeat(4)).repeat(7)
            );
            assert!(stacked_marks(&zalgo), "{joiner:?}");
            let capped = cap_marks(&zalgo);
            assert_eq!(
                capped.chars().filter(|c| *c == '\u{0301}').count(),
                MAX_MARKS,
                "{joiner:?}"
            );
        }
    }

    /// PEM sintético lido por ferramenta: cru, `cat -n` com tab, Read do
    /// Claude com `→` e `grep -n` com caminho. Nenhuma linha de corpo nem o
    /// END passam, nem no `redact` nem no `LineRedactor`.
    #[test]
    fn pem_with_line_number_prefixes_is_redacted_whole() {
        let body = [
            "SYNTHETICFAKEbodyAAAA0001",
            "SYNTHETICFAKEbodyBBBB0002",
            "SYNTHETICFAKEbodyCC==",
        ];
        let mut lines = vec!["-----BEGIN PRIVATE KEY-----".to_string()];
        lines.extend(body.iter().map(|b| b.to_string()));
        lines.push("-----END PRIVATE KEY-----".to_string());
        type Fmt = dyn Fn(usize, &str) -> String;
        let formats: [&Fmt; 6] = [
            &|_, l| l.to_string(),
            &|n, l| format!("{n:>6}\t{l}"),
            &|n, l| format!("{n:>6}→{l}"),
            &|n, l| format!("keys/fake.pem:{n}:{l}"),
            &|n, l| format!("my keys/fake.pem:{n}:{l}"),
            &|n, l| format!("C:\\Users\\x\\fake.pem:{n}:{l}"),
        ];
        for fmt in formats {
            let text: Vec<String> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| fmt(i + 1, l))
                .collect();
            let text = format!("antes\n{}\ndepois\n", text.join("\n"));
            let out = redact(&text).into_owned();
            assert!(!out.contains("SYNTHETICFAKE"), "{out}");
            assert!(!out.contains("END PRIVATE"), "{out}");
            assert!(out.contains("antes") && out.contains("depois"), "{out}");
            assert_eq!(out.lines().count(), text.lines().count(), "{out}");
            let mut r = LineRedactor::default();
            for line in text.lines() {
                let red = r.line(line, redact);
                assert!(
                    !red.contains("SYNTHETICFAKE") && !red.contains("END PRIVATE"),
                    "{red}"
                );
            }
        }
    }

    #[test]
    fn redacts_forge_tokens() {
        for token in [
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "gho_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
            "glpat-abcdefghij1234567890xy",
        ] {
            let line = format!("remote https://x:{token}@host/r");
            let out = redact(&line);
            assert!(!out.contains(token), "{out}");
        }
    }

    #[test]
    fn redacts_aws_access_key_id() {
        let out = redact("export AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE next");
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(out.contains(REDACTION_MARK));
    }

    #[test]
    fn redacts_openai_style_key() {
        let key = "sk-abcdef1234567890ABCDEFghijkl";
        let line = format!("token: {key} loaded");
        let out = redact(&line);
        assert!(!out.contains(key));
        assert!(out.contains(REDACTION_MARK));
    }

    #[test]
    fn redacts_jwt() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let line = format!("Authorization: Bearer {jwt}");
        let out = redact(&line);
        assert!(!out.contains(jwt));
        assert!(out.contains(REDACTION_MARK));
    }

    #[test]
    fn redacts_every_secret_on_a_line() {
        let line = "k1=AKIAIOSFODNN7EXAMPLE k2=sk-abcdef1234567890ABCDEFghijkl end";
        let out = redact(line);
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!out.contains("sk-abcdef1234567890ABCDEFghijkl"));
        assert_eq!(out.matches(REDACTION_MARK).count(), 2);
    }

    #[test]
    fn a_token_prefix_inside_a_word_is_not_a_token() {
        // Falso positivo visto: `sk-` no meio de `task-…`.
        for clean in [
            "npm i task-runner-for-monorepos".to_string(),
            format!("disk-{}", "a".repeat(30)),
            format!("x{}", fake("ghp_", "a", 25)),
            format!("my{}", fake("glpat-", "a", 25)),
            format!("x{}", fake("xoxb-", "0", 24)),
            format!("ZAKIA{}", "Q".repeat(16)),
            format!("bAIza{}", "a".repeat(35)),
        ] {
            assert_eq!(redact(&clean), clean.as_str());
            assert!(!contains_secret(&clean), "{clean}");
        }
    }

    #[test]
    fn a_token_after_a_separator_is_still_redacted() {
        let sk = fake("sk-", "FAKE0", 5);
        let ghp = fake("ghp_", "FAKE0", 5);
        let akia = fake("AKIA", "FAKE", 4);
        assert_eq!(redact(&format!("OPENAI_KEY={sk}")), "OPENAI_KEY=[REDACTED]");
        assert_eq!(redact(&format!("\"{sk}\"")), "\"[REDACTED]\"");
        assert_eq!(redact(&sk), REDACTION_MARK);
        assert_eq!(redact(&format!("a\n{ghp}")), "a\n[REDACTED]");
        assert_eq!(
            redact(&format!("{{\"k\":\"x\\n{ghp}\"}}")),
            "{\"k\":\"x\\n[REDACTED]\"}"
        );
        assert_eq!(redact(&format!("{akia},{sk}")), "[REDACTED],[REDACTED]");
        assert_eq!(redact(&format!("id={akia}")), "id=[REDACTED]");
    }

    /// Segredo sintético montado em runtime: o literal inteiro nunca aparece no
    /// fonte (repo público, scanner de segredo do GitHub).
    fn fake(prefix: &str, body: &str, n: usize) -> String {
        format!("{prefix}{}", body.repeat(n))
    }

    #[test]
    fn redacts_only_the_password_of_a_url_credential() {
        for (url, want) in [
            (
                "postgres://app:senha@db:5432/x",
                "postgres://app:[REDACTED]@db:5432/x",
            ),
            (
                "mysql://root:pw123@127.0.0.1/db",
                "mysql://root:[REDACTED]@127.0.0.1/db",
            ),
            (
                "redis://:senha@cache:6379",
                "redis://:[REDACTED]@cache:6379",
            ),
            (
                "mongodb+srv://u:p@cluster0.example.net/app",
                "mongodb+srv://u:[REDACTED]@cluster0.example.net/app",
            ),
            (
                "https://user:token@host/r",
                "https://user:[REDACTED]@host/r",
            ),
            ("postgres://u:p@ss@db/x", "postgres://u:[REDACTED]@db/x"),
        ] {
            let line = format!("DATABASE_URL={url} ok");
            assert_eq!(redact(&line), format!("DATABASE_URL={want} ok"));
        }
    }

    #[test]
    fn leaves_urls_without_password_alone() {
        for line in [
            "postgres://db:5432/x",
            "https://user@host/r",
            "http://localhost:8080/a?next=b@c",
            "git@github.com:org/repo.git",
            "see https://host:443/x and mail me@host",
        ] {
            assert!(matches!(redact(line), Cow::Borrowed(_)), "{line}");
            assert!(!contains_secret(line), "{line}");
        }
    }

    #[test]
    fn an_image_digest_is_not_a_url_password() {
        for algo in ["sha256", "sha512"] {
            let line = format!("image: docker://alpine:3.18@{algo}:{}", "ab".repeat(32));
            assert!(matches!(redact(&line), Cow::Borrowed(_)), "{line}");
            assert!(!contains_secret(&line), "{line}");
        }
        // Vizinho: uma senha de verdade na mesma linha ainda sai.
        let line = format!(
            "docker://alpine:3.18@sha256:{} postgres://u:p@db/x",
            "ab".repeat(32)
        );
        let out = redact(&line);
        assert!(out.ends_with("postgres://u:[REDACTED]@db/x"), "{out}");
        assert!(out.contains("alpine:3.18@sha256:"), "{out}");
    }

    #[test]
    fn redacts_slack_app_and_refresh_tokens() {
        for token in [
            fake("xapp-1-", "A0", 12),
            fake("xoxe-1-", "B1", 12),
            fake("xoxe.xoxp-1-", "C2", 12),
        ] {
            let line = format!("SLACK={token} ok");
            assert_eq!(redact(&line), "SLACK=[REDACTED] ok", "{token}");
        }
        assert!(!contains_secret("xapp-curto"));
    }

    #[test]
    fn redacts_base64_of_a_pem_block() {
        // `kubectl get secret -o yaml`: o PEM inteiro em base64, começando por
        // base64("-----BEGIN").
        let blob = format!("LS0tLS1CRUdJTi{}", "Zm9vYmFy".repeat(20));
        let line = format!("  tls.key: {blob}");
        assert_eq!(redact(&line), "  tls.key: [REDACTED]");
        // Vizinho: base64 de outra coisa fica.
        assert!(!contains_secret(&format!(
            "  data: {}",
            "Zm9vYmFy".repeat(20)
        )));
    }

    #[test]
    fn redacts_slack_token() {
        let token = fake("xoxb-", "0", 24);
        let line = format!("SLACK={token} ok");
        let out = redact(&line);
        assert_eq!(out, "SLACK=[REDACTED] ok");
        // Vizinhos: prefixo fora da família e corpo curto demais.
        assert!(!contains_secret(&fake("xoxz-", "0", 24)));
        assert!(!contains_secret("xoxb-curto"));
    }

    #[test]
    fn redacts_github_fine_grained_token() {
        let token = fake("github_pat_", "A1_", 10);
        let line = format!("GH={token} ok");
        let out = redact(&line);
        assert_eq!(out, "GH=[REDACTED] ok");
        assert!(!contains_secret("github_pat_curto"));
    }

    #[test]
    fn redacts_google_api_key() {
        let key = fake("AIza", "a", 35);
        let line = format!("KEY={key} ok");
        let out = redact(&line);
        assert_eq!(out, "KEY=[REDACTED] ok");
        // 34 caracteres não são uma chave do Google.
        assert!(!contains_secret(&format!("{} ok", fake("AIza", "a", 34))));
    }

    fn pem_lines() -> Vec<String> {
        vec![
            format!("-----BEGIN {} KEY-----", "RSA PRIVATE"),
            fake("", "Zm9vYmFy", 8),
            fake("", "YmF6cXV4", 8),
            "Zm9vYmFyYmF6".to_string(),
            format!("-----END {} KEY-----", "RSA PRIVATE"),
        ]
    }

    #[test]
    fn redacts_a_whole_pem_block_in_one_text() {
        let text = format!("antes\n{}\ndepois", pem_lines().join("\n"));
        let out = redact(&text);
        // Mesmo número de linhas: as 5 linhas da chave viram marca + 4 quebras.
        assert_eq!(out, "antes\n[REDACTED]\n\n\n\n\ndepois");
        assert_eq!(out.lines().count(), text.lines().count());
    }

    #[test]
    fn redacts_a_pem_block_escaped_inside_json() {
        let text = format!(
            r#"{{"private_key": "{}\n", "x": 1}}"#,
            pem_lines().join(r"\n")
        );
        let out = redact(&text);
        assert_eq!(out, r#"{"private_key": "[REDACTED]\n", "x": 1}"#);
    }

    #[test]
    fn redacts_the_body_when_the_pem_never_closes() {
        let lines = pem_lines();
        let text = format!("antes\n{}", lines[..3].join("\n"));
        assert_eq!(redact(&text), "antes\n[REDACTED]\n\n");
    }

    #[test]
    fn keeps_crlf_line_count() {
        let text = format!("a\r\n{}\r\nb", pem_lines().join("\r\n"));
        assert_eq!(redact(&text), "a\r\n[REDACTED]\r\n\r\n\r\n\r\n\r\nb");
    }

    /// `rg 'PRIVATE KEY-----'` numa fixture: o BEGIN citado não pode apagar o
    /// resto da saída.
    fn quoted_begin() -> Vec<String> {
        vec![
            format!(
                "tests/k.rs:3:    let k = \"-----BEGIN {} KEY-----\";",
                "RSA PRIVATE"
            ),
            "tests/k.rs:4:    assert!(k.len() > 0);".to_string(),
            "src/a.rs:10:fn main() {}".to_string(),
            "README.md:2:texto".to_string(),
        ]
    }

    #[test]
    fn a_quoted_begin_keeps_the_rest_of_the_text() {
        let lines = quoted_begin();
        let out = redact(&lines.join("\n")).into_owned();
        let out: Vec<&str> = out.lines().collect();
        assert_eq!(out[1..], lines[1..]);
    }

    #[test]
    fn a_quoted_begin_keeps_the_next_lines_line_by_line() {
        let lines = quoted_begin();
        let mut r = LineRedactor::default();
        let out: Vec<String> = lines
            .iter()
            .map(|l| r.line(l, redact).into_owned())
            .collect();
        assert!(out[0].contains(REDACTION_MARK));
        assert_eq!(out[1..], lines[1..]);
    }

    fn pgp_lines() -> Vec<String> {
        vec![
            format!("-----BEGIN PGP {} BLOCK-----", "PRIVATE KEY"),
            "Version: sintetica".to_string(),
            String::new(),
            fake("", "cXV4", 16),
            fake("", "Zm9v", 16),
            "=YWJj".to_string(),
            format!("-----END PGP {} BLOCK-----", "PRIVATE KEY"),
        ]
    }

    fn putty_lines() -> Vec<String> {
        vec![
            "PuTTY-User-Key-File-3: ssh-ed25519".to_string(),
            "Encryption: none".to_string(),
            "Comment: sintetica".to_string(),
            "Public-Lines: 1".to_string(),
            fake("", "UFVC", 16),
            "Private-Lines: 1".to_string(),
            fake("", "UFJJ", 16),
            format!("Private-MAC: {}", "ab".repeat(32)),
        ]
    }

    #[test]
    fn redacts_pgp_and_putty_private_keys_in_one_text() {
        let pgp = format!("a\n{}\nb", pgp_lines().join("\n"));
        assert_eq!(
            redact(&pgp),
            format!("a\n{REDACTION_MARK}{}\nb", "\n".repeat(6))
        );

        let ppk = putty_lines().join("\n");
        let out = redact(&ppk);
        assert!(!out.contains(&fake("", "UFJJ", 16)), "{out}");
        assert!(!out.contains("Private-MAC"), "{out}");
        // A parte pública fica.
        assert!(out.contains(&fake("", "UFVC", 16)), "{out}");
        assert_eq!(out.split('\n').count(), ppk.split('\n').count());
    }

    #[test]
    fn redacts_pgp_and_putty_private_keys_line_by_line() {
        for (lines, secret) in [
            (pgp_lines(), fake("", "cXV4", 16)),
            (putty_lines(), fake("", "UFJJ", 16)),
        ] {
            let mut r = LineRedactor::default();
            let mut out: Vec<String> = lines
                .iter()
                .map(|l| r.line(l, redact).into_owned())
                .collect();
            out.push(r.line("$ ls", redact).into_owned());
            assert!(out.iter().all(|l| !l.contains(&secret)), "{out:?}");
            assert_eq!(out.last().unwrap(), "$ ls");
        }
    }

    #[test]
    fn assumed_open_key_redacts_the_headless_body_and_closes() {
        let lines = pem_lines();
        // Sem o BEGIN: o corpo e o END.
        let mut r = LineRedactor::default();
        r.assume_open_key();
        for l in &lines[1..] {
            assert_eq!(r.line(l, redact), REDACTION_MARK, "{l}");
        }
        assert_eq!(r.line("$ ls", redact), "$ ls");
        // A primeira linha que não parece corpo encerra.
        let mut r = LineRedactor::default();
        r.assume_open_key();
        assert_eq!(r.line("src/a.rs:1: x", redact), "src/a.rs:1: x");
        assert_eq!(r.line(&lines[1], redact), lines[1].as_str());
    }

    #[test]
    fn spots_an_end_whose_begin_was_cut() {
        let r = LineRedactor::default();
        let end = format!("-----END {} KEY-----", "RSA PRIVATE");
        assert!(r.closes_unseen(&end));
        assert!(r.closes_unseen(&format!("Private-MAC: {}", "ab".repeat(4))));
        assert!(!r.closes_unseen(&pem_lines().join(r"\n")));
        assert!(!r.closes_unseen("-----END CERTIFICATE-----"));
        assert!(looks_like_key_body(&fake("", "Zm9v", 16)));
        assert!(looks_like_key_body(""));
        assert!(!looks_like_key_body("src/a.rs:1: x"));
    }

    #[test]
    fn leaves_public_keys_and_certificates_alone() {
        for kind in ["PUBLIC KEY", "CERTIFICATE"] {
            let text = format!(
                "-----BEGIN {kind}-----\n{}\n-----END {kind}-----",
                fake("", "Zm9v", 16)
            );
            assert!(matches!(redact(&text), Cow::Borrowed(_)), "{kind}");
        }
    }

    #[test]
    fn redacts_the_pem_body_when_it_arrives_line_by_line() {
        let mut r = LineRedactor::default();
        let mut out: Vec<String> = vec![r.line("$ cat id_rsa", redact).into_owned()];
        out.extend(pem_lines().iter().map(|l| r.line(l, redact).into_owned()));
        out.push(r.line("$ ls", redact).into_owned());
        assert_eq!(
            out,
            [
                "$ cat id_rsa",
                "[REDACTED]",
                "[REDACTED]",
                "[REDACTED]",
                "[REDACTED]",
                "[REDACTED]",
                "$ ls"
            ]
        );
    }

    #[test]
    fn line_redactor_leaves_loose_base64_alone() {
        // Base64 solto (hash, dump) fora de um bloco PEM não é segredo.
        let mut r = LineRedactor::default();
        let line = fake("", "Zm9vYmFy", 8);
        assert!(matches!(r.line(&line, redact), Cow::Borrowed(_)));
        assert!(matches!(r.line("ok", redact), Cow::Borrowed(_)));
    }
}
